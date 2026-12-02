// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include "locks-notify.h"

#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <poll.h>
#include <sched.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/inotify.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifndef F_OFD_GETLK
#define F_OFD_GETLK 36
#define F_OFD_SETLK 37
#define F_OFD_SETLKW 38
#endif

#define HELPER_ARG "--locks-notify-exec-helper"
#define WAIT_RETRIES 400
#define WAIT_DELAY_NS 5000000L
#define OVERFLOW_EVENT_LIMIT 32768U
#ifndef CLOSE_RANGE_UNSHARE
#define CLOSE_RANGE_UNSHARE (1U << 1)
#endif

struct observed_lock {
    pid_t pid;
    short type;
    int result;
    int error_number;
};

struct lock_wait_result {
    int result;
    int error_number;
    int attempted;
};

static void record(struct vfs_path_result *result, vfs_path_emit_fn emit, void *context,
                   const char *subtest, const char *assertion, long value, int error_number, bool passed) {
    struct vfs_path_observation observation = {
        .subtest = subtest,
        .assertion = assertion,
        .value = value,
        .error_number = error_number,
        .passed = passed,
    };
    int saved_errno = errno;
    emit(context, &observation);
    errno = saved_errno;
    result->emitted++;
}

static void record_operation(struct vfs_path_result *result, vfs_path_emit_fn emit, void *context,
                             const char *subtest, long value, int error_number,
                             long expected_value, int expected_errno) {
    bool passed = value == expected_value && error_number == expected_errno;
    record(result, emit, context, subtest, "result", value, error_number, passed);
    record(result, emit, context, subtest, "errno", error_number, 0, passed);
    record(result, emit, context, subtest, "attempted", 1, 0, true);
}

static void record_fd_operation(struct vfs_path_result *result, vfs_path_emit_fn emit, void *context,
                                const char *subtest, int fd, int error_number) {
    bool passed = fd >= 0 && error_number == 0;
    record(result, emit, context, subtest, "result", fd, error_number, passed);
    record(result, emit, context, subtest, "ok", fd >= 0, 0, fd >= 0);
    record(result, emit, context, subtest, "errno", error_number, 0, passed);
    record(result, emit, context, subtest, "attempted", 1, 0, true);
}

static void record_check(struct vfs_path_result *result, vfs_path_emit_fn emit, void *context,
                         const char *subtest, const char *assertion, long value, long expected) {
    record(result, emit, context, subtest, assertion, value, 0, value == expected);
}

static void record_skipped(struct vfs_path_result *result, vfs_path_emit_fn emit, void *context,
                           const char *subtest, int cause_errno) {
    record(result, emit, context, subtest, "result", -2, cause_errno, false);
    record(result, emit, context, subtest, "errno", cause_errno, 0, false);
    record(result, emit, context, subtest, "attempted", 0, 0, false);
}

static void record_fd_skipped(struct vfs_path_result *result, vfs_path_emit_fn emit, void *context,
                              const char *subtest, int cause_errno) {
    record(result, emit, context, subtest, "result", -2, cause_errno, false);
    record(result, emit, context, subtest, "ok", 0, 0, false);
    record(result, emit, context, subtest, "errno", cause_errno, 0, false);
    record(result, emit, context, subtest, "attempted", 0, 0, false);
}

static int close_saved(int fd) {
    if (fd < 0) return 0;
    int result = close(fd);
    return result < 0 ? errno : 0;
}

static int make_path(char *out, size_t out_size, const char *root, const char *name) {
    int length = snprintf(out, out_size, "%s/%s", root, name);
    return length >= 0 && (size_t)length < out_size ? 0 : -1;
}

static int write_byte(int fd, char byte) {
    for (;;) {
        ssize_t written = write(fd, &byte, 1);
        if (written == 1) return 0;
        if (written < 0 && errno == EINTR) continue;
        return -1;
    }
}

static int read_byte(int fd, char *byte) {
    for (;;) {
        ssize_t count = read(fd, byte, 1);
        if (count == 1) return 0;
        if (count < 0 && errno == EINTR) continue;
        if (count == 0) errno = EPIPE;
        return -1;
    }
}

static bool write_all_bytes(int fd, const void *buffer, size_t length) {
    const char *bytes = buffer;
    size_t offset = 0;
    while (offset < length) {
        ssize_t count = write(fd, bytes + offset, length - offset);
        if (count < 0 && errno == EINTR) continue;
        if (count <= 0) return false;
        offset += (size_t)count;
    }
    return true;
}

static bool read_exact_bytes(int fd, void *buffer, size_t length) {
    char *bytes = buffer;
    size_t offset = 0;
    while (offset < length) {
        ssize_t count = read(fd, bytes + offset, length - offset);
        if (count < 0 && errno == EINTR) continue;
        if (count <= 0) return false;
        offset += (size_t)count;
    }
    return true;
}

static void signal_handler(int signal_number) {
    int saved_errno = errno;
    (void)signal_number;
    errno = saved_errno;
}

int locks_notify_exec_helper(int argc, char **argv) {
    if (argc < 2 || strcmp(argv[1], HELPER_ARG) != 0) return -1;
    if (argc != 6) return 120;
    char *end = NULL;
    long lock_fd = strtol(argv[3], &end, 10);
    if (*argv[3] == '\0' || *end != '\0' || lock_fd < 0 || lock_fd > INT32_MAX) return 120;
    long notify_fd = strtol(argv[4], &end, 10);
    if (*argv[4] == '\0' || *end != '\0' || notify_fd < 0 || notify_fd > INT32_MAX) return 120;
    long release_fd = strtol(argv[5], &end, 10);
    if (*argv[5] == '\0' || *end != '\0' || release_fd < 0 || release_fd > INT32_MAX) return 120;
    struct stat opened, named;
    if (fstat((int)lock_fd, &opened) != 0 || stat(argv[2], &named) != 0 ||
        opened.st_dev != named.st_dev || opened.st_ino != named.st_ino ||
        write_byte((int)notify_fd, 'E') != 0)
        return 121;
    char release;
    if (read_byte((int)release_fd, &release) != 0 || release != 'R') return 122;
    return 0;
}

bool locks_notify_is_case(const char *case_id) {
    return case_id != NULL && strcmp(case_id, "vfs.locks-notify") == 0;
}

static int get_lock(int fd, int command, struct flock *lock) {
    errno = 0;
    int result = fcntl(fd, command, lock);
    return result;
}

static bool child_query_posix(const char *path, struct observed_lock *observed) {
    int channel[2];
    if (pipe(channel) != 0) {
        observed->result = -1; observed->error_number = errno;
        return false;
    }
    pid_t child = fork();
    if (child < 0) {
        observed->result = -1; observed->error_number = errno;
        close(channel[0]); close(channel[1]);
        return false;
    }
    if (child == 0) {
        close(channel[0]);
        int fd = open(path, O_RDWR | O_CLOEXEC);
        struct flock lock = {.l_type = F_WRLCK, .l_whence = SEEK_SET};
        int result = fd < 0 ? -1 : get_lock(fd, F_GETLK, &lock);
        int error_number = result < 0 ? errno : 0;
        struct observed_lock child_result = {
            .pid = lock.l_pid,
            .type = lock.l_type,
            .result = result,
            .error_number = error_number,
        };
        (void)write(channel[1], &child_result, sizeof(child_result));
        if (fd >= 0) close(fd);
        _exit(result == 0 ? 0 : 1);
    }
    close(channel[1]);
    size_t offset = 0;
    while (offset < sizeof(*observed)) {
        ssize_t count = read(channel[0], (char *)observed + offset, sizeof(*observed) - offset);
        if (count < 0 && errno == EINTR) continue;
        if (count <= 0) break;
        offset += (size_t)count;
    }
    close(channel[0]);
    int status = 0;
    while (waitpid(child, &status, 0) < 0 && errno == EINTR) {}
    if (offset != sizeof(*observed)) { observed->result = -1; observed->error_number = EIO; }
    return offset == sizeof(*observed) && WIFEXITED(status) && WEXITSTATUS(status) == 0;
}

static bool child_try_posix(const char *path, struct observed_lock *observed) {
    int channel[2];
    if (pipe(channel) != 0) {
        observed->result = -1; observed->error_number = errno;
        return false;
    }
    pid_t child = fork();
    if (child < 0) {
        observed->result = -1; observed->error_number = errno;
        close(channel[0]); close(channel[1]); return false;
    }
    if (child == 0) {
        close(channel[0]);
        int fd = open(path, O_RDWR | O_CLOEXEC);
        struct flock lock = {.l_type = F_WRLCK, .l_whence = SEEK_SET};
        int result = fd < 0 ? -1 : get_lock(fd, F_SETLK, &lock);
        int error_number = result < 0 ? errno : 0;
        if (result == 0) {
            lock.l_type = F_UNLCK;
            (void)get_lock(fd, F_SETLK, &lock);
        }
        struct observed_lock child_result = {
            .pid = getpid(), .type = lock.l_type, .result = result, .error_number = error_number,
        };
        (void)write(channel[1], &child_result, sizeof(child_result));
        if (fd >= 0) close(fd);
        _exit(0);
    }
    close(channel[1]);
    size_t offset = 0;
    while (offset < sizeof(*observed)) {
        ssize_t count = read(channel[0], (char *)observed + offset, sizeof(*observed) - offset);
        if (count < 0 && errno == EINTR) continue;
        if (count <= 0) break;
        offset += (size_t)count;
    }
    close(channel[0]);
    int status = 0;
    while (waitpid(child, &status, 0) < 0 && errno == EINTR) {}
    if (offset != sizeof(*observed)) { observed->result = -1; observed->error_number = EIO; }
    return offset == sizeof(*observed) && WIFEXITED(status) && WEXITSTATUS(status) == 0;
}

static int proc_lock_count(const struct stat *st, const char *kind, pid_t owner, bool waiting) {
    FILE *file = fopen("/proc/locks", "r");
    if (file == NULL) return -1;
    char *line = NULL;
    size_t capacity = 0;
    int matches = 0;
    while (getline(&line, &capacity, file) >= 0) {
        unsigned int id, device_major, device_minor;
        unsigned long long inode;
        int pid;
        char type[32], mode[32], access[32];
        const char *format = waiting ? "%u: -> %31s %31s %31s %d %x:%x:%llu" :
                                       "%u: %31s %31s %31s %d %x:%x:%llu";
        if (sscanf(line, format, &id, type, mode, access, &pid,
                   &device_major, &device_minor, &inode) == 8 &&
            device_major == major(st->st_dev) && device_minor == minor(st->st_dev) &&
            inode == (unsigned long long)st->st_ino && strcmp(type, kind) == 0 &&
            strcmp(mode, "ADVISORY") == 0 && strcmp(access, "WRITE") == 0 && pid == owner)
            matches++;
    }
    free(line);
    fclose(file);
    return matches;
}

static bool wait_for_lock_waiter(const struct stat *st, const char *kind, pid_t owner) {
    struct timespec delay = {.tv_sec = 0, .tv_nsec = WAIT_DELAY_NS};
    for (int attempt = 0; attempt < WAIT_RETRIES; attempt++) {
        int count = proc_lock_count(st, kind, owner, true);
        if (count == 1) return true;
        if (count < 0) return false;
        nanosleep(&delay, NULL);
    }
    return false;
}

static void record_wait_result(const char *root, struct vfs_path_result *result,
                               vfs_path_emit_fn emit, void *context,
                               const char *subtest, int style) {
    const char *signal_subtest = style == 0 ? "posix-wait-signal" : style == 1 ? "ofd-wait-signal" : "flock-wait-signal";
    char path[PATH_MAX] = {0};
    if (make_path(path, sizeof(path), root, style == 0 ? "wait.posix" : style == 1 ? "wait.ofd" : "wait.flock") != 0)
        path[0] = '\0';
    int holder = path[0] == '\0' ? -1 : open(path, O_CREAT | O_EXCL | O_RDWR | O_CLOEXEC, 0600);
    struct stat st = {0};
    int setup_ok = holder >= 0 && fstat(holder, &st) == 0;
    int setup_errno = setup_ok ? 0 : errno;
    struct flock lock = {.l_type = F_WRLCK, .l_whence = SEEK_SET};
    if (setup_ok) {
        int result = style == 0 ? get_lock(holder, F_SETLK, &lock) :
                     style == 1 ? get_lock(holder, F_OFD_SETLK, &lock) : flock(holder, LOCK_EX);
        setup_ok = result == 0;
        setup_errno = setup_ok ? 0 : errno;
    }
    int ready[2] = {-1, -1};
    if (setup_ok && pipe(ready) != 0) { setup_ok = 0; setup_errno = errno; }
    pid_t child = setup_ok ? fork() : -1;
    if (child == 0) {
        close(ready[0]);
        struct sigaction action = {.sa_handler = signal_handler};
        sigemptyset(&action.sa_mask);
        if (sigaction(SIGUSR1, &action, NULL) != 0) _exit(2);
        alarm(5);
        int waiter_fd = open(path, O_RDWR | O_CLOEXEC);
        struct lock_wait_result child_setup = {
            .result = waiter_fd >= 0 ? 0 : -1,
            .error_number = waiter_fd >= 0 ? 0 : errno,
            .attempted = 0,
        };
        if (!write_all_bytes(ready[1], &child_setup, sizeof(child_setup)) || waiter_fd < 0) _exit(3);
        errno = 0;
        int operation;
        if (style == 0) operation = fcntl(waiter_fd, F_SETLKW, &lock);
        else if (style == 1) operation = fcntl(waiter_fd, F_OFD_SETLKW, &lock);
        else operation = flock(waiter_fd, LOCK_EX);
        int error_number = operation < 0 ? errno : 0;
        struct lock_wait_result wait_result = {.result = operation, .error_number = error_number, .attempted = 1};
        (void)write_all_bytes(ready[1], &wait_result, sizeof(wait_result));
        bool completed = operation < 0 && error_number == EINTR;
        _exit(completed ? 0 : 4);
    }
    if (child < 0 && setup_ok) { setup_ok = 0; setup_errno = errno; }
    if (ready[1] >= 0) close(ready[1]);
    struct lock_wait_result child_setup = {.result = -2, .error_number = EIO, .attempted = 0};
    bool setup_reported = child > 0 && read_exact_bytes(ready[0], &child_setup, sizeof(child_setup));
    bool ready_ok = setup_reported && child_setup.result == 0;
    bool waiter_seen = ready_ok && wait_for_lock_waiter(&st,
        style == 0 ? "POSIX" : style == 1 ? "OFDLCK" : "FLOCK", style == 1 ? -1 : child);
    int signal_result = -1, signal_errno = 0;
    bool signal_attempted = child > 0 && waiter_seen;
    if (signal_attempted) {
        errno = 0;
        signal_result = kill(child, SIGUSR1);
        signal_errno = signal_result < 0 ? errno : 0;
    }
    struct lock_wait_result child_wait_result = {
        .result = -2,
        .error_number = setup_reported && child_setup.result < 0 ? child_setup.error_number : EIO,
        .attempted = setup_reported && child_setup.result < 0 ? 0 : child > 0,
    };
    size_t result_bytes = 0;
    if (child > 0 && ready_ok) {
        while (result_bytes < sizeof(child_wait_result)) {
            ssize_t count = read(ready[0], (char *)&child_wait_result + result_bytes,
                                 sizeof(child_wait_result) - result_bytes);
            if (count < 0 && errno == EINTR) continue;
            if (count <= 0) break;
            result_bytes += (size_t)count;
        }
    }
    int status = 0;
    int wait_result = child > 0 ? waitpid(child, &status, 0) : -1;
    bool child_ok = wait_result == child && WIFEXITED(status) && WEXITSTATUS(status) == 0;
    record_check(result, emit, context, subtest, "setup", setup_ok && ready_ok, 1);
    record_check(result, emit, context, subtest, "waiter-observed", waiter_seen, 1);
    bool wait_operation_passed = result_bytes == sizeof(child_wait_result) &&
                                 child_wait_result.result == -1 && child_wait_result.error_number == EINTR &&
                                 child_wait_result.attempted == 1;
    record(result, emit, context, subtest, "result", child_wait_result.result,
           child_wait_result.error_number, wait_operation_passed);
    record(result, emit, context, subtest, "errno", child_wait_result.error_number, 0, wait_operation_passed);
    record(result, emit, context, subtest, "attempted", child_wait_result.attempted, 0, wait_operation_passed);
    record_check(result, emit, context, subtest, "waiter-interrupted", child_ok, 1);
    int holder_count = setup_ok ? proc_lock_count(&st, style == 1 ? "OFDLCK" : style == 0 ? "POSIX" : "FLOCK",
                                                  style == 1 ? -1 : getpid(), false) : 0;
    record_check(result, emit, context, subtest, "holder-remains", holder_count, 1);
    if (signal_attempted) record_operation(result, emit, context, signal_subtest, signal_result, signal_errno, 0, 0);
    else record_skipped(result, emit, context, signal_subtest,
                        setup_reported && child_setup.result < 0 ? child_setup.error_number : setup_errno ? setup_errno : EIO);
    if (ready[0] >= 0) close(ready[0]);
    if (holder >= 0) close(holder);
    if (path[0] != '\0') unlink(path);
}

static void test_posix_lifetimes(const char *root, struct vfs_path_result *result,
                                 vfs_path_emit_fn emit, void *context) {
    char path[PATH_MAX];
    if (make_path(path, sizeof(path), root, "posix.lock") != 0) return;
    int fd = open(path, O_CREAT | O_EXCL | O_RDWR | O_CLOEXEC, 0600);
    int open_errno = fd < 0 ? errno : 0;
    int duplicate = fd >= 0 ? dup(fd) : -1;
    int duplicate_errno = duplicate < 0 ? errno : 0;
    if (fd >= 0) record_fd_operation(result, emit, context, "posix-dup", duplicate, duplicate_errno);
    else record_fd_skipped(result, emit, context, "posix-dup", open_errno);
    struct flock lock = {.l_type = F_WRLCK, .l_whence = SEEK_SET};
    errno = 0;
    int lock_result = fd >= 0 ? fcntl(fd, F_SETLK, &lock) : -1;
    int lock_errno = lock_result < 0 ? errno : 0;
    if (fd >= 0) record_operation(result, emit, context, "posix-acquire", lock_result, lock_errno, 0, 0);
    else record_skipped(result, emit, context, "posix-acquire", open_errno);
    struct observed_lock observed = {0};
    bool fork_query = fd >= 0 && child_query_posix(path, &observed);
    record_check(result, emit, context, "posix-fork", "query-result", fork_query ? observed.result : -1, 0);
    record_check(result, emit, context, "posix-fork", "query-errno", observed.error_number, 0);
    record_check(result, emit, context, "posix-fork", "conflict-type", observed.type, F_WRLCK);
    record_check(result, emit, context, "posix-fork", "owner-is-parent",
                 fork_query && observed.pid == getpid(), 1);
    int close_result = duplicate >= 0 ? close(duplicate) : -1;
    int close_errno = close_result < 0 ? errno : 0;
    if (duplicate >= 0) record_operation(result, emit, context, "posix-close-duplicate", close_result, close_errno, 0, 0);
    else record_skipped(result, emit, context, "posix-close-duplicate", duplicate_errno ? duplicate_errno : open_errno);
    struct observed_lock after_close = {0};
    bool released = child_try_posix(path, &after_close);
    record_check(result, emit, context, "posix-close-release", "child-result", released ? after_close.result : -1, 0);
    record_check(result, emit, context, "posix-close-release", "child-errno", after_close.error_number, 0);
    record_check(result, emit, context, "posix-close-release", "child-acquires", released && after_close.result == 0, 1);
    if (fd >= 0) close(fd);
    unlink(path);
}

static void test_posix_private_unshare(const char *root, struct vfs_path_result *result,
                                       vfs_path_emit_fn emit, void *context, bool close_range_unshare) {
    const char *prefix = close_range_unshare ? "posix-close-range-unshare" : "posix-unshare-files";
    char path[PATH_MAX];
    if (make_path(path, sizeof(path), root, close_range_unshare ? "posix.close-range" : "posix.unshare") != 0) return;
    int fd = open(path, O_CREAT | O_EXCL | O_RDWR | O_CLOEXEC, 0600);
    int open_errno = fd < 0 ? errno : 0;
    struct flock lock = {.l_type = F_WRLCK, .l_whence = SEEK_SET};
    errno = 0;
    int lock_result = fd >= 0 ? fcntl(fd, F_SETLK, &lock) : -1;
    int lock_errno = lock_result < 0 ? (fd >= 0 ? errno : open_errno) : 0;
    char subtest[64];
    snprintf(subtest, sizeof(subtest), "%s-acquire", prefix);
    if (fd >= 0) record_operation(result, emit, context, subtest, lock_result, lock_errno, 0, 0);
    else record_skipped(result, emit, context, subtest, open_errno);

    errno = 0;
    long unshare_result = fd < 0 ? -1 : close_range_unshare ?
        syscall(SYS_close_range, UINT_MAX - 1U, UINT_MAX, CLOSE_RANGE_UNSHARE) : unshare(CLONE_FILES);
    int unshare_errno = unshare_result < 0 ? (fd >= 0 ? errno : open_errno) : 0;
    snprintf(subtest, sizeof(subtest), "%s-call", prefix);
    if (fd >= 0) record_operation(result, emit, context, subtest, unshare_result, unshare_errno, 0, 0);
    else record_skipped(result, emit, context, subtest, open_errno);

    struct observed_lock observed = {0};
    bool query_ok = fd >= 0 && unshare_result == 0 && child_query_posix(path, &observed);
    snprintf(subtest, sizeof(subtest), "%s-lock-observation", prefix);
    record_check(result, emit, context, subtest, "query-result", query_ok ? observed.result : -1, 0);
    record_check(result, emit, context, subtest, "query-errno", observed.error_number, 0);
    record_check(result, emit, context, subtest, "conflict-type", query_ok ? observed.type : -1, F_WRLCK);
    record_check(result, emit, context, subtest, "owner-is-parent", query_ok && observed.pid == getpid(), 1);

    if (fd >= 0 && lock_result == 0) {
        lock.l_type = F_UNLCK;
        (void)fcntl(fd, F_SETLK, &lock);
        close(fd);
    }
    unlink(path);
}

static void test_posix_ofd_cross_owner(const char *root, struct vfs_path_result *result,
                                       vfs_path_emit_fn emit, void *context) {
    char path[PATH_MAX];
    if (make_path(path, sizeof(path), root, "posix-ofd-mixed") != 0) return;
    int posix_fd = open(path, O_CREAT | O_EXCL | O_RDWR | O_CLOEXEC, 0600);
    int posix_errno = posix_fd < 0 ? errno : 0;
    int ofd_fd = open(path, O_RDWR | O_CLOEXEC);
    int ofd_errno = ofd_fd < 0 ? errno : 0;
    struct flock posix_lock = {.l_type = F_WRLCK, .l_whence = SEEK_SET};
    errno = 0;
    int posix_result = posix_fd >= 0 ? fcntl(posix_fd, F_SETLK, &posix_lock) : -1;
    int posix_lock_errno = posix_result < 0 ? (posix_fd >= 0 ? errno : posix_errno) : 0;
    if (posix_fd >= 0) record_operation(result, emit, context, "mixed-posix-acquire", posix_result, posix_lock_errno, 0, 0);
    else record_skipped(result, emit, context, "mixed-posix-acquire", posix_errno);

    struct flock query = {.l_type = F_WRLCK, .l_whence = SEEK_SET};
    errno = 0;
    int query_result = ofd_fd >= 0 && posix_result == 0 ? fcntl(ofd_fd, F_OFD_GETLK, &query) : -1;
    int query_errno = query_result < 0 ? (ofd_fd >= 0 && posix_result == 0 ? errno : ofd_errno ? ofd_errno : EIO) : 0;
    if (ofd_fd >= 0 && posix_result == 0)
        record_operation(result, emit, context, "mixed-ofd-queries-posix", query_result, query_errno, 0, 0);
    else record_skipped(result, emit, context, "mixed-ofd-queries-posix", posix_lock_errno ? posix_lock_errno : ofd_errno);
    record_check(result, emit, context, "mixed-ofd-posix-conflict", "conflict-type",
                 query_result == 0 ? query.l_type : -1, F_WRLCK);
    record_check(result, emit, context, "mixed-ofd-posix-conflict", "owner-is-process",
                 query_result == 0 && query.l_pid == getpid(), 1);

    posix_lock.l_type = F_UNLCK;
    errno = 0;
    int posix_unlock = posix_fd >= 0 && posix_result == 0 ? fcntl(posix_fd, F_SETLK, &posix_lock) : -1;
    int posix_unlock_errno = posix_unlock < 0 ? errno : 0;
    if (posix_fd >= 0 && posix_result == 0)
        record_operation(result, emit, context, "mixed-posix-unlock", posix_unlock, posix_unlock_errno, 0, 0);
    else record_skipped(result, emit, context, "mixed-posix-unlock", posix_lock_errno ? posix_lock_errno : EIO);

    struct flock ofd_lock = {.l_type = F_WRLCK, .l_whence = SEEK_SET};
    errno = 0;
    int ofd_result = ofd_fd >= 0 && posix_unlock == 0 ? fcntl(ofd_fd, F_OFD_SETLK, &ofd_lock) : -1;
    int ofd_lock_errno = ofd_result < 0 ? (ofd_fd >= 0 && posix_unlock == 0 ? errno : EIO) : 0;
    if (ofd_fd >= 0 && posix_unlock == 0)
        record_operation(result, emit, context, "mixed-ofd-acquire", ofd_result, ofd_lock_errno, 0, 0);
    else record_skipped(result, emit, context, "mixed-ofd-acquire", posix_unlock_errno ? posix_unlock_errno : ofd_errno);

    query = (struct flock){.l_type = F_WRLCK, .l_whence = SEEK_SET};
    errno = 0;
    query_result = posix_fd >= 0 && ofd_result == 0 ? fcntl(posix_fd, F_GETLK, &query) : -1;
    query_errno = query_result < 0 ? (posix_fd >= 0 && ofd_result == 0 ? errno : EIO) : 0;
    if (posix_fd >= 0 && ofd_result == 0)
        record_operation(result, emit, context, "mixed-posix-queries-ofd", query_result, query_errno, 0, 0);
    else record_skipped(result, emit, context, "mixed-posix-queries-ofd", ofd_lock_errno ? ofd_lock_errno : posix_errno);
    record_check(result, emit, context, "mixed-posix-ofd-conflict", "conflict-type",
                 query_result == 0 ? query.l_type : -1, F_WRLCK);
    record_check(result, emit, context, "mixed-posix-ofd-conflict", "owner-is-open-description",
                 query_result == 0 ? query.l_pid : 0, -1);

    query = (struct flock){.l_type = F_WRLCK, .l_whence = SEEK_SET};
    errno = 0;
    int self_query = ofd_fd >= 0 && ofd_result == 0 ? fcntl(ofd_fd, F_OFD_GETLK, &query) : -1;
    int self_query_errno = self_query < 0 ? (ofd_fd >= 0 && ofd_result == 0 ? errno : EIO) : 0;
    if (ofd_fd >= 0 && ofd_result == 0)
        record_operation(result, emit, context, "mixed-ofd-self-query", self_query, self_query_errno, 0, 0);
    else record_skipped(result, emit, context, "mixed-ofd-self-query", ofd_lock_errno ? ofd_lock_errno : ofd_errno);
    record_check(result, emit, context, "mixed-ofd-self-query", "reports-unlocked", self_query == 0 && query.l_type == F_UNLCK, 1);

    ofd_lock.l_type = F_UNLCK;
    if (ofd_fd >= 0 && ofd_result == 0) (void)fcntl(ofd_fd, F_OFD_SETLK, &ofd_lock);
    if (posix_fd >= 0) close(posix_fd);
    if (ofd_fd >= 0) close(ofd_fd);
    unlink(path);
}

static void test_lock_exec(const char *root, struct vfs_path_result *result,
                           vfs_path_emit_fn emit, void *context, int style) {
    const char *prefix = style == 0 ? "posix-exec" : style == 1 ? "ofd-exec" : "flock-exec";
    char path[PATH_MAX];
    if (make_path(path, sizeof(path), root, style == 0 ? "posix.exec" : style == 1 ? "ofd.exec" : "flock.exec") != 0) return;
    int fd = open(path, O_CREAT | O_EXCL | O_RDWR, 0600);
    int notify[2] = {-1, -1}, release[2] = {-1, -1};
    bool setup = fd >= 0 && pipe(notify) == 0 && pipe(release) == 0;
    char subtest[64];
    snprintf(subtest, sizeof(subtest), "%s-setup", prefix);
    record_check(result, emit, context, subtest, "setup", setup, 1);
    pid_t child = setup ? fork() : -1;
    if (child == 0) {
        alarm(10);
        close(notify[0]); close(release[1]);
        int child_fd = fd;
        if (style != 0) {
            child_fd = open(path, O_RDWR);
            if (child_fd < 0) _exit(2);
            close(fd);
        }
        struct flock lock = {.l_type = F_WRLCK, .l_whence = SEEK_SET};
        int lock_result = style == 0 ? fcntl(child_fd, F_SETLK, &lock) :
                          style == 1 ? fcntl(child_fd, F_OFD_SETLK, &lock) : flock(child_fd, LOCK_EX);
        struct lock_wait_result before_exec = {
            .result = lock_result,
            .error_number = lock_result < 0 ? errno : 0,
        };
        if (!write_all_bytes(notify[1], &before_exec, sizeof(before_exec)) || lock_result != 0) _exit(2);
        char fd_text[32], notify_text[32], release_text[32];
        snprintf(fd_text, sizeof(fd_text), "%d", child_fd);
        snprintf(notify_text, sizeof(notify_text), "%d", notify[1]);
        snprintf(release_text, sizeof(release_text), "%d", release[0]);
        execl("/proc/self/exe", "probe", HELPER_ARG, path, fd_text, notify_text, release_text, (char *)NULL);
        _exit(3);
    }
    if (notify[1] >= 0) { close(notify[1]); notify[1] = -1; }
    if (release[0] >= 0) { close(release[0]); release[0] = -1; }
    struct lock_wait_result before_exec = {.result = -2, .error_number = EIO};
    bool before_exec_reported = child > 0 && read_exact_bytes(notify[0], &before_exec, sizeof(before_exec));
    snprintf(subtest, sizeof(subtest), "%s-lock-before", prefix);
    if (before_exec_reported) record_operation(result, emit, context, subtest, before_exec.result,
                                                before_exec.error_number, 0, 0);
    else record_skipped(result, emit, context, subtest, EIO);
    char after = 0;
    bool after_exec = before_exec_reported && before_exec.result == 0 &&
                      read_byte(notify[0], &after) == 0 && after == 'E';
    snprintf(subtest, sizeof(subtest), "%s-ready", prefix);
    record_check(result, emit, context, subtest, "post-exec-ready", after_exec, 1);
    struct flock query = {.l_type = F_WRLCK, .l_whence = SEEK_SET};
    bool lock_persists = false;
    long query_result = -2;
    int query_errno = EIO;
    if (fd >= 0 && after_exec) {
        if (style == 0) {
            query_result = fcntl(fd, F_GETLK, &query);
            query_errno = query_result < 0 ? errno : 0;
            lock_persists = query_result == 0 && query.l_pid == child;
        } else if (style == 1) {
            query_result = fcntl(fd, F_OFD_GETLK, &query);
            query_errno = query_result < 0 ? errno : 0;
            lock_persists = query_result == 0 && query.l_type == F_WRLCK && query.l_pid == -1;
        }
        else {
            errno = 0;
            query_result = flock(fd, LOCK_EX | LOCK_NB);
            query_errno = query_result < 0 ? errno : 0;
            lock_persists = query_result == -1 && query_errno == EWOULDBLOCK;
        }
    }
    snprintf(subtest, sizeof(subtest), "%s-lock-after", prefix);
    if (fd >= 0 && after_exec)
        record_operation(result, emit, context, subtest, query_result, query_errno,
                         style == 2 ? -1 : 0, style == 2 ? EWOULDBLOCK : 0);
    else record_skipped(result, emit, context, subtest, EIO);
    snprintf(subtest, sizeof(subtest), "%s-lock-persists", prefix);
    record_check(result, emit, context, subtest, "lock-persists", lock_persists, 1);
    if (release[1] >= 0 && after_exec) (void)write_byte(release[1], 'R');
    int status = 0;
    int waited = child > 0 ? waitpid(child, &status, 0) : -1;
    snprintf(subtest, sizeof(subtest), "%s-child-exit", prefix);
    record_check(result, emit, context, subtest, "child-exited", waited == child && WIFEXITED(status) && WEXITSTATUS(status) == 0, 1);
    if (notify[0] >= 0) close(notify[0]);
    if (notify[1] >= 0) close(notify[1]);
    if (release[0] >= 0) close(release[0]);
    if (release[1] >= 0) close(release[1]);
    if (fd >= 0) close(fd);
    unlink(path);
}

static void test_ofd_lifetimes(const char *root, struct vfs_path_result *result,
                               vfs_path_emit_fn emit, void *context) {
    char path[PATH_MAX];
    if (make_path(path, sizeof(path), root, "ofd.lock") != 0) return;
    int fd = open(path, O_CREAT | O_EXCL | O_RDWR | O_CLOEXEC, 0600);
    int open_errno = fd < 0 ? errno : 0;
    int duplicate = fd >= 0 ? dup(fd) : -1;
    int duplicate_errno = duplicate < 0 ? errno : 0;
    if (fd >= 0) record_fd_operation(result, emit, context, "ofd-dup", duplicate, duplicate_errno);
    else record_fd_skipped(result, emit, context, "ofd-dup", open_errno);
    int independent = open(path, O_RDWR | O_CLOEXEC);
    int independent_errno = independent < 0 ? errno : 0;
    struct flock lock = {.l_type = F_WRLCK, .l_whence = SEEK_SET};
    errno = 0;
    int set_result = fd >= 0 ? fcntl(fd, F_OFD_SETLK, &lock) : -1;
    int set_errno = set_result < 0 ? errno : 0;
    if (fd >= 0) record_operation(result, emit, context, "ofd-acquire", set_result, set_errno, 0, 0);
    else record_skipped(result, emit, context, "ofd-acquire", open_errno);
    struct flock query = {.l_type = F_WRLCK, .l_whence = SEEK_SET};
    int query_result = independent >= 0 ? fcntl(independent, F_OFD_GETLK, &query) : -2;
    int query_errno = query_result < 0 ? (independent >= 0 ? errno : independent_errno) : 0;
    record_check(result, emit, context, "ofd-conflict", "query-result", query_result, 0);
    record_check(result, emit, context, "ofd-conflict", "query-errno", query_errno, 0);
    record_check(result, emit, context, "ofd-conflict", "query-attempted", independent >= 0, 1);
    record_check(result, emit, context, "ofd-conflict", "conflict-type", query_result == 0 ? query.l_type : -1, F_WRLCK);
    record_check(result, emit, context, "ofd-conflict", "owner-is-open-description", query_result == 0 ? query.l_pid : 0, -1);
    int first_close = fd >= 0 ? close(fd) : -1;
    if (fd >= 0) record_operation(result, emit, context, "ofd-close-one-reference", first_close, first_close < 0 ? errno : 0, 0, 0);
    else record_skipped(result, emit, context, "ofd-close-one-reference", open_errno);
    query = (struct flock){.l_type = F_WRLCK, .l_whence = SEEK_SET};
    query_result = independent >= 0 ? fcntl(independent, F_OFD_GETLK, &query) : -1;
    record_check(result, emit, context, "ofd-close-one-reference", "lock-remains", query_result == 0 && query.l_type == F_WRLCK, 1);
    int last_close = duplicate >= 0 ? close(duplicate) : -1;
    if (duplicate >= 0) record_operation(result, emit, context, "ofd-close-last-reference", last_close, last_close < 0 ? errno : 0, 0, 0);
    else record_skipped(result, emit, context, "ofd-close-last-reference", duplicate_errno ? duplicate_errno : open_errno);
    query = (struct flock){.l_type = F_WRLCK, .l_whence = SEEK_SET};
    query_result = independent >= 0 ? fcntl(independent, F_OFD_GETLK, &query) : -1;
    record_check(result, emit, context, "ofd-close-last-reference", "lock-released", query_result == 0 && query.l_type == F_UNLCK, 1);
    if (independent >= 0) close(independent);
    unlink(path);
}

static void test_flock_lifetimes(const char *root, struct vfs_path_result *result,
                                 vfs_path_emit_fn emit, void *context) {
    char path[PATH_MAX];
    if (make_path(path, sizeof(path), root, "flock.lock") != 0) return;
    int fd = open(path, O_CREAT | O_EXCL | O_RDWR | O_CLOEXEC, 0600);
    int open_errno = fd < 0 ? errno : 0;
    int duplicate = fd >= 0 ? dup(fd) : -1;
    int duplicate_errno = duplicate < 0 ? errno : 0;
    if (fd >= 0) record_fd_operation(result, emit, context, "flock-dup", duplicate, duplicate_errno);
    else record_fd_skipped(result, emit, context, "flock-dup", open_errno);
    int independent = open(path, O_RDWR | O_CLOEXEC);
    int independent_errno = independent < 0 ? errno : 0;
    errno = 0;
    int lock_result = fd >= 0 ? flock(fd, LOCK_EX) : -1;
    int lock_errno = lock_result < 0 ? errno : 0;
    if (fd >= 0) record_operation(result, emit, context, "flock-acquire", lock_result, lock_errno, 0, 0);
    else record_skipped(result, emit, context, "flock-acquire", open_errno);
    errno = 0;
    int conflict = independent >= 0 ? flock(independent, LOCK_EX | LOCK_NB) : -1;
    int conflict_errno = conflict < 0 ? errno : 0;
    if (independent >= 0) record_operation(result, emit, context, "flock-conflict", conflict, conflict_errno, -1, EWOULDBLOCK);
    else record_skipped(result, emit, context, "flock-conflict", independent_errno ? independent_errno : open_errno);
    if (conflict == 0) (void)flock(independent, LOCK_UN);
    int first_close = fd >= 0 ? close(fd) : -1;
    if (fd >= 0) record_operation(result, emit, context, "flock-close-duplicate", first_close, first_close < 0 ? errno : 0, 0, 0);
    else record_skipped(result, emit, context, "flock-close-duplicate", open_errno);
    errno = 0;
    conflict = independent >= 0 ? flock(independent, LOCK_EX | LOCK_NB) : -1;
    conflict_errno = conflict < 0 ? errno : 0;
    if (independent >= 0) record_operation(result, emit, context, "flock-close-one-reference", conflict, conflict_errno, -1, EWOULDBLOCK);
    else record_skipped(result, emit, context, "flock-close-one-reference", independent_errno ? independent_errno : open_errno);
    if (conflict == 0) (void)flock(independent, LOCK_UN);
    int last_close = duplicate >= 0 ? close(duplicate) : -1;
    if (duplicate >= 0) record_operation(result, emit, context, "flock-close-last-reference", last_close, last_close < 0 ? errno : 0, 0, 0);
    else record_skipped(result, emit, context, "flock-close-last-reference", duplicate_errno ? duplicate_errno : open_errno);
    errno = 0;
    int acquire = independent >= 0 ? flock(independent, LOCK_EX | LOCK_NB) : -1;
    int acquire_errno = acquire < 0 ? errno : 0;
    if (independent >= 0) record_operation(result, emit, context, "flock-close-released", acquire, acquire_errno, 0, 0);
    else record_skipped(result, emit, context, "flock-close-released", independent_errno ? independent_errno : open_errno);
    if (acquire == 0) (void)flock(independent, LOCK_UN);
    if (independent >= 0) close(independent);
    unlink(path);
}

static void test_lock_fork_close(const char *root, struct vfs_path_result *result,
                                 vfs_path_emit_fn emit, void *context, int style) {
    const char *name = style == 1 ? "ofd.fork" : "flock.fork";
    const char *subtest = style == 1 ? "ofd-fork-close" : "flock-fork-close";
    char path[PATH_MAX];
    if (make_path(path, sizeof(path), root, name) != 0) return;
    int fd = open(path, O_CREAT | O_EXCL | O_RDWR | O_CLOEXEC, 0600);
    struct stat st = {0};
    int setup = fd >= 0 && fstat(fd, &st) == 0;
    struct flock lock = {.l_type = F_WRLCK, .l_whence = SEEK_SET};
    int lock_result = setup ? (style == 1 ? fcntl(fd, F_OFD_SETLK, &lock) : flock(fd, LOCK_EX)) : -1;
    int lock_errno = lock_result < 0 ? errno : 0;
    if (setup) record_operation(result, emit, context, style == 1 ? "ofd-fork-lock" : "flock-fork-lock",
                                lock_result, lock_errno, 0, 0);
    else record_skipped(result, emit, context, style == 1 ? "ofd-fork-lock" : "flock-fork-lock", errno ? errno : EIO);
    setup = setup && lock_result == 0;
    pid_t child = setup ? fork() : -1;
    if (child == 0) { (void)close(fd); _exit(0); }
    int status = 0;
    int waited = child > 0 ? waitpid(child, &status, 0) : -1;
    bool exited = waited == child && WIFEXITED(status) && WEXITSTATUS(status) == 0;
    record_check(result, emit, context, subtest, "child-closed-inherited-fd", exited, 1);
    int lock_count = setup ? proc_lock_count(&st, style == 1 ? "OFDLCK" : "FLOCK", style == 1 ? -1 : getpid(), false) : 0;
    record_check(result, emit, context, subtest, "parent-reference-keeps-lock", lock_count, 1);
    if (fd >= 0 && setup) {
        if (style == 1) { lock.l_type = F_UNLCK; (void)fcntl(fd, F_OFD_SETLK, &lock); }
        else (void)flock(fd, LOCK_UN);
    }
    if (fd >= 0) close(fd);
    unlink(path);
}

struct event_summary {
    uint32_t create_mask;
    uint32_t delete_mask;
    uint32_t moved_from_mask;
    uint32_t moved_to_mask;
    uint32_t delete_self_mask;
    uint32_t unmount_mask;
    uint32_t unmount_cookie;
    uint32_t unmount_len;
    uint32_t ignored_mask;
    uint32_t rename_from_cookie;
    uint32_t rename_to_cookie;
    int create_wd;
    int delete_wd;
    int moved_from_wd;
    int moved_to_wd;
    int delete_self_wd;
    int unmount_wd;
    int ignored_wd;
    int overflow_wd;
    uint32_t overflow_mask;
    uint32_t overflow_cookie;
    uint32_t overflow_len;
    size_t create_index;
    size_t delete_index;
    size_t moved_from_index;
    size_t moved_to_index;
    size_t delete_self_index;
    size_t unmount_index;
    size_t ignored_index;
    size_t overflow_index;
    size_t overflow_count;
    size_t ordinary_event_count;
    bool rename_from_name;
    bool rename_to_name;
    size_t event_count;
    bool overflow;
    bool malformed;
    bool overflow_payload_empty;
    bool overflow_sequence_valid;
};

static bool consume_inotify_bytes(const unsigned char *bytes, size_t length, struct event_summary *summary,
                                  int expected_watch_a, int expected_watch_b) {
    size_t offset = 0;
    while (offset < length) {
        if (length - offset < sizeof(struct inotify_event)) return false;
        struct inotify_event event;
        memcpy(&event, bytes + offset, sizeof(event));
        size_t record_size = sizeof(event) + event.len;
        if (record_size > length - offset) return false;
        if (event.len != 0 && memchr(bytes + offset + sizeof(event), '\0', event.len) == NULL) return false;
        size_t event_index = summary->event_count;
        if (event.mask & IN_Q_OVERFLOW) {
            summary->overflow = true;
            summary->overflow_count++;
            if (summary->overflow_count != 1) summary->overflow_sequence_valid = false;
            summary->overflow_wd = event.wd;
            summary->overflow_mask = event.mask;
            summary->overflow_cookie = event.cookie;
            summary->overflow_len = event.len;
            summary->overflow_index = event_index;
            summary->overflow_payload_empty = event.wd == -1 && event.mask == IN_Q_OVERFLOW &&
                                              event.cookie == 0 && event.len == 0;
        }
        else {
            if (summary->overflow_count != 0) summary->overflow_sequence_valid = false;
            if (expected_watch_a >= 0 && expected_watch_b >= 0) {
                int expected_watch = (summary->ordinary_event_count & 1U) == 0 ? expected_watch_a : expected_watch_b;
                if (event.mask != IN_ATTRIB || event.wd != expected_watch) summary->overflow_sequence_valid = false;
            }
            summary->ordinary_event_count++;
        }
        if (event.mask & IN_CREATE) { summary->create_mask |= event.mask; summary->create_wd = event.wd; summary->create_index = event_index; }
        if (event.mask & IN_DELETE) { summary->delete_mask |= event.mask; summary->delete_wd = event.wd; summary->delete_index = event_index; }
        if (event.mask & IN_MOVED_FROM) {
            summary->moved_from_mask |= event.mask;
            summary->moved_from_wd = event.wd;
            summary->moved_from_index = event_index;
            summary->rename_from_cookie = event.cookie;
            const char *name = (const char *)(bytes + offset + sizeof(event));
            summary->rename_from_name = event.len != 0 && strcmp(name, "item") == 0;
        }
        if (event.mask & IN_MOVED_TO) {
            summary->moved_to_mask |= event.mask;
            summary->moved_to_wd = event.wd;
            summary->moved_to_index = event_index;
            summary->rename_to_cookie = event.cookie;
            const char *name = (const char *)(bytes + offset + sizeof(event));
            summary->rename_to_name = event.len != 0 && strcmp(name, "renamed") == 0;
        }
        if (event.mask & IN_DELETE_SELF) { summary->delete_self_mask |= event.mask; summary->delete_self_wd = event.wd; summary->delete_self_index = event_index; }
        if (event.mask & IN_UNMOUNT) {
            summary->unmount_mask |= event.mask;
            summary->unmount_cookie = event.cookie;
            summary->unmount_len = event.len;
            summary->unmount_wd = event.wd;
            summary->unmount_index = event_index;
        }
        if (event.mask & IN_IGNORED) { summary->ignored_mask |= event.mask; summary->ignored_wd = event.wd; summary->ignored_index = event_index; }
        summary->event_count++;
        offset += record_size;
    }
    return true;
}

static int drain_inotify(int fd, struct event_summary *summary, int expected_watch_a, int expected_watch_b) {
    if (expected_watch_a >= 0 && expected_watch_b >= 0) summary->overflow_sequence_valid = true;
    unsigned char buffer[65536];
    for (;;) {
        ssize_t count = read(fd, buffer, sizeof(buffer));
        if (count < 0 && errno == EINTR) continue;
        if (count < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) return 0;
        if (count < 0) return -1;
        if (count == 0) return 0;
        if (!consume_inotify_bytes(buffer, (size_t)count, summary, expected_watch_a, expected_watch_b)) {
            summary->malformed = true;
            return -1;
        }
    }
}

static unsigned int read_queue_limit(int *error_number) {
    errno = 0;
    FILE *file = fopen("/proc/sys/fs/inotify/max_queued_events", "r");
    if (file == NULL) { *error_number = errno; return 0; }
    unsigned long value = 0;
    errno = 0;
    int scanned = fscanf(file, "%lu", &value);
    int scan_errno = errno;
    errno = 0;
    int close_result = fclose(file);
    int close_errno = close_result < 0 ? errno : 0;
    if (scanned != 1 || close_result != 0 || value == 0 || value >= OVERFLOW_EVENT_LIMIT) {
        *error_number = scanned != 1 ? (scan_errno ? scan_errno : EINVAL) :
                        close_result != 0 ? close_errno : value == 0 ? EINVAL : ERANGE;
        return 0;
    }
    *error_number = 0;
    return (unsigned int)value;
}

static void test_inotify_lifecycle(const char *root, struct vfs_path_result *result,
                                   vfs_path_emit_fn emit, void *context) {
    char directory[PATH_MAX], original[PATH_MAX], moved[PATH_MAX];
    if (make_path(directory, sizeof(directory), root, "notify") != 0 ||
        make_path(original, sizeof(original), root, "notify/item") != 0 ||
        make_path(moved, sizeof(moved), root, "notify/renamed") != 0) return;
    int mkdir_result = mkdir(directory, 0700);
    record_operation(result, emit, context, "inotify-directory", mkdir_result, mkdir_result < 0 ? errno : 0, 0, 0);
    int fd = inotify_init1(IN_CLOEXEC | IN_NONBLOCK);
    int init_errno = fd < 0 ? errno : 0;
    record_fd_operation(result, emit, context, "inotify-init1", fd, init_errno);
    int descriptor_flags = fcntl(fd, F_GETFD);
    int status_flags = fcntl(fd, F_GETFL);
    record_check(result, emit, context, "inotify-init1-flags", "close-on-exec", descriptor_flags >= 0 && (descriptor_flags & FD_CLOEXEC) != 0, 1);
    record_check(result, emit, context, "inotify-init1-flags", "nonblocking", status_flags >= 0 && (status_flags & O_NONBLOCK) != 0, 1);
    int watch = fd >= 0 ? inotify_add_watch(fd, directory, IN_CREATE | IN_DELETE | IN_MOVED_FROM | IN_MOVED_TO) : -1;
    int watch_errno = watch < 0 ? errno : 0;
    if (fd >= 0) record_fd_operation(result, emit, context, "inotify-add-directory-watch", watch, watch_errno);
    else record_fd_skipped(result, emit, context, "inotify-add-directory-watch", init_errno);
    int file = open(original, O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0600);
    int create_errno = file < 0 ? errno : 0;
    record_operation(result, emit, context, "inotify-create", file < 0 ? -1 : 0, create_errno, 0, 0);
    if (file >= 0) close(file);
    errno = 0;
    int rename_result = rename(original, moved);
    int rename_errno = rename_result < 0 ? errno : 0;
    record_operation(result, emit, context, "inotify-rename", rename_result, rename_errno, 0, 0);
    errno = 0;
    int unlink_result = unlink(moved);
    int unlink_errno = unlink_result < 0 ? errno : 0;
    record_operation(result, emit, context, "inotify-delete", unlink_result, unlink_errno, 0, 0);
    struct event_summary summary = {0};
    int drain_result = fd >= 0 ? drain_inotify(fd, &summary, -1, -1) : -1;
    if (fd >= 0) record_operation(result, emit, context, "inotify-read-rename-stream", drain_result, drain_result < 0 ? errno : 0, 0, 0);
    else record_skipped(result, emit, context, "inotify-read-rename-stream", init_errno);
    record_check(result, emit, context, "inotify-rename-events", "create", (summary.create_mask & IN_CREATE) != 0, 1);
    record_check(result, emit, context, "inotify-rename-events", "create-watch-descriptor", summary.create_wd == watch, 1);
    record_check(result, emit, context, "inotify-rename-events", "rename-from", (summary.moved_from_mask & IN_MOVED_FROM) != 0, 1);
    record_check(result, emit, context, "inotify-rename-events", "rename-from-watch-descriptor", summary.moved_from_wd == watch, 1);
    record_check(result, emit, context, "inotify-rename-events", "rename-to", (summary.moved_to_mask & IN_MOVED_TO) != 0, 1);
    record_check(result, emit, context, "inotify-rename-events", "rename-to-watch-descriptor", summary.moved_to_wd == watch, 1);
    record_check(result, emit, context, "inotify-rename-events", "matching-cookie",
                 summary.rename_from_cookie != 0 && summary.rename_from_cookie == summary.rename_to_cookie, 1);
    record_check(result, emit, context, "inotify-rename-events", "rename-order",
                 summary.create_index < summary.moved_from_index && summary.moved_from_index < summary.moved_to_index &&
                     summary.moved_to_index < summary.delete_index, 1);
    record_check(result, emit, context, "inotify-rename-events", "delete-watch-descriptor", summary.delete_wd == watch, 1);
    record_check(result, emit, context, "inotify-rename-events", "rename-from-name", summary.rename_from_name, 1);
    record_check(result, emit, context, "inotify-rename-events", "rename-to-name", summary.rename_to_name, 1);
    record_check(result, emit, context, "inotify-rename-events", "delete", (summary.delete_mask & IN_DELETE) != 0, 1);
    record_check(result, emit, context, "inotify-rename-events", "well-formed", !summary.malformed, 1);
    int rm_result = watch >= 0 ? inotify_rm_watch(fd, watch) : -1;
    int rm_errno = rm_result < 0 ? errno : 0;
    struct event_summary ignored = {0};
    int ignored_read = fd >= 0 ? drain_inotify(fd, &ignored, -1, -1) : -1;
    if (watch >= 0) record_operation(result, emit, context, "inotify-remove-watch", rm_result, rm_errno, 0, 0);
    else record_skipped(result, emit, context, "inotify-remove-watch", watch_errno ? watch_errno : init_errno);
    record_check(result, emit, context, "inotify-remove-watch", "ignored-event", (ignored.ignored_mask & IN_IGNORED) != 0, 1);
    record_check(result, emit, context, "inotify-remove-watch", "ignored-watch-descriptor", ignored.ignored_wd == watch, 1);
    record_check(result, emit, context, "inotify-remove-watch", "single-ordered-event",
                 ignored.event_count == 1 && ignored.ignored_index == 0 && ignored.ignored_mask == IN_IGNORED, 1);
    if (fd >= 0) record_operation(result, emit, context, "inotify-read-ignored", ignored_read, ignored_read < 0 ? errno : 0, 0, 0);
    else record_skipped(result, emit, context, "inotify-read-ignored", init_errno);

    int close_result = fd >= 0 ? close(fd) : -1;
    if (fd >= 0) record_operation(result, emit, context, "inotify-close", close_result, close_result < 0 ? errno : 0, 0, 0);
    else record_skipped(result, emit, context, "inotify-close", init_errno);
    errno = 0;
    int closed_flags = close_result == 0 ? fcntl(fd, F_GETFD) : -1;
    int closed_errno = closed_flags < 0 ? errno : 0;
    if (close_result == 0) record_operation(result, emit, context, "inotify-closed-fd", closed_flags, closed_errno, -1, EBADF);
    else record_skipped(result, emit, context, "inotify-closed-fd", init_errno ? init_errno : EBADF);
    (void)rmdir(directory);
}

static void test_inotify_unlink(const char *root, struct vfs_path_result *result,
                                vfs_path_emit_fn emit, void *context) {
    char path[PATH_MAX];
    if (make_path(path, sizeof(path), root, "watched-unlink") != 0) return;
    int file = open(path, O_CREAT | O_EXCL | O_RDWR | O_CLOEXEC, 0600);
    int file_errno = file < 0 ? errno : 0;
    int fd = inotify_init1(IN_CLOEXEC | IN_NONBLOCK);
    int fd_errno = fd < 0 ? errno : 0;
    record_fd_operation(result, emit, context, "inotify-unlink-init", fd, fd_errno);
    int watch = file >= 0 && fd >= 0 ? inotify_add_watch(fd, path, IN_DELETE_SELF | IN_ATTRIB) : -1;
    int watch_errno = watch < 0 ? errno : 0;
    if (fd >= 0 && file >= 0) record_fd_operation(result, emit, context, "inotify-unlink-watch", watch, watch_errno);
    else record_fd_skipped(result, emit, context, "inotify-unlink-watch", fd_errno ? fd_errno : file_errno ? file_errno : EBADF);
    record_check(result, emit, context, "inotify-unlink", "watch-created", watch >= 0, 1);
    int unlink_result = unlink(path);
    int unlink_errno = unlink_result < 0 ? errno : 0;
    record_operation(result, emit, context, "inotify-unlink", unlink_result, unlink_errno, 0, 0);
    struct event_summary before_close = {0};
    int preclose_read = fd >= 0 ? drain_inotify(fd, &before_close, -1, -1) : -1;
    if (fd >= 0) record_operation(result, emit, context, "inotify-unlink-preclose-read", preclose_read, preclose_read < 0 ? errno : 0, 0, 0);
    else record_skipped(result, emit, context, "inotify-unlink-preclose-read", fd_errno ? fd_errno : EBADF);
    record_check(result, emit, context, "inotify-unlink-preclose-events", "no-delete-self-before-close",
                 (before_close.delete_self_mask & IN_DELETE_SELF) == 0, 1);
    record_check(result, emit, context, "inotify-unlink-preclose-events", "no-ignored-before-close",
                 (before_close.ignored_mask & IN_IGNORED) == 0, 1);
    int file_close = file >= 0 ? close(file) : -1;
    int file_close_errno = file_close < 0 ? errno : 0;
    if (file >= 0) record_operation(result, emit, context, "inotify-unlink-last-file-close", file_close, file_close_errno, 0, 0);
    else record_skipped(result, emit, context, "inotify-unlink-last-file-close", file_errno ? file_errno : EBADF);
    file = -1;
    struct event_summary summary = {0};
    int read_result = fd >= 0 ? drain_inotify(fd, &summary, -1, -1) : -1;
    if (fd >= 0) record_operation(result, emit, context, "inotify-unlink-read", read_result, read_result < 0 ? errno : 0, 0, 0);
    else record_skipped(result, emit, context, "inotify-unlink-read", fd_errno ? fd_errno : EBADF);
    record_check(result, emit, context, "inotify-unlink-events", "delete-self", (summary.delete_self_mask & IN_DELETE_SELF) != 0, 1);
    record_check(result, emit, context, "inotify-unlink-events", "delete-self-watch-descriptor", summary.delete_self_wd == watch, 1);
    record_check(result, emit, context, "inotify-unlink-events", "ignored", (summary.ignored_mask & IN_IGNORED) != 0, 1);
    record_check(result, emit, context, "inotify-unlink-events", "ignored-watch-descriptor", summary.ignored_wd == watch, 1);
    record_check(result, emit, context, "inotify-unlink-events", "post-close-event-order",
                 summary.event_count == 2 && summary.delete_self_index == 0 && summary.ignored_index == 1 &&
                     summary.delete_self_mask == IN_DELETE_SELF && summary.ignored_mask == IN_IGNORED, 1);
    if (fd >= 0) close(fd);
    if (file >= 0) close(file);
    (void)unlink(path);
}

static void test_inotify_overflow(const char *root, struct vfs_path_result *result,
                                  vfs_path_emit_fn emit, void *context) {
    char directory[PATH_MAX], path_a[PATH_MAX], path_b[PATH_MAX];
    if (make_path(directory, sizeof(directory), root, "overflow-watch") != 0 ||
        make_path(path_a, sizeof(path_a), directory, "a") != 0 ||
        make_path(path_b, sizeof(path_b), directory, "b") != 0) return;
    int mkdir_result = mkdir(directory, 0700);
    record_operation(result, emit, context, "inotify-overflow-directory", mkdir_result, mkdir_result < 0 ? errno : 0, 0, 0);
    int file_a = mkdir_result == 0 ? open(path_a, O_CREAT | O_EXCL | O_RDWR | O_CLOEXEC, 0600) : -1;
    int file_a_errno = file_a < 0 ? errno : 0;
    int file_b = mkdir_result == 0 ? open(path_b, O_CREAT | O_EXCL | O_RDWR | O_CLOEXEC, 0600) : -1;
    int file_b_errno = file_b < 0 ? errno : 0;
    int fd = inotify_init1(IN_CLOEXEC | IN_NONBLOCK);
    int fd_errno = fd < 0 ? errno : 0;
    record_fd_operation(result, emit, context, "inotify-overflow-init", fd, fd_errno);
    int watch_a = file_a >= 0 && fd >= 0 ? inotify_add_watch(fd, path_a, IN_ATTRIB) : -1;
    int watch_a_errno = watch_a < 0 ? errno : 0;
    if (file_a >= 0 && fd >= 0) record_fd_operation(result, emit, context, "inotify-overflow-watch-a", watch_a, watch_a_errno);
    else record_fd_skipped(result, emit, context, "inotify-overflow-watch-a", fd_errno ? fd_errno : file_a_errno ? file_a_errno : EBADF);
    int watch_b = file_b >= 0 && fd >= 0 ? inotify_add_watch(fd, path_b, IN_ATTRIB) : -1;
    int watch_b_errno = watch_b < 0 ? errno : 0;
    if (file_b >= 0 && fd >= 0) record_fd_operation(result, emit, context, "inotify-overflow-watch-b", watch_b, watch_b_errno);
    else record_fd_skipped(result, emit, context, "inotify-overflow-watch-b", fd_errno ? fd_errno : file_b_errno ? file_b_errno : EBADF);
    int limit_errno = 0;
    unsigned int queue_limit = read_queue_limit(&limit_errno);
    bool limit_valid = queue_limit > 0 && queue_limit < OVERFLOW_EVENT_LIMIT;
    record(result, emit, context, "inotify-overflow-limit", "value", queue_limit, limit_errno, limit_valid);
    record_check(result, emit, context, "inotify-overflow-limit", "valid", limit_valid, 1);
    bool watches_created = watch_a >= 0 && watch_b >= 0;
    record_check(result, emit, context, "inotify-overflow-setup", "watches-created", watches_created, 1);
    unsigned int operations = limit_valid && watches_created && file_a >= 0 && file_b >= 0 ? queue_limit + 64 : 0;
    unsigned int completed = 0;
    int mutation_errno = 0;
    for (unsigned int i = 0; i < operations; i++) {
        int target_fd = (i & 1U) == 0 ? file_a : file_b;
        mode_t mode = ((i / 2U) & 1U) == 0 ? 0644 : 0600;
        if (fchmod(target_fd, mode) != 0) { mutation_errno = errno; break; }
        completed++;
    }
    record_check(result, emit, context, "inotify-overflow-mutations", "completed", completed == operations, 1);
    record_check(result, emit, context, "inotify-overflow-mutations", "errno", mutation_errno, 0);
    struct event_summary summary = {0};
    int drain_result = fd >= 0 ? drain_inotify(fd, &summary, watch_a, watch_b) : -1;
    if (fd >= 0) record_operation(result, emit, context, "inotify-overflow-drain", drain_result, drain_result < 0 ? errno : 0, 0, 0);
    else record_skipped(result, emit, context, "inotify-overflow-drain", fd_errno ? fd_errno : EBADF);
    record_check(result, emit, context, "inotify-overflow", "queue-overflow-event", summary.overflow, 1);
    record_check(result, emit, context, "inotify-overflow", "well-formed", !summary.malformed, 1);
    record_check(result, emit, context, "inotify-overflow", "ordinary-event-count-exact",
                 summary.ordinary_event_count == queue_limit, 1);
    record_check(result, emit, context, "inotify-overflow", "single-overflow-event", summary.overflow_count, 1);
    record_check(result, emit, context, "inotify-overflow", "event-count-exact",
                 summary.event_count == (size_t)queue_limit + 1, 1);
    record_check(result, emit, context, "inotify-overflow", "overflow-after-ordinary-events",
                 summary.overflow_index == queue_limit && summary.overflow_sequence_valid, 1);
    record_check(result, emit, context, "inotify-overflow", "overflow-watch-descriptor", summary.overflow_wd, -1);
    record_check(result, emit, context, "inotify-overflow", "overflow-mask", summary.overflow_mask, IN_Q_OVERFLOW);
    record_check(result, emit, context, "inotify-overflow", "overflow-cookie", summary.overflow_cookie, 0);
    record_check(result, emit, context, "inotify-overflow", "overflow-empty-payload", summary.overflow_payload_empty, 1);
    if (fd >= 0 && watch_a >= 0) (void)inotify_rm_watch(fd, watch_a);
    if (fd >= 0 && watch_b >= 0) (void)inotify_rm_watch(fd, watch_b);
    if (fd >= 0) close(fd);
    if (file_a >= 0) close(file_a);
    if (file_b >= 0) close(file_b);
    int cleanup_a = file_a >= 0 ? unlink(path_a) : 0;
    int cleanup_a_errno = cleanup_a < 0 ? errno : 0;
    record_operation(result, emit, context, "inotify-overflow-cleanup-a", cleanup_a, cleanup_a_errno, 0, 0);
    int cleanup_b = file_b >= 0 ? unlink(path_b) : 0;
    int cleanup_b_errno = cleanup_b < 0 ? errno : 0;
    record_operation(result, emit, context, "inotify-overflow-cleanup-b", cleanup_b, cleanup_b_errno, 0, 0);
    int cleanup_dir = rmdir(directory);
    int cleanup_dir_errno = cleanup_dir < 0 ? errno : 0;
    record_operation(result, emit, context, "inotify-overflow-cleanup-directory", cleanup_dir, cleanup_dir_errno, 0, 0);
}

static void test_inotify_unmount(const char *root, struct vfs_path_result *result,
                                 vfs_path_emit_fn emit, void *context) {
    char target[PATH_MAX];
    if (make_path(target, sizeof(target), root, "mount-target") != 0) return;
    int target_result = mkdir(target, 0700);
    record_check(result, emit, context, "inotify-unmount-setup", "directories-created",
                 target_result == 0, 1);
    int namespace_fd = open("/proc/self/ns/mnt", O_RDONLY | O_CLOEXEC);
    int save_errno = namespace_fd < 0 ? errno : 0;
    record_operation(result, emit, context, "inotify-mount-namespace-save",
                     namespace_fd < 0 ? -1 : 0, save_errno, 0, 0);
    int unshare_result = namespace_fd >= 0 ? unshare(CLONE_NEWNS) : -1;
    int unshare_errno = unshare_result < 0 ? errno : 0;
    if (namespace_fd >= 0) record_operation(result, emit, context, "inotify-mount-namespace", unshare_result, unshare_errno, 0, 0);
    else record_skipped(result, emit, context, "inotify-mount-namespace", save_errno);
    int private_result = unshare_result == 0 ? mount(NULL, "/", NULL, MS_REC | MS_PRIVATE, NULL) : -1;
    int private_errno = private_result < 0 ? (unshare_result == 0 ? errno : unshare_errno) : 0;
    if (unshare_result == 0) record_operation(result, emit, context, "inotify-mount-private", private_result, private_errno, 0, 0);
    else record_skipped(result, emit, context, "inotify-mount-private", unshare_errno);
    int mount_result = private_result == 0 ? mount("tmpfs", target, "tmpfs", 0, NULL) : -1;
    int mount_errno = mount_result < 0 ? (private_result == 0 ? errno : private_errno) : 0;
    if (private_result == 0) record_operation(result, emit, context, "inotify-tmpfs-mount", mount_result, mount_errno, 0, 0);
    else record_skipped(result, emit, context, "inotify-tmpfs-mount", private_errno);
    int fd = inotify_init1(IN_CLOEXEC | IN_NONBLOCK);
    int fd_errno = fd < 0 ? errno : 0;
    record_fd_operation(result, emit, context, "inotify-unmount-init", fd, fd_errno);
    int watch = fd >= 0 && mount_result == 0 ? inotify_add_watch(fd, target, IN_UNMOUNT | IN_IGNORED) : -1;
    int watch_errno = watch < 0 ? errno : 0;
    if (fd >= 0 && mount_result == 0) record_fd_operation(result, emit, context, "inotify-unmount-add-watch", watch, watch_errno);
    else record_fd_skipped(result, emit, context, "inotify-unmount-add-watch", fd_errno ? fd_errno : mount_errno);
    record_check(result, emit, context, "inotify-unmount-watch", "watch-created", watch >= 0, 1);
    int unmount_result = mount_result == 0 ? umount2(target, 0) : -1;
    int unmount_errno = unmount_result < 0 ? (mount_result == 0 ? errno : mount_errno) : 0;
    if (mount_result == 0) record_operation(result, emit, context, "inotify-unmount", unmount_result, unmount_errno, 0, 0);
    else record_skipped(result, emit, context, "inotify-unmount", mount_errno);
    struct event_summary summary = {0};
    int read_result = fd >= 0 ? drain_inotify(fd, &summary, -1, -1) : -1;
    if (fd >= 0) record_operation(result, emit, context, "inotify-unmount-read", read_result, read_result < 0 ? errno : 0, 0, 0);
    else record_skipped(result, emit, context, "inotify-unmount-read", fd_errno ? fd_errno : EBADF);
    record_check(result, emit, context, "inotify-unmount-events", "unmount", (summary.unmount_mask & IN_UNMOUNT) != 0, 1);
    record_check(result, emit, context, "inotify-unmount-events", "unmount-watch-descriptor", summary.unmount_wd == watch, 1);
    record_check(result, emit, context, "inotify-unmount-events", "unmount-mask", summary.unmount_mask, IN_UNMOUNT | IN_ISDIR);
    record_check(result, emit, context, "inotify-unmount-events", "unmount-cookie", summary.unmount_cookie, 0);
    record_check(result, emit, context, "inotify-unmount-events", "unmount-length", summary.unmount_len, 0);
    record_check(result, emit, context, "inotify-unmount-events", "ignored", (summary.ignored_mask & IN_IGNORED) != 0, 1);
    record_check(result, emit, context, "inotify-unmount-events", "ignored-watch-descriptor", summary.ignored_wd == watch, 1);
    record_check(result, emit, context, "inotify-unmount-events", "ignored-mask", summary.ignored_mask, IN_IGNORED);
    record_check(result, emit, context, "inotify-unmount-events", "unmount-before-ignored",
                 summary.event_count == 2 && summary.unmount_index == 0 && summary.ignored_index == 1, 1);
    if (mount_result == 0 && unmount_result < 0) (void)umount2(target, MNT_DETACH);
    int close_fd = fd >= 0 ? close(fd) : -1;
    if (fd >= 0) record_operation(result, emit, context, "inotify-unmount-close", close_fd, close_fd < 0 ? errno : 0, 0, 0);
    else record_skipped(result, emit, context, "inotify-unmount-close", fd_errno ? fd_errno : EBADF);
    int restore_result = namespace_fd >= 0 && unshare_result == 0 ? setns(namespace_fd, CLONE_NEWNS) : -1;
    int restore_errno = restore_result < 0 ? (unshare_result == 0 ? errno : unshare_errno) : 0;
    if (unshare_result == 0) {
        record_operation(result, emit, context, "inotify-mount-namespace-restore", restore_result, restore_errno, 0, 0);
        if (restore_result != 0) result->error = VFS_PATH_CLEANUP_FAILED;
    }
    else record_skipped(result, emit, context, "inotify-mount-namespace-restore", unshare_errno ? unshare_errno : save_errno);
    int close_namespace = namespace_fd >= 0 ? close(namespace_fd) : -1;
    if (namespace_fd >= 0) record_operation(result, emit, context, "inotify-mount-namespace-fd-close", close_namespace,
                                             close_namespace < 0 ? errno : 0, 0, 0);
    else record_skipped(result, emit, context, "inotify-mount-namespace-fd-close", save_errno ? save_errno : EBADF);
    if (close_namespace != 0 && namespace_fd >= 0) result->error = VFS_PATH_CLEANUP_FAILED;
    int cleanup_target = rmdir(target);
    int cleanup_target_errno = cleanup_target < 0 ? errno : 0;
    record_operation(result, emit, context, "inotify-unmount-cleanup-target", cleanup_target, cleanup_target_errno, 0, 0);
}

struct vfs_path_result locks_notify_run(const char *mount_root, vfs_path_emit_fn emit, void *context) {
    struct vfs_path_result result = {.emitted = 0, .error = VFS_PATH_SETUP_FAILED};
    if (mount_root == NULL || emit == NULL) return result;
    char scratch[PATH_MAX];
    int length = snprintf(scratch, sizeof(scratch), "%s/.lc30-locks-XXXXXX", mount_root);
    if (length < 0 || (size_t)length >= sizeof(scratch)) return result;
    if (mkdtemp(scratch) == NULL) return result;
    result.error = VFS_PATH_OK;
    test_posix_lifetimes(scratch, &result, emit, context);
    test_posix_private_unshare(scratch, &result, emit, context, false);
    test_posix_private_unshare(scratch, &result, emit, context, true);
    test_posix_ofd_cross_owner(scratch, &result, emit, context);
    test_lock_exec(scratch, &result, emit, context, 0);
    test_lock_exec(scratch, &result, emit, context, 1);
    test_lock_exec(scratch, &result, emit, context, 2);
    test_ofd_lifetimes(scratch, &result, emit, context);
    test_lock_fork_close(scratch, &result, emit, context, 1);
    test_flock_lifetimes(scratch, &result, emit, context);
    test_lock_fork_close(scratch, &result, emit, context, 2);
    record_wait_result(scratch, &result, emit, context, "posix-wait-interrupted", 0);
    record_wait_result(scratch, &result, emit, context, "ofd-wait-interrupted", 1);
    record_wait_result(scratch, &result, emit, context, "flock-wait-interrupted", 2);
    test_inotify_lifecycle(scratch, &result, emit, context);
    test_inotify_unlink(scratch, &result, emit, context);
    test_inotify_overflow(scratch, &result, emit, context);
    test_inotify_unmount(scratch, &result, emit, context);
    int cleanup_result = rmdir(scratch);
    int cleanup_errno = cleanup_result < 0 ? errno : 0;
    record_operation(&result, emit, context, "scratch-cleanup", cleanup_result, cleanup_errno, 0, 0);
    if (cleanup_result != 0) result.error = VFS_PATH_CLEANUP_FAILED;
    return result;
}
