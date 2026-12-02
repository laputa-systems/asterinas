// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include "memory.h"

#include <errno.h>
#include <fcntl.h>
#include <linux/membarrier.h>
#include <stdint.h>
#include <signal.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifndef MAP_FIXED_NOREPLACE
#define MAP_FIXED_NOREPLACE 0x100000
#endif
#ifndef F_ADD_SEALS
#define F_ADD_SEALS 1033
#define F_GET_SEALS 1034
#define F_SEAL_SEAL 0x0001
#define F_SEAL_SHRINK 0x0002
#define F_SEAL_GROW 0x0004
#define F_SEAL_WRITE 0x0008
#endif

#define PAGE_SIZE 4096
#define MAX_OBSERVATIONS 20
#define CHILD_WAIT_STEPS 200
#define CHILD_WAIT_NS 10000000L

struct memory_outcome { unsigned int observed; long value[MAX_OBSERVATIONS]; bool cleanup_failed; enum probe_error error; };
struct memory_case { const char *id; const char *names[MAX_OBSERVATIONS]; const long expected[MAX_OBSERVATIONS]; size_t count; void (*run)(struct memory_outcome *); };

static void record(struct memory_outcome *out, size_t index, long value) {
    out->value[index] = value;
    out->observed |= 1u << index;
}

static void release_map(struct memory_outcome *out, void *address, size_t length) {
    if (munmap(address, length)) out->cleanup_failed = true;
}

static void close_resource(struct memory_outcome *out, int fd) {
    if (close(fd)) out->cleanup_failed = true;
}

static bool collect_child(struct memory_outcome *out, pid_t child, size_t base) {
    int wait_status = 0;
    pid_t waited = -1;
    bool timed_out = false;
    for (int i = 0; i < CHILD_WAIT_STEPS; i++) {
        waited = waitpid(child, &wait_status, WNOHANG);
        if (waited == child) break;
        if (waited < 0 && errno != EINTR) break;
        struct timespec delay = {.tv_nsec = CHILD_WAIT_NS};
        nanosleep(&delay, NULL);
    }
    if (waited != child) {
        timed_out = true;
        (void)kill(child, SIGKILL);
        for (int i = 0; i < CHILD_WAIT_STEPS; i++) {
            waited = waitpid(child, &wait_status, WNOHANG);
            if (waited == child) break;
            if (waited < 0 && errno != EINTR) break;
            struct timespec delay = {.tv_nsec = CHILD_WAIT_NS};
            nanosleep(&delay, NULL);
        }
    }
    record(out, base, waited == child);
    if (waited != child) {
        out->error = PROBE_WORKER_FAILED;
        return false;
    }
    record(out, base + 1, WIFEXITED(wait_status));
    record(out, base + 2, WIFEXITED(wait_status) ? WEXITSTATUS(wait_status) : -1);
    record(out, base + 3, WIFSIGNALED(wait_status) ? WTERMSIG(wait_status) : 0);
    if (timed_out) out->error = PROBE_WORKER_FAILED;
    return true;
}

static void anonymous_map(struct memory_outcome *out) {
    unsigned char *page = mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE,
                               MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (page == MAP_FAILED) { record(out, 0, -1); return; }
    record(out, 0, 0);
    page[0] = 0x5a;
    record(out, 1, page[0]);
    release_map(out, page, PAGE_SIZE);
}

static void file_cow(struct memory_outcome *out) {
    int fd = memfd_create("qual-memory", 0);
    if (fd < 0 || ftruncate(fd, PAGE_SIZE)) { out->error = PROBE_SETUP_FAILED; if (fd >= 0) close_resource(out, fd); return; }
    unsigned char initial = 'a';
    if (pwrite(fd, &initial, 1, 0) != 1) { out->error = PROBE_SETUP_FAILED; close_resource(out, fd); return; }
    unsigned char *shared = mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    unsigned char *private = mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
    if (shared == MAP_FAILED || private == MAP_FAILED) {
        out->error = PROBE_SETUP_FAILED;
        if (shared != MAP_FAILED) release_map(out, shared, PAGE_SIZE);
        if (private != MAP_FAILED) release_map(out, private, PAGE_SIZE);
        close_resource(out, fd); return;
    }
    /* Dirty the private page before the fork so this check exercises private COW. */
    private[0] = 'p';
    unsigned char private_before = private[0];
    pid_t child = fork();
    if (!child) { shared[0] = 's'; private[0] = 'c'; _exit(0); }
    if (child < 0) {
        out->error = PROBE_SETUP_FAILED;
    } else if (collect_child(out, child, 0)) {
        record(out, 4, private_before);
        record(out, 5, shared[0]);
        record(out, 6, private[0]);
    }
    release_map(out, shared, PAGE_SIZE); release_map(out, private, PAGE_SIZE); close_resource(out, fd);
}

static void protection_change(struct memory_outcome *out) {
    unsigned char *page = mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE,
                               MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (page == MAP_FAILED) { out->error = PROBE_SETUP_FAILED; return; }
    page[0] = 0x31;
    errno = 0;
    int first = mprotect(page, PAGE_SIZE, PROT_READ);
    int first_error = errno;
    record(out, 0, first);
    record(out, 1, first_error);
    if (!first) {
        record(out, 2, page[0]);
        pid_t child = fork();
        if (child == 0) { volatile unsigned char *readonly_page = page; readonly_page[0] = 0x7f; _exit(0); }
        if (child < 0) out->error = PROBE_SETUP_FAILED;
        else collect_child(out, child, 3);
    }
    errno = 0;
    int second = mprotect(page, PAGE_SIZE, PROT_READ | PROT_WRITE);
    int second_error = errno;
    record(out, 7, second);
    record(out, 8, second_error);
    if (!second) { page[0] = 0x42; record(out, 9, page[0]); }
    release_map(out, page, PAGE_SIZE);
}

static void fixed_noreplace(struct memory_outcome *out) {
    unsigned char *range = mmap(NULL, PAGE_SIZE * 3, PROT_NONE,
                                MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (range == MAP_FAILED) { out->error = PROBE_SETUP_FAILED; return; }
    unsigned char *page = range + PAGE_SIZE;
    record(out, 0, 0);
    int released = munmap(page, PAGE_SIZE);
    record(out, 1, released);
    if (released) { out->error = PROBE_SETUP_FAILED; release_map(out, range, PAGE_SIZE * 3); return; }
    errno = 0;
    void *placed = mmap(page, PAGE_SIZE, PROT_READ | PROT_WRITE,
                        MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE, -1, 0);
    int placement_error = errno;
    record(out, 2, placed == page ? 0 : -1);
    record(out, 3, placement_error);
    if (placed == MAP_FAILED) {
        release_map(out, range, PAGE_SIZE); release_map(out, range + 2 * PAGE_SIZE, PAGE_SIZE);
        return;
    }
    if (placed != page) release_map(out, placed, PAGE_SIZE);
    else page[0] = 0x66;
    if (placed != page) { release_map(out, range, PAGE_SIZE); release_map(out, range + 2 * PAGE_SIZE, PAGE_SIZE); return; }
    errno = 0;
    void *duplicate = mmap(page, PAGE_SIZE, PROT_READ | PROT_WRITE,
                           MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE, -1, 0);
    int error = errno;
    record(out, 4, duplicate == MAP_FAILED ? -1 : 0);
    record(out, 5, error);
    record(out, 6, page[0]);
    if (duplicate != MAP_FAILED && duplicate != page) release_map(out, duplicate, PAGE_SIZE);
    release_map(out, range, PAGE_SIZE); release_map(out, page, PAGE_SIZE); release_map(out, range + 2 * PAGE_SIZE, PAGE_SIZE);
}

static void eof_sigbus(struct memory_outcome *out) {
    int fd = memfd_create("qual-eof", 0);
    if (fd < 0 || ftruncate(fd, PAGE_SIZE)) { out->error = PROBE_SETUP_FAILED; if (fd >= 0) close_resource(out, fd); return; }
    unsigned char *map = mmap(NULL, PAGE_SIZE * 2, PROT_READ, MAP_PRIVATE, fd, 0);
    if (map == MAP_FAILED) { out->error = PROBE_SETUP_FAILED; close_resource(out, fd); return; }
    pid_t child = fork();
    if (!child) { volatile unsigned char byte = map[PAGE_SIZE]; (void)byte; _exit(0); }
    if (child < 0) out->error = PROBE_SETUP_FAILED;
    else collect_child(out, child, 0);
    release_map(out, map, PAGE_SIZE * 2); close_resource(out, fd);
}

static void memfd_seals(struct memory_outcome *out) {
    int fd = memfd_create("qual-seals", MFD_ALLOW_SEALING);
    if (fd < 0) { out->error = PROBE_SETUP_FAILED; return; }
    int sealed = fcntl(fd, F_ADD_SEALS, F_SEAL_WRITE | F_SEAL_GROW | F_SEAL_SHRINK);
    record(out, 0, sealed);
    errno = 0;
    ssize_t wrote = pwrite(fd, "x", 1, 0);
    int write_error = errno;
    record(out, 1, wrote);
    record(out, 2, write_error);
    errno = 0;
    int resized = ftruncate(fd, 1);
    int resize_error = errno;
    record(out, 3, resized);
    record(out, 4, resize_error);
    int mask = fcntl(fd, F_GET_SEALS);
    record(out, 5, mask);
    int add_seal = fcntl(fd, F_ADD_SEALS, F_SEAL_SEAL);
    record(out, 6, add_seal);
    errno = 0;
    int after = fcntl(fd, F_ADD_SEALS, F_SEAL_FUTURE_WRITE);
    int after_error = errno;
    record(out, 7, after);
    record(out, 8, after_error);
    close_resource(out, fd);
}

static void independent_seal(struct memory_outcome *out, char initial, int seal, int operation) {
    int fd = memfd_create("qual-seal-operation", MFD_ALLOW_SEALING);
    if (fd < 0) { out->error = PROBE_SETUP_FAILED; return; }
    if (ftruncate(fd, 1) || pwrite(fd, &initial, 1, 0) != 1) {
        out->error = PROBE_SETUP_FAILED;
        close_resource(out, fd);
        return;
    }
    errno = 0;
    int add_result = fcntl(fd, F_ADD_SEALS, seal);
    int add_error = errno;
    record(out, 0, add_result);
    record(out, 1, add_error);
    errno = 0;
    long operation_result;
    if (operation == 0) operation_result = pwrite(fd, "x", 1, 0);
    else operation_result = ftruncate(fd, operation == 1 ? 2 : 0);
    int operation_error = errno;
    record(out, 2, operation_result);
    record(out, 3, operation_error);
    struct stat metadata;
    if (!fstat(fd, &metadata)) record(out, 4, metadata.st_size);
    else out->error = PROBE_WORKER_FAILED;
    char byte = 0;
    ssize_t got = pread(fd, &byte, 1, 0);
    record(out, 5, got);
    record(out, 6, (unsigned char)byte);
    close_resource(out, fd);
}

static void independent_write_seal(struct memory_outcome *out) {
    independent_seal(out, 'w', F_SEAL_WRITE, 0);
}

static void independent_grow_seal(struct memory_outcome *out) {
    independent_seal(out, 'g', F_SEAL_GROW, 1);
}

static void independent_shrink_seal(struct memory_outcome *out) {
    independent_seal(out, 's', F_SEAL_SHRINK, 2);
}

static void mincore_page(struct memory_outcome *out) {
    unsigned char *page = mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE,
                               MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (page == MAP_FAILED) { out->error = PROBE_SETUP_FAILED; return; }
    page[0] = 0x77;
    unsigned char residency = 0;
    errno = 0;
    int result = mincore(page, PAGE_SIZE, &residency);
    int error = errno;
    record(out, 0, result);
    record(out, 1, error);
    record(out, 2, !result);
    if (!result) record(out, 3, residency & 1);
    release_map(out, page, PAGE_SIZE);
}

#define MLOCK_CHILD_SLOTS 12
struct mlock_payload { unsigned int observed; long values[MLOCK_CHILD_SLOTS]; int setup_result; int setup_errno; uid_t effective_uid; rlim_t lock_limit; bool identity_observed; };

static void mlock_child_record(struct mlock_payload *payload, size_t index, long value) {
    payload->values[index] = value;
    payload->observed |= 1u << index;
}

static void mlock_child(struct mlock_payload *payload, int output_fd, unsigned char *pages) {
    struct rlimit limit;
    payload->setup_result = -1;
    if (getrlimit(RLIMIT_MEMLOCK, &limit)) { payload->setup_errno = errno; goto send; }
    if (geteuid() != 0 && limit.rlim_max < PAGE_SIZE) { payload->setup_errno = EPERM; goto send; }
    limit.rlim_cur = PAGE_SIZE;
    limit.rlim_max = PAGE_SIZE;
    if (setrlimit(RLIMIT_MEMLOCK, &limit)) { payload->setup_errno = errno; goto send; }
    if (geteuid() == 0 && (setresgid(1000, 1000, 1000) || setresuid(1000, 1000, 1000))) {
        payload->setup_errno = errno;
        goto send;
    }
    if (!geteuid()) { payload->setup_errno = EPERM; goto send; }
    if (getrlimit(RLIMIT_MEMLOCK, &limit)) { payload->setup_errno = errno; goto send; }
    payload->setup_result = 0;
    payload->setup_errno = 0;
    payload->effective_uid = geteuid();
    payload->lock_limit = limit.rlim_cur;
    payload->identity_observed = true;

    errno = 0;
    int result = mlock(pages, PAGE_SIZE);
    mlock_child_record(payload, 0, result);
    mlock_child_record(payload, 1, errno);
    errno = 0;
    result = mlock(pages + PAGE_SIZE / 2, PAGE_SIZE / 2);
    mlock_child_record(payload, 2, result);
    mlock_child_record(payload, 3, errno);
    errno = 0;
    result = mlock(pages + PAGE_SIZE, PAGE_SIZE);
    mlock_child_record(payload, 4, result);
    mlock_child_record(payload, 5, errno);
    errno = 0;
    result = munlock(pages, PAGE_SIZE);
    mlock_child_record(payload, 6, result);
    mlock_child_record(payload, 7, errno);
    errno = 0;
    result = mlock(pages + PAGE_SIZE, PAGE_SIZE);
    mlock_child_record(payload, 8, result);
    mlock_child_record(payload, 9, errno);
    errno = 0;
    result = munlock(pages + PAGE_SIZE, PAGE_SIZE);
    mlock_child_record(payload, 10, result);
    mlock_child_record(payload, 11, errno);
send:
    ssize_t sent;
    do { sent = write(output_fd, payload, sizeof(*payload)); } while (sent < 0 && errno == EINTR);
    _exit(sent == sizeof(*payload) ? 0 : 2);
}

static void bounded_mlock(struct memory_outcome *out) {
    unsigned char *pages = mmap(NULL, PAGE_SIZE * 2, PROT_READ | PROT_WRITE,
                                MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (pages == MAP_FAILED) { out->error = PROBE_SETUP_FAILED; return; }
    pages[0] = 1;
    pages[PAGE_SIZE] = 2;
    int pipefd[2];
    if (pipe2(pipefd, O_CLOEXEC)) { out->error = PROBE_SETUP_FAILED; release_map(out, pages, PAGE_SIZE * 2); return; }
    int read_flags = fcntl(pipefd[0], F_GETFL);
    if (read_flags < 0 || fcntl(pipefd[0], F_SETFL, read_flags | O_NONBLOCK)) {
        out->error = PROBE_SETUP_FAILED;
        close_resource(out, pipefd[0]); close_resource(out, pipefd[1]); release_map(out, pages, PAGE_SIZE * 2); return;
    }
    pid_t child = fork();
    if (!child) {
        if (close(pipefd[0])) _exit(2);
        struct mlock_payload payload = {0};
        mlock_child(&payload, pipefd[1], pages);
    }
    if (child < 0) {
        out->error = PROBE_SETUP_FAILED;
        close_resource(out, pipefd[0]); close_resource(out, pipefd[1]); release_map(out, pages, PAGE_SIZE * 2); return;
    }
    close_resource(out, pipefd[1]);
    struct mlock_payload payload = {0};
    bool received = false;
    for (int i = 0; i < CHILD_WAIT_STEPS; i++) {
        ssize_t count = read(pipefd[0], &payload, sizeof(payload));
        if (count == sizeof(payload)) { received = true; break; }
        if (count == 0 || (count < 0 && errno != EAGAIN && errno != EINTR)) break;
        struct timespec delay = {.tv_nsec = CHILD_WAIT_NS};
        nanosleep(&delay, NULL);
    }
    collect_child(out, child, 0);
    close_resource(out, pipefd[0]);
    release_map(out, pages, PAGE_SIZE * 2);
    if (!received) { out->error = PROBE_WORKER_FAILED; return; }
    record(out, 4, payload.setup_result);
    record(out, 5, payload.setup_errno);
    if (payload.identity_observed) {
        record(out, 6, payload.effective_uid);
        record(out, 7, payload.lock_limit);
    }
    for (size_t i = 0; i < MLOCK_CHILD_SLOTS; i++)
        if (payload.observed & (1u << i)) record(out, 8 + i, payload.values[i]);
    if (payload.setup_result) out->error = PROBE_SETUP_FAILED;
}

static void copy_user_efault(struct memory_outcome *out) {
    int pipefd[2];
    if (pipe2(pipefd, O_NONBLOCK | O_CLOEXEC)) { out->error = PROBE_SETUP_FAILED; return; }
    unsigned char *inaccessible = mmap(NULL, PAGE_SIZE, PROT_NONE,
                                       MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (inaccessible == MAP_FAILED) { out->error = PROBE_SETUP_FAILED; close_resource(out, pipefd[0]); close_resource(out, pipefd[1]); return; }
    if (write(pipefd[1], "r", 1) != 1) { out->error = PROBE_SETUP_FAILED; goto cleanup; }
    errno = 0;
    ssize_t bad_read = read(pipefd[0], inaccessible, 1);
    int read_error = errno;
    record(out, 0, bad_read);
    record(out, 1, read_error);
    unsigned char byte = 0;
    ssize_t good_read = read(pipefd[0], &byte, 1);
    record(out, 2, good_read);
    record(out, 3, byte);

    errno = 0;
    ssize_t bad_write = write(pipefd[1], inaccessible, 1);
    int write_error = errno;
    record(out, 4, bad_write);
    record(out, 5, write_error);
    if (write(pipefd[1], "w", 1) == 1) {
        byte = 0;
        ssize_t recovered = read(pipefd[0], &byte, 1);
        record(out, 6, recovered);
        record(out, 7, byte);
    }
cleanup:
    release_map(out, inaccessible, PAGE_SIZE);
    close_resource(out, pipefd[0]);
    close_resource(out, pipefd[1]);
}

static void membarrier_private(struct memory_outcome *out) {
    errno = 0;
    long query = syscall(SYS_membarrier, MEMBARRIER_CMD_QUERY, 0, 0);
    int query_error = errno;
    long required = MEMBARRIER_CMD_PRIVATE_EXPEDITED | MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED;
    record(out, 0, query < 0 ? query : query & required);
    record(out, 1, query_error);
    bool supported = query >= 0 && (query & required) == required;
    record(out, 2, supported);
    if (!supported) { record(out, 5, 0); return; }

    errno = 0;
    long registered = syscall(SYS_membarrier, MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED, 0, 0);
    int register_error = errno;
    record(out, 3, registered);
    record(out, 4, register_error);
    if (registered) { record(out, 5, 0); return; }

    errno = 0;
    long barrier = syscall(SYS_membarrier, MEMBARRIER_CMD_PRIVATE_EXPEDITED, 0, 0);
    int barrier_error = errno;
    record(out, 5, 1);
    record(out, 6, barrier);
    record(out, 7, barrier_error);
}

static const struct memory_case cases[] = {
    {"memory.anonymous", {"map-result", "byte"}, {0, 90}, 2, anonymous_map},
    {"memory.file-cow", {"child-reaped", "child-exited", "child-exit-code", "child-signal", "private-before", "shared-byte", "private-after"}, {1, 1, 0, 0, 'p', 's', 'p'}, 7, file_cow},
    {"memory.mprotect", {"read-protect", "read-protect-errno", "read-byte", "child-reaped", "child-exited", "child-exit-code", "child-signal", "write-protect", "write-protect-errno", "write-byte"}, {0, 0, 49, 1, 0, -1, SIGSEGV, 0, 0, 66}, 10, protection_change},
    {"memory.fixed-noreplace", {"reserve-result", "free-unmap-result", "placement-result", "placement-errno", "duplicate-result", "duplicate-errno", "occupied-byte"}, {0, 0, 0, 0, -1, EEXIST, 102}, 7, fixed_noreplace},
    {"memory.eof-sigbus", {"child-reaped", "child-exited", "child-exit-code", "child-signal"}, {1, 0, -1, SIGBUS}, 4, eof_sigbus},
    {"memory.memfd-seals", {"add-seals", "write-result", "write-errno", "resize-result", "resize-errno", "seal-mask", "seal-seal", "after-seal-result", "after-seal-errno"}, {0, -1, EPERM, -1, EPERM, 14, 0, -1, EPERM}, 9, memfd_seals},
    {"memory.mincore", {"result", "errno", "resident-attempted", "resident"}, {0, 0, 1, 1}, 4, mincore_page},
    {"memory.mlock", {"child-reaped", "child-exited", "child-exit-code", "child-signal", "setup-result", "setup-errno", "effective-uid", "lock-limit", "first-lock-result", "first-lock-errno", "overlap-lock-result", "overlap-lock-errno", "second-lock-result", "second-lock-errno", "unlock-first-result", "unlock-first-errno", "relock-second-result", "relock-second-errno", "unlock-second-result", "unlock-second-errno"}, {1, 1, 0, 0, 0, 0, 1000, PAGE_SIZE, 0, 0, 0, 0, -1, EAGAIN, 0, 0, 0, 0, 0, 0}, 20, bounded_mlock},
    {"memory.membarrier", {"query-required-bits-present", "query-errno", "registration-attempted", "register-result", "register-errno", "barrier-attempted", "barrier-result", "barrier-errno"}, {MEMBARRIER_CMD_PRIVATE_EXPEDITED | MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED, 0, 1, 0, 0, 1, 0, 0}, 8, membarrier_private},
    {"memory.memfd-seal-write", {"add-result", "add-errno", "operation-result", "operation-errno", "file-size", "read-result", "read-byte"}, {0, 0, -1, EPERM, 1, 1, 'w'}, 7, independent_write_seal},
    {"memory.memfd-seal-grow", {"add-result", "add-errno", "operation-result", "operation-errno", "file-size", "read-result", "read-byte"}, {0, 0, -1, EPERM, 1, 1, 'g'}, 7, independent_grow_seal},
    {"memory.memfd-seal-shrink", {"add-result", "add-errno", "operation-result", "operation-errno", "file-size", "read-result", "read-byte"}, {0, 0, -1, EPERM, 1, 1, 's'}, 7, independent_shrink_seal},
    {"memory.copy-user-efault", {"read-result", "read-errno", "read-retry-result", "read-retry-byte", "write-result", "write-errno", "write-retry-result", "write-retry-byte"}, {-1, EFAULT, 1, 'r', -1, EFAULT, 1, 'w'}, 8, copy_user_efault},
};

static const struct memory_case *find_case(const char *id) {
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++)
        if (!strcmp(id, cases[i].id)) return &cases[i];
    return NULL;
}

bool memory_is_case(const char *case_id) { return find_case(case_id) != NULL; }

struct probe_result memory_run(const char *case_id, probe_emit_fn emit, void *context) {
    struct probe_result result = {0, PROBE_OK};
    const struct memory_case *test = find_case(case_id);
    if (!test) { result.error = PROBE_UNKNOWN_CASE; return result; }
    struct memory_outcome outcome = {0};
    test->run(&outcome);
    for (size_t i = 0; i < test->count; i++) {
        if (!(outcome.observed & (1u << i))) {
            if (result.error == PROBE_OK) result.error = PROBE_INCOMPLETE;
            continue;
        }
        struct probe_observation observation = {
            .name = test->names[i], .value = outcome.value[i], .passed = outcome.value[i] == test->expected[i],
        };
        emit(context, &observation);
        result.emitted++;
    }
    if (outcome.error != PROBE_OK) result.error = outcome.error;
    if (outcome.cleanup_failed) result.error = PROBE_WORKER_FAILED;
    return result;
}
