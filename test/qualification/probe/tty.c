// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include "tty.h"

#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

#define MOUNT_POINT "/mnt/qual-lc47-pts"

static void observe(struct probe_result *result, probe_emit_fn emit, void *context,
                    const char *name, bool passed) {
    struct probe_observation observation = {name, passed, passed};
    emit(context, &observation);
    result->emitted++;
}

static bool ready(int fd, short events) {
    struct pollfd pollfd = {.fd = fd, .events = events};
    return poll(&pollfd, 1, 1000) == 1 && (pollfd.revents & events) == events;
}

static bool output_is(int master, int slave, const char *expected, size_t length) {
    char buffer[8];
    return write(slave, "t\n", 2) == 2 && ready(master, POLLIN) &&
           read(master, buffer, sizeof(buffer)) == (ssize_t)length && !memcmp(buffer, expected, length);
}

bool tty_is_case(const char *case_id) {
    return strcmp(case_id, "tty.pty") == 0 || strcmp(case_id, "tty.job-control") == 0 ||
           strcmp(case_id, "tty.permissions") == 0;
}

struct job_report {
    int session;
    int controlling;
    int foreground;
    int signal_setup;
    int winch;
    int peer_winch;
    int background_quiet;
    int size;
    int duplicate_quiet;
    int workers_reaped;
    pid_t foreground_group;
};

static bool pipe_send(int fd, const void *data, size_t length) {
    ssize_t count;
    do { count = write(fd, data, length); } while (count < 0 && errno == EINTR);
    return count == (ssize_t)length;
}

static bool pipe_receive(int fd, void *data, size_t length) {
    size_t received = 0;
    struct timespec start;
    if (clock_gettime(CLOCK_MONOTONIC, &start)) return false;
    long long deadline = (long long)start.tv_sec * 1000 + start.tv_nsec / 1000000 + 6000;
    while (received < length) {
        struct timespec now;
        if (clock_gettime(CLOCK_MONOTONIC, &now)) return false;
        long long remaining = deadline - ((long long)now.tv_sec * 1000 + now.tv_nsec / 1000000);
        if (remaining <= 0) return false;
        struct pollfd input = {.fd = fd, .events = POLLIN};
        int count = poll(&input, 1, (int)remaining);
        if (count < 0 && errno == EINTR) continue;
        if (count <= 0 || !(input.revents & POLLIN)) return false;
        ssize_t amount = read(fd, (char *)data + received, length - received);
        if (amount < 0 && errno == EINTR) continue;
        if (amount <= 0) return false;
        received += amount;
    }
    return true;
}

static int wait_signal(const sigset_t *mask, long seconds, long nanoseconds) {
    struct timespec timeout = {.tv_sec = seconds, .tv_nsec = nanoseconds};
    return sigtimedwait(mask, NULL, &timeout);
}

static bool reap_child(pid_t child, bool terminate, int *status);

struct worker_report {
    pid_t pid;
    int stage;
    int passed;
};

static int job_worker(pid_t group, const sigset_t *mask, int report_fd, int control_fd) {
    struct worker_report report = {.pid = getpid(), .stage = 0};
    report.passed = setpgid(0, group) == 0;
    if (!pipe_send(report_fd, &report, sizeof(report))) return 1;
    report.stage = 1;
    report.passed = wait_signal(mask, 2, 0) == SIGWINCH;
    if (!pipe_send(report_fd, &report, sizeof(report))) return 1;
    char command;
    if (!pipe_receive(control_fd, &command, 1)) return 1;
    report.stage = 2;
    errno = 0;
    report.passed = wait_signal(mask, 0, 250000000) == -1 && errno == EAGAIN;
    return pipe_send(report_fd, &report, sizeof(report)) ? 0 : 1;
}

static int job_child(const char *path, int report_fd, int control_fd) {
    struct job_report report = {0};
    int slave = -1, workers[2] = {-1, -1}, controls[2][2] = {{-1, -1}, {-1, -1}};
    pid_t children[2] = {-1, -1};
    bool complete = false;
    pid_t self = getpid();
    report.session = setsid() == self && getsid(0) == self && getpgrp() == self;
    slave = open(path, O_RDWR | O_NOCTTY | O_CLOEXEC);
    if (slave < 0) goto finish;
    report.controlling = report.session && ioctl(slave, TIOCSCTTY, 0) == 0 && tcgetsid(slave) == self;
    sigset_t mask;
    sigemptyset(&mask);
    sigaddset(&mask, SIGWINCH);
    report.signal_setup = sigprocmask(SIG_BLOCK, &mask, NULL) == 0;
    if (!report.controlling || !report.signal_setup || pipe2(workers, O_CLOEXEC) ||
        pipe2(controls[0], O_CLOEXEC) || pipe2(controls[1], O_CLOEXEC)) goto finish;
    for (int i = 0; i < 2; i++) {
        children[i] = fork();
        if (children[i] == 0) {
            close(workers[0]); close(controls[0][1]); close(controls[1][1]);
            close(controls[1 - i][0]); close(report_fd); close(control_fd); close(slave);
            _exit(job_worker(i == 0 ? 0 : children[0], &mask, workers[1], controls[i][0]));
        }
        if (children[i] < 0 || setpgid(children[i], children[0])) goto finish;
    }
    close(workers[1]); workers[1] = -1;
    close(controls[0][0]); controls[0][0] = -1;
    close(controls[1][0]); controls[1][0] = -1;
    struct worker_report observed[2];
    for (int i = 0; i < 2; i++) {
        if (!pipe_receive(workers[0], &observed[i], sizeof(observed[i])) ||
            observed[i].stage != 0 || !observed[i].passed) goto finish;
    }
    report.foreground_group = children[0];
    report.foreground = tcsetpgrp(slave, children[0]) == 0 && tcgetpgrp(slave) == children[0] &&
                        getpgid(children[0]) == children[0] && getpgid(children[1]) == children[0] &&
                        getpgrp() != children[0];
    if (!pipe_send(report_fd, &report, sizeof(report))) goto finish;
    char command;
    if (!pipe_receive(control_fd, &command, 1)) goto finish;
    for (int i = 0; i < 2; i++) {
        if (!pipe_receive(workers[0], &observed[i], sizeof(observed[i])) || observed[i].stage != 1) goto finish;
    }
    report.winch = observed[0].passed && observed[1].passed && observed[0].pid != observed[1].pid;
    report.peer_winch = (observed[0].pid == children[0] || observed[1].pid == children[0]) &&
                        (observed[0].pid == children[1] || observed[1].pid == children[1]);
    errno = 0;
    report.background_quiet = wait_signal(&mask, 0, 0) == -1 && errno == EAGAIN;
    struct winsize size = {0};
    report.size = ioctl(slave, TIOCGWINSZ, &size) == 0 && size.ws_row == 37 &&
                  size.ws_col == 101 && size.ws_xpixel == 640 && size.ws_ypixel == 480;
    if (!pipe_send(report_fd, &report, sizeof(report))) goto finish;
    if (!pipe_receive(control_fd, &command, 1)) goto finish;
    if (!pipe_send(controls[0][1], "x", 1) || !pipe_send(controls[1][1], "x", 1)) goto finish;
    for (int i = 0; i < 2; i++) {
        if (!pipe_receive(workers[0], &observed[i], sizeof(observed[i])) || observed[i].stage != 2) goto finish;
    }
    report.duplicate_quiet = observed[0].passed && observed[1].passed && observed[0].pid != observed[1].pid;
    complete = true;
finish:
    if (workers[0] >= 0) close(workers[0]);
    if (workers[1] >= 0) close(workers[1]);
    for (int i = 0; i < 2; i++) {
        if (controls[i][0] >= 0) close(controls[i][0]);
        if (controls[i][1] >= 0) close(controls[i][1]);
    }
    bool workers_reaped = true;
    for (int i = 0; i < 2; i++) {
        if (children[i] > 0) {
            int status = 0;
            bool reaped = reap_child(children[i], !complete, &status);
            workers_reaped = workers_reaped && reaped && WIFEXITED(status) && WEXITSTATUS(status) == 0;
        } else {
            workers_reaped = false;
        }
    }
    report.workers_reaped = workers_reaped;
    if (slave >= 0 && close(slave)) return 1;
    if (complete && !pipe_send(report_fd, &report, sizeof(report))) return 1;
    return complete && workers_reaped ? 0 : 1;
}

enum child_wait { CHILD_REAPED, CHILD_ABSENT, CHILD_TIMEOUT, CHILD_WAIT_ERROR };

static enum child_wait final_child_status(pid_t child, int *status) {
    pid_t waited = waitpid(child, status, WNOHANG);
    if (waited == child) return CHILD_REAPED;
    if (waited == 0) return CHILD_TIMEOUT;
    if (errno == ECHILD) return CHILD_ABSENT;
    return CHILD_WAIT_ERROR;
}

static enum child_wait wait_for_child(pid_t child, int *status, long seconds) {
    struct timespec start;
    if (clock_gettime(CLOCK_MONOTONIC, &start)) return CHILD_WAIT_ERROR;
    long long deadline = (long long)start.tv_sec * 1000000000 + start.tv_nsec + seconds * 1000000000LL;
    sigset_t mask;
    sigemptyset(&mask);
    sigaddset(&mask, SIGCHLD);
    for (;;) {
        pid_t waited = waitpid(child, status, WNOHANG);
        if (waited == child) return CHILD_REAPED;
        if (waited < 0 && errno == ECHILD) return CHILD_ABSENT;
        if (waited < 0 && errno != EINTR) return CHILD_WAIT_ERROR;
        struct timespec now;
        if (clock_gettime(CLOCK_MONOTONIC, &now)) return CHILD_WAIT_ERROR;
        long long remaining = deadline - ((long long)now.tv_sec * 1000000000 + now.tv_nsec);
        if (remaining <= 0) return final_child_status(child, status);
        struct timespec timeout = {.tv_sec = remaining / 1000000000, .tv_nsec = remaining % 1000000000};
        int signal_number = sigtimedwait(&mask, NULL, &timeout);
        if (signal_number < 0 && errno == EAGAIN) return final_child_status(child, status);
        if (signal_number < 0 && errno != EINTR) return CHILD_WAIT_ERROR;
    }
}

static bool reap_child(pid_t child, bool terminate, int *status) {
    if (!terminate) {
        enum child_wait waited = wait_for_child(child, status, 3);
        if (waited == CHILD_REAPED) return true;
        if (waited == CHILD_ABSENT) return false;
    }
    int sent;
    do { sent = kill(child, SIGKILL); } while (sent < 0 && errno == EINTR);
    if (sent < 0 && errno != ESRCH) {
        fprintf(stderr, "tty: could not terminate child %ld: %s\n", (long)child, strerror(errno));
        return false;
    }
    enum child_wait waited = wait_for_child(child, status, 1);
    if (waited == CHILD_REAPED) return true;
    if (waited != CHILD_WAIT_ERROR) return false;
    sigset_t mask;
    sigemptyset(&mask);
    sigaddset(&mask, SIGCHLD);
    for (int attempt = 0; attempt < 2; attempt++) {
        pid_t found = waitpid(child, status, WNOHANG);
        if (found == child) return true;
        if (found < 0 && errno != EINTR) return false;
        struct timespec timeout = {.tv_sec = 1};
        int signal_number = sigtimedwait(&mask, NULL, &timeout);
        if (signal_number < 0 && errno != EINTR && errno != EAGAIN) return false;
    }
    return final_child_status(child, status) == CHILD_REAPED;
}

static struct probe_result tty_job_run(probe_emit_fn emit, void *context) {
    struct probe_result result = {0, PROBE_OK};
    const char *names[] = {"mount", "open-master", "session-leader", "controlling-terminal", "foreground-group",
                           "signal-setup", "set-window", "sigwinch", "both-foreground-members", "background-quiet", "window-readback",
                           "same-size-set", "same-size-quiet", "workers-reaped", "child-reaped"};
    bool checks[15] = {false};
    int master = -1, reports[2] = {-1, -1}, control[2] = {-1, -1};
    bool directory = false, mounted = false, complete = false, sigpipe_changed = false, sigchld_blocked = false;
    pid_t foreground_group = -1;
    sigset_t sigchld, old_mask;
    sigemptyset(&sigchld);
    sigaddset(&sigchld, SIGCHLD);
    struct sigaction old_sigpipe, ignore_sigpipe = {.sa_handler = SIG_IGN};
    sigemptyset(&ignore_sigpipe.sa_mask);
    pid_t child = -1;
    if (sigaction(SIGPIPE, &ignore_sigpipe, &old_sigpipe)) goto finish;
    sigpipe_changed = true;
    if (sigprocmask(SIG_BLOCK, &sigchld, &old_mask)) goto finish;
    sigchld_blocked = true;
    if (mkdir("/mnt", 0755) && errno != EEXIST) goto finish;
    if (mkdir(MOUNT_POINT, 0755)) goto finish;
    directory = true;
    if (mount("devpts", MOUNT_POINT, "devpts", 0, NULL)) goto finish;
    mounted = checks[0] = true;
    master = open(MOUNT_POINT "/ptmx", O_RDWR | O_NOCTTY | O_CLOEXEC);
    if (master < 0) goto finish;
    checks[1] = true;
    int index = -1, unlock = 0;
    if (ioctl(master, TIOCGPTN, &index) || ioctl(master, TIOCSPTLCK, &unlock)) goto finish;
    char path[80];
    int length = snprintf(path, sizeof(path), MOUNT_POINT "/%d", index);
    if (length < 0 || (size_t)length >= sizeof(path)) goto finish;
    if (pipe2(reports, O_CLOEXEC) || pipe2(control, O_CLOEXEC)) goto finish;
    child = fork();
    if (child == 0) {
        close(reports[0]); close(control[1]); close(master);
        _exit(job_child(path, reports[1], control[0]));
    }
    if (child < 0) goto finish;
    close(reports[1]); reports[1] = -1;
    close(control[0]); control[0] = -1;
    struct job_report report = {0};
    if (!pipe_receive(reports[0], &report, sizeof(report))) goto finish;
    foreground_group = report.foreground_group;
    checks[2] = report.session; checks[3] = report.controlling;
    checks[4] = report.foreground; checks[5] = report.signal_setup;
    struct winsize size = {.ws_row = 37, .ws_col = 101, .ws_xpixel = 640, .ws_ypixel = 480};
    checks[6] = ioctl(master, TIOCSWINSZ, &size) == 0;
    if (!pipe_send(control[1], "x", 1) || !pipe_receive(reports[0], &report, sizeof(report))) goto finish;
    checks[7] = report.winch; checks[8] = report.peer_winch; checks[9] = report.background_quiet;
    checks[10] = report.size;
    checks[11] = ioctl(master, TIOCSWINSZ, &size) == 0;
    if (!pipe_send(control[1], "x", 1) || !pipe_receive(reports[0], &report, sizeof(report))) goto finish;
    checks[12] = report.duplicate_quiet; checks[13] = report.workers_reaped;
    complete = true;
finish:
    if (control[1] >= 0 && close(control[1])) result.error = PROBE_WORKER_FAILED;
    if (control[0] >= 0 && close(control[0])) result.error = PROBE_WORKER_FAILED;
    if (reports[0] >= 0 && close(reports[0])) result.error = PROBE_WORKER_FAILED;
    if (reports[1] >= 0 && close(reports[1])) result.error = PROBE_WORKER_FAILED;
    if (child > 0) {
        if (!complete && foreground_group > 0 && kill(-foreground_group, SIGKILL) && errno != ESRCH)
            result.error = PROBE_WORKER_FAILED;
        int status = 0;
        bool reaped = reap_child(child, false, &status);
        checks[14] = complete && reaped && WIFEXITED(status) && WEXITSTATUS(status) == 0;
        if (!reaped) result.error = PROBE_WORKER_FAILED;
    }
    if (master >= 0 && close(master)) result.error = PROBE_WORKER_FAILED;
    if (mounted && umount(MOUNT_POINT)) result.error = PROBE_WORKER_FAILED;
    if (directory && rmdir(MOUNT_POINT)) result.error = PROBE_WORKER_FAILED;
    if (sigchld_blocked && sigprocmask(SIG_SETMASK, &old_mask, NULL)) result.error = PROBE_WORKER_FAILED;
    if (sigpipe_changed && sigaction(SIGPIPE, &old_sigpipe, NULL)) result.error = PROBE_WORKER_FAILED;
    for (size_t i = 0; i < sizeof(checks) / sizeof(checks[0]); i++)
        observe(&result, emit, context, names[i], checks[i]);
    return result;
}

struct permission_report {
    int ids;
    int index;
    int metadata;
    int locked;
    int locked_path;
    int locked_peer;
    int unlocked;
    int owner_open;
    int peer_open;
};

static int permission_owner(const char *options, int report_fd, int control_fd) {
    struct permission_report report = {.index = -1};
    if (setgroups(0, NULL) || setresgid(2102, 2102, 2102) || setresuid(2101, 2101, 2101)) return 1;
    report.ids = getuid() == 2101 && geteuid() == 2101 && getgid() == 2102 && getegid() == 2102;
    int master = open(MOUNT_POINT "/ptmx", O_RDWR | O_NOCTTY | O_CLOEXEC);
    if (master < 0) return 1;
    int index = -1;
    if (ioctl(master, TIOCGPTN, &index)) { close(master); return 1; }
    report.index = index;
    char path[80];
    int length = snprintf(path, sizeof(path), MOUNT_POINT "/%d", index);
    if (length < 0 || (size_t)length >= sizeof(path)) { close(master); return 1; }
    struct stat metadata = {0};
    gid_t expected_gid = options ? 2202 : 2102;
    mode_t expected_mode = options ? 0620 : 0600;
    report.metadata = stat(path, &metadata) == 0 && S_ISCHR(metadata.st_mode) &&
                      metadata.st_uid == 2101 && metadata.st_gid == expected_gid &&
                      (metadata.st_mode & 07777) == expected_mode;
    int locked = 0;
    report.locked = ioctl(master, TIOCGPTLCK, &locked) == 0 && locked == 1;
    errno = 0;
    int slave = open(path, O_RDWR | O_NOCTTY | O_CLOEXEC);
    report.locked_path = slave == -1 && errno == EIO;
    if (slave >= 0) close(slave);
    errno = 0;
    int peer = ioctl(master, TIOCGPTPEER, O_RDWR | O_NOCTTY | O_CLOEXEC);
    report.locked_peer = peer == -1 && errno == EIO;
    if (peer >= 0) close(peer);
    int unlock = 0;
    report.unlocked = ioctl(master, TIOCSPTLCK, &unlock) == 0 &&
                      ioctl(master, TIOCGPTLCK, &locked) == 0 && locked == 0;
    slave = open(path, O_RDWR | O_NOCTTY | O_CLOEXEC);
    report.owner_open = slave >= 0;
    if (slave >= 0 && close(slave)) { close(master); return 1; }
    peer = ioctl(master, TIOCGPTPEER, O_RDWR | O_NOCTTY | O_CLOEXEC);
    report.peer_open = peer >= 0;
    if (peer >= 0 && close(peer)) { close(master); return 1; }
    bool sent = pipe_send(report_fd, &report, sizeof(report));
    char command;
    bool acknowledged = sent && pipe_receive(control_fd, &command, 1);
    return close(master) == 0 && acknowledged ? 0 : 1;
}

static bool permission_open(const char *path, uid_t uid, gid_t gid, int flags, int expected_errno,
                            struct probe_result *result) {
    pid_t child = fork();
    if (child == 0) {
        if (setgroups(0, NULL) || setresgid(gid, gid, gid) || setresuid(uid, uid, uid)) _exit(2);
        errno = 0;
        int fd = open(path, flags | O_NOCTTY | O_CLOEXEC);
        int error = errno;
        bool passed = expected_errno == 0 ? fd >= 0 : fd < 0 && error == expected_errno;
        if (fd >= 0 && close(fd)) passed = false;
        _exit(passed ? 0 : 1);
    }
    if (child < 0) return false;
    int status = 0;
    bool reaped = reap_child(child, false, &status);
    if (!reaped) result->error = PROBE_WORKER_FAILED;
    return reaped && WIFEXITED(status) && WEXITSTATUS(status) == 0;
}

static void permission_instance(bool configured, bool *checks, struct probe_result *result) {
    const char *options = configured ? "newinstance,mode=0620,gid=2202,ptmxmode=0666" : "ptmxmode=0666";
    int reports[2] = {-1, -1}, control[2] = {-1, -1};
    pid_t owner = -1;
    bool mounted = false, owner_complete = false;
    if (mount("devpts", MOUNT_POINT, "devpts", 0, options)) goto finish;
    mounted = checks[0] = true;
    struct stat ptmx = {0};
    checks[1] = stat(MOUNT_POINT "/ptmx", &ptmx) == 0 && S_ISCHR(ptmx.st_mode) && (ptmx.st_mode & 07777) == 0666;
    if (pipe2(reports, O_CLOEXEC) || pipe2(control, O_CLOEXEC)) goto finish;
    owner = fork();
    if (owner == 0) {
        close(reports[0]); close(control[1]);
        _exit(permission_owner(configured ? options : NULL, reports[1], control[0]));
    }
    if (owner < 0) goto finish;
    close(reports[1]); reports[1] = -1;
    close(control[0]); control[0] = -1;
    struct permission_report report = {.index = -1};
    if (!pipe_receive(reports[0], &report, sizeof(report))) goto finish;
    checks[2] = report.ids; checks[3] = report.metadata;
    checks[4] = report.locked; checks[5] = report.locked_path; checks[6] = report.locked_peer;
    checks[7] = report.unlocked; checks[8] = report.owner_open; checks[9] = report.peer_open;
    char path[80];
    int length = snprintf(path, sizeof(path), MOUNT_POINT "/%d", report.index);
    if (length < 0 || (size_t)length >= sizeof(path)) goto finish;
    if (configured) {
        checks[10] = permission_open(path, 2103, 2202, O_WRONLY, 0, result);
        checks[11] = permission_open(path, 2103, 2202, O_RDONLY, EACCES, result);
        checks[12] = permission_open(path, 2104, 2104, O_WRONLY, EACCES, result);
    }
    owner_complete = pipe_send(control[1], "x", 1);
finish:
    if (control[1] >= 0 && close(control[1])) result->error = PROBE_WORKER_FAILED;
    if (control[0] >= 0 && close(control[0])) result->error = PROBE_WORKER_FAILED;
    if (reports[0] >= 0 && close(reports[0])) result->error = PROBE_WORKER_FAILED;
    if (reports[1] >= 0 && close(reports[1])) result->error = PROBE_WORKER_FAILED;
    if (owner > 0) {
        int status = 0;
        bool reaped = reap_child(owner, !owner_complete, &status);
        checks[13] = owner_complete && reaped && WIFEXITED(status) && WEXITSTATUS(status) == 0;
        if (!reaped) result->error = PROBE_WORKER_FAILED;
    }
    if (mounted) {
        checks[14] = umount(MOUNT_POINT) == 0;
        if (!checks[14]) result->error = PROBE_WORKER_FAILED;
    }
}

static struct probe_result tty_permissions_run(probe_emit_fn emit, void *context) {
    struct probe_result result = {0, PROBE_OK};
    const char *names[] = {"configured-mount", "configured-ptmx-mode", "configured-opener-ids", "configured-slave-metadata",
                           "initially-locked", "locked-path", "locked-peer", "unlock", "owner-open", "peer-open",
                           "group-write", "group-read-denied", "other-write-denied", "configured-owner-reaped", "configured-unmount",
                           "default-mount", "default-ptmx-mode", "default-opener-ids", "default-slave-metadata",
                           "default-locked", "default-locked-path", "default-locked-peer", "default-unlock",
                           "default-owner-open", "default-peer-open", "default-owner-reaped", "default-unmount"};
    bool configured[15] = {false}, defaults[15] = {false};
    bool directory = false, sigpipe_changed = false, sigchld_blocked = false;
    sigset_t sigchld, old_mask;
    sigemptyset(&sigchld); sigaddset(&sigchld, SIGCHLD);
    struct sigaction old_sigpipe, ignore_sigpipe = {.sa_handler = SIG_IGN};
    sigemptyset(&ignore_sigpipe.sa_mask);
    if (sigaction(SIGPIPE, &ignore_sigpipe, &old_sigpipe)) goto finish;
    sigpipe_changed = true;
    if (sigprocmask(SIG_BLOCK, &sigchld, &old_mask)) goto finish;
    sigchld_blocked = true;
    if (mkdir("/mnt", 0755) && errno != EEXIST) goto finish;
    if (mkdir(MOUNT_POINT, 0755)) goto finish;
    directory = true;
    permission_instance(true, configured, &result);
    if (result.error == PROBE_OK) permission_instance(false, defaults, &result);
finish:
    if (directory && rmdir(MOUNT_POINT)) result.error = PROBE_WORKER_FAILED;
    if (sigchld_blocked && sigprocmask(SIG_SETMASK, &old_mask, NULL)) result.error = PROBE_WORKER_FAILED;
    if (sigpipe_changed && sigaction(SIGPIPE, &old_sigpipe, NULL)) result.error = PROBE_WORKER_FAILED;
    for (size_t i = 0; i < 15; i++) observe(&result, emit, context, names[i], configured[i]);
    for (size_t i = 0; i < 10; i++) observe(&result, emit, context, names[i + 15], defaults[i]);
    observe(&result, emit, context, names[25], defaults[13]);
    observe(&result, emit, context, names[26], defaults[14]);
    return result;
}

struct probe_result tty_run(const char *case_id, probe_emit_fn emit, void *context) {
    struct probe_result result = {0, PROBE_OK};
    if (!tty_is_case(case_id)) return (struct probe_result){0, PROBE_UNKNOWN_CASE};
    if (!strcmp(case_id, "tty.job-control")) return tty_job_run(emit, context);
    if (!strcmp(case_id, "tty.permissions")) return tty_permissions_run(emit, context);
    bool checks[14] = {false};
    const char *names[] = {"mount", "open-master", "open-slave", "canonical-config", "canonical-buffered",
                           "canonical-line", "output-onlcr", "output-no-onlcr", "output-no-opost", "raw-config", "raw-input",
                           "raw-output", "hangup-poll", "hangup-read"};
    int master = -1, slave = -1;
    bool mounted = false, directory = false;
    if (mkdir("/mnt", 0755) && errno != EEXIST) goto finish;
    if (mkdir(MOUNT_POINT, 0755)) goto finish;
    directory = true;
    if (mount("devpts", MOUNT_POINT, "devpts", 0, NULL)) goto finish;
    mounted = checks[0] = true;
    master = open(MOUNT_POINT "/ptmx", O_RDWR | O_NOCTTY | O_NONBLOCK | O_CLOEXEC);
    if (master < 0) goto finish;
    checks[1] = true;
    int index = -1, unlock = 0;
    if (ioctl(master, TIOCGPTN, &index) || ioctl(master, TIOCSPTLCK, &unlock)) goto finish;
    char path[80];
    int n = snprintf(path, sizeof(path), MOUNT_POINT "/%d", index);
    if (n < 0 || (size_t)n >= sizeof(path)) goto finish;
    slave = open(path, O_RDWR | O_NOCTTY | O_NONBLOCK | O_CLOEXEC);
    if (slave < 0) goto finish;
    checks[2] = true;
    struct termios options;
    if (tcgetattr(slave, &options)) goto finish;
    options.c_lflag |= ICANON;
    options.c_lflag &= ~(ECHO | ECHONL);
    options.c_iflag &= ~(ICRNL | INLCR | IGNCR);
    if (tcsetattr(slave, TCSANOW, &options)) goto finish;
    checks[3] = true;
    char buffer[8] = {0};
    if (write(master, "abc", 3) == 3) {
        errno = 0;
        checks[4] = read(slave, buffer, sizeof(buffer)) == -1 && errno == EAGAIN;
        if (write(master, "\n", 1) == 1 && ready(slave, POLLIN))
            checks[5] = read(slave, buffer, sizeof(buffer)) == 4 && !memcmp(buffer, "abc\n", 4);
    }
    options.c_oflag |= OPOST | ONLCR;
    if (tcsetattr(slave, TCSANOW, &options)) goto finish;
    checks[6] = output_is(master, slave, "t\r\n", 3);
    options.c_oflag &= ~ONLCR;
    if (tcsetattr(slave, TCSANOW, &options)) goto finish;
    checks[7] = output_is(master, slave, "t\n", 2);
    options.c_oflag = (options.c_oflag | ONLCR) & ~OPOST;
    if (tcsetattr(slave, TCSANOW, &options)) goto finish;
    checks[8] = output_is(master, slave, "t\n", 2);
    if (tcgetattr(slave, &options)) goto finish;
    cfmakeraw(&options);
    if (tcsetattr(slave, TCSANOW, &options)) goto finish;
    checks[9] = true;
    const char input[] = {'a', '\0', '\n', 'z'};
    if (write(master, input, sizeof(input)) == sizeof(input) && ready(slave, POLLIN))
        checks[10] = read(slave, buffer, sizeof(buffer)) == sizeof(input) && !memcmp(buffer, input, sizeof(input));
    const char output[] = {'q', '\0', '\n', 'x'};
    if (write(slave, output, sizeof(output)) == sizeof(output) && ready(master, POLLIN))
        checks[11] = read(master, buffer, sizeof(buffer)) == sizeof(output) && !memcmp(buffer, output, sizeof(output));
    if (close(master)) { master = -1; result.error = PROBE_WORKER_FAILED; goto finish; }
    master = -1;
    checks[12] = ready(slave, POLLHUP);
    checks[13] = read(slave, buffer, sizeof(buffer)) == 0;
finish:
    if (slave >= 0 && close(slave)) result.error = PROBE_WORKER_FAILED;
    if (master >= 0 && close(master)) result.error = PROBE_WORKER_FAILED;
    if (mounted && umount(MOUNT_POINT)) result.error = PROBE_WORKER_FAILED;
    if (directory && rmdir(MOUNT_POINT)) result.error = PROBE_WORKER_FAILED;
    for (size_t i = 0; i < sizeof(checks) / sizeof(checks[0]); i++)
        observe(&result, emit, context, names[i], checks[i]);
    return result;
}
