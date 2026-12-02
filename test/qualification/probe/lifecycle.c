// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include "lifecycle.h"

#include <errno.h>
#include <fcntl.h>
#include <linux/sched.h>
#include <poll.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define OBSERVATIONS 8
#define DEADLINE_MS 8000

struct outcome {
    long value[OBSERVATIONS];
    unsigned int observed;
    pid_t adopted;
};

static void observe(struct outcome *out, size_t index, long value) {
    if (value < 0) return;
    out->value[index] = value;
    out->observed |= 1u << index;
}

struct orphan_result {
    pid_t pid;
    int adopted;
};

static int tracked_fd = -1;

static void track_child(pid_t pid) {
    if (tracked_fd >= 0 && (pid > 1 || pid < -1)) {
        ssize_t written = write(tracked_fd, &pid, sizeof(pid));
        (void)written;
    }
}

static void untrack_reaped(pid_t pid) {
    if (pid <= 1) return;
    int status;
    pid_t result = waitpid(pid, &status, WNOHANG);
    if (result == pid || (result == -1 && errno == ECHILD)) track_child(-pid);
}

struct definition {
    const char *id;
    const char *names[OBSERVATIONS];
    size_t count;
    void (*run)(struct outcome *, const char *);
};

static int wait_bounded(pid_t pid, int *status) {
    struct timespec pause = {.tv_nsec = 10000000};
    for (int i = 0; i < DEADLINE_MS / 10; i++) {
        pid_t result = waitpid(pid, status, WNOHANG);
        if (result == pid) return 1;
        if (result < 0 && errno != EINTR) return 0;
        nanosleep(&pause, NULL);
    }
    return 0;
}

static int read_bounded(int fd, void *buffer, size_t size) {
    size_t offset = 0;
    while (offset < size) {
        struct pollfd pollfd = {.fd = fd, .events = POLLIN};
        int ready = poll(&pollfd, 1, DEADLINE_MS);
        if (ready < 0 && errno == EINTR) continue;
        if (ready <= 0) return 0;
        ssize_t got = read(fd, (char *)buffer + offset, size - offset);
        if (got < 0 && errno == EINTR) continue;
        if (got <= 0) return 0;
        offset += (size_t)got;
    }
    return 1;
}

static int child_exit_code(pid_t child, int code) {
    int status = 0;
    if (!wait_bounded(child, &status)) {
        kill(child, SIGKILL);
        wait_bounded(child, &status);
        return -1;
    }
    if (WIFEXITED(status) && WEXITSTATUS(status) == 100) return -1;
    return WIFEXITED(status) && WEXITSTATUS(status) == code;
}

static void fork_wait(struct outcome *out, const char *self_path) {
    (void)self_path;
    int release[2];
    if (pipe(release)) return;
    pid_t child = fork();
    if (child == 0) {
        close(release[1]);
        char byte;
        if (read(release[0], &byte, 1) != 1) _exit(90);
        _exit(37);
    }
    close(release[0]);
    if (child > 0) {
        int status = 0;
        observe(out, 0, waitpid(child, &status, WNOHANG) == 0);
        observe(out, 1, write(release[1], "x", 1) == 1);
        close(release[1]);
        int reaped = child_exit_code(child, 37);
        observe(out, 2, reaped);
        if (reaped >= 0) {
            errno = 0;
            observe(out, 3, waitpid(child, &status, WNOHANG) == -1 && errno == ECHILD);
        }
    } else close(release[1]);
}

static int clone_child(void *unused) {
    (void)unused;
    _exit(41);
}

static void clone_cases(struct outcome *out, const char *self_path) {
    (void)self_path;
    char *stack = malloc(65536);
    if (!stack) return;
    pid_t child = clone(clone_child, stack + 65536, SIGCHLD, NULL);
    observe(out, 0, child > 0 ? child_exit_code(child, 41) : 0);
    free(stack);
    struct clone_args args = {0};
    args.exit_signal = SIGCHLD;
    child = (pid_t)syscall(SYS_clone3, &args, sizeof(args));
    if (child == 0) _exit(42);
    observe(out, 1, child > 0 ? child_exit_code(child, 42) : 0);
    child = (pid_t)syscall(SYS_clone3, &args, 64);
    if (child == 0) _exit(47);
    observe(out, 6, child > 0 ? child_exit_code(child, 47) : 0);
    child = (pid_t)syscall(SYS_clone3, &args, 80);
    if (child == 0) _exit(48);
    observe(out, 7, child > 0 ? child_exit_code(child, 48) : 0);
    errno = 0;
    long result = syscall(SYS_clone3, &args, 8);
    if (result == 0) _exit(91);
    if (result > 0) child_exit_code((pid_t)result, 91);
    observe(out, 2, result == -1 && errno == EINVAL);
    struct { struct clone_args args; uint64_t extra; } extended = {0};
    extended.args.exit_signal = SIGCHLD;
    child = (pid_t)syscall(SYS_clone3, &extended, sizeof(extended));
    if (child == 0) _exit(46);
    observe(out, 5, child > 0 ? child_exit_code(child, 46) : 0);
    extended.extra = 1;
    errno = 0;
    result = syscall(SYS_clone3, &extended, sizeof(extended));
    if (result == 0) _exit(92);
    if (result > 0) child_exit_code((pid_t)result, 92);
    observe(out, 3, result == -1 && errno == E2BIG);
    args.flags = CLONE_THREAD;
    errno = 0;
    result = syscall(SYS_clone3, &args, sizeof(args));
    if (result == 0) _exit(93);
    if (result > 0) child_exit_code((pid_t)result, 93);
    observe(out, 4, result == -1 && errno == EINVAL);
}

int lifecycle_exec_helper(int argc, char **argv) {
    if (argc != 4 || strcmp(argv[1], "--lc26-exec-helper") != 0) return -1;
    int keep = atoi(argv[2]);
    int closed = atoi(argv[3]);
    errno = 0;
    int result = fcntl(closed, F_GETFD);
    if (result != -1 || errno != EBADF) return 10;
    if (fcntl(keep, F_GETFD) < 0 || write(keep, "e", 1) != 1) return 11;
    return 0;
}

static void exec_cases(struct outcome *out, const char *self_path) {
    int keep[2], closed[2];
    if (pipe(keep)) return;
    if (pipe2(closed, O_CLOEXEC)) { close(keep[0]); close(keep[1]); return; }
    char keep_arg[32], closed_arg[32];
    int keep_fd = keep[1], closed_fd = closed[1];
    snprintf(keep_arg, sizeof(keep_arg), "%d", keep_fd);
    snprintf(closed_arg, sizeof(closed_arg), "%d", closed_fd);
    char *const argv[] = {(char *)self_path, "--lc26-exec-helper", keep_arg, closed_arg, NULL};
    char *const env[] = {NULL};
    pid_t child = fork();
    if (child == 0) {
        execve(self_path, argv, env);
        _exit(99);
    }
    close(keep[1]);
    if (child > 0) {
        char byte = 0;
        if (read_bounded(keep[0], &byte, 1)) observe(out, 0, byte == 'e');
        observe(out, 1, child_exit_code(child, 0));
    }
    close(keep[0]); close(closed[0]); close(closed[1]);
    child = vfork();
    if (child == 0) _exit(43);
    if (child > 0) observe(out, 2, child_exit_code(child, 43));
}

static void session_cases(struct outcome *out, const char *self_path) {
    (void)self_path;
    pid_t child = fork();
    if (child == 0) {
        pid_t pid = getpid();
        track_child(pid);
        if (setsid() != pid || getsid(0) != pid || getpgrp() != pid) _exit(1);
        errno = 0;
        if (setsid() != -1 || errno != EPERM) _exit(2);
        pid_t grandchild = fork();
        if (grandchild == 0) {
            track_child(getpid());
            if (getpgrp() != pid || getsid(0) != pid) _exit(3);
            if (setpgid(0, 0) != 0 || getpgrp() != getpid() || getsid(0) != pid) _exit(4);
            _exit(0);
        }
        track_child(grandchild);
        int ok = grandchild > 0 ? child_exit_code(grandchild, 0) : -1;
        untrack_reaped(grandchild);
        _exit(ok < 0 ? 100 : ok ? 0 : 5);
    }
    track_child(child);
    if (child > 0) observe(out, 0, child_exit_code(child, 0));
    untrack_reaped(child);
}

static void *group_exit_child(void *unused) {
    (void)unused;
    syscall(SYS_exit_group, 44);
    _exit(99);
}

static void group_exit(struct outcome *out, const char *self_path) {
    (void)self_path;
    pid_t child = fork();
    if (child == 0) {
        pthread_t thread;
        if (pthread_create(&thread, NULL, group_exit_child, NULL) != 0) _exit(100);
        for (;;) pause();
    }
    if (child > 0) observe(out, 0, child_exit_code(child, 44));
}

static void reparent(struct outcome *out, const char *self_path) {
    (void)self_path;
    int result[2];
    if (pipe(result)) return;
    pid_t adopter = getppid();
    pid_t middle = fork();
    if (middle == 0) {
        pid_t orphan = fork();
        if (orphan == 0) {
            struct timespec pause = {.tv_nsec = 10000000};
            for (int i = 0; i < DEADLINE_MS / 10 && getppid() != adopter; i++) nanosleep(&pause, NULL);
            struct orphan_result observed = {getpid(), getppid() == adopter && adopter == 1};
            ssize_t written = write(result[1], &observed, sizeof(observed));
            _exit(written == sizeof(observed) ? 0 : 99);
        }
        _exit(orphan > 0 ? 0 : 97);
    }
    close(result[1]);
    if (middle > 0) {
        observe(out, 0, child_exit_code(middle, 0));
        struct orphan_result observed = {0};
        if (read_bounded(result[0], &observed, sizeof(observed))) {
            observe(out, 1, observed.adopted);
            out->adopted = observed.pid;
        }
    }
    close(result[0]);
}

static void pidfd_cases(struct outcome *out, const char *self_path) {
    (void)self_path;
    int release[2];
    if (pipe(release)) return;
    pid_t child = fork();
    if (child == 0) {
        close(release[1]);
        char byte;
        if (read(release[0], &byte, 1) != 1) _exit(98);
        _exit(45);
    }
    close(release[0]);
    if (child < 0) { close(release[1]); return; }
    int fd = (int)syscall(SYS_pidfd_open, child, 0);
    if (fd >= 0) {
        int flags = fcntl(fd, F_GETFD);
        observe(out, 0, flags >= 0 && (flags & FD_CLOEXEC) != 0);
        struct pollfd pfd = {.fd = fd, .events = POLLIN};
        observe(out, 1, poll(&pfd, 1, 0) == 0);
        observe(out, 2, syscall(SYS_pidfd_send_signal, fd, 0, NULL, 0) == 0);
        ssize_t released = write(release[1], "x", 1);
        close(release[1]);
        if (released != 1) kill(child, SIGKILL);
        pfd.revents = 0;
        bool ready = poll(&pfd, 1, DEADLINE_MS) == 1 && (pfd.revents & POLLIN);
        observe(out, 3, ready);
        if (ready) {
            siginfo_t info = {0};
            observe(out, 4, waitid(P_PIDFD, (id_t)fd, &info, WEXITED | WNOWAIT | WNOHANG) == 0 &&
                            info.si_pid == child && info.si_code == CLD_EXITED && info.si_status == 45);
        }
        int reaped = child_exit_code(child, 45);
        observe(out, 5, reaped);
        if (reaped >= 0) {
            errno = 0;
            observe(out, 6, syscall(SYS_pidfd_send_signal, fd, 0, NULL, 0) == -1 && errno == ESRCH);
        }
        close(fd);
    } else {
        close(release[1]);
        child_exit_code(child, 98);
    }
}

static void clone_pidfd(struct outcome *out, const char *self_path) {
    (void)self_path;
    int fd = -1;
    struct clone_args args = {0};
    args.flags = CLONE_PIDFD;
    args.pidfd = (uintptr_t)&fd;
    args.exit_signal = SIGCHLD;
    pid_t child = (pid_t)syscall(SYS_clone3, &args, sizeof(args));
    if (child == 0) _exit(49);
    if (child < 0) return;
    observe(out, 0, fd >= 0);
    if (fd >= 0) {
        int flags = fcntl(fd, F_GETFD);
        observe(out, 1, flags >= 0 && (flags & FD_CLOEXEC) != 0);
        struct pollfd pfd = {.fd = fd, .events = POLLIN};
        bool ready = poll(&pfd, 1, DEADLINE_MS) == 1 && (pfd.revents & POLLIN);
        observe(out, 2, ready);
        if (ready) {
            siginfo_t info = {0};
            observe(out, 3, waitid(P_PIDFD, (id_t)fd, &info, WEXITED | WNOWAIT | WNOHANG) == 0 &&
                            info.si_pid == child && info.si_status == 49 && info.si_code == CLD_EXITED);
        }
        close(fd);
    }
    observe(out, 4, child_exit_code(child, 49));
}

static const struct definition cases[] = {
    {"lifecycle.fork-wait", {"wait-nohang", "release", "exit-status", "already-reaped"}, 4, fork_wait},
    {"lifecycle.clone", {"clone-exit", "clone3-exit", "short-struct", "nonzero-extension", "invalid-thread-flags", "zero-extension", "version-zero", "version-one"}, 8, clone_cases},
    {"lifecycle.exec", {"exec-inherited-fd", "cloexec-closed", "vfork-exit"}, 3, exec_cases},
    {"lifecycle.session", {"session-and-groups"}, 1, session_cases},
    {"lifecycle.exit-group", {"thread-group-exit"}, 1, group_exit},
    {"lifecycle.reparent", {"intermediate-exit", "pid1-adoption", "pid1-reap"}, 3, reparent},
    {"lifecycle.pidfd", {"cloexec", "not-ready", "signal-live", "ready-on-exit", "waitid-nowait", "wait-reap", "signal-reaped"}, 7, pidfd_cases},
    {"lifecycle.clone-pidfd", {"created", "cloexec", "ready-on-exit", "waitid-nowait", "wait-reap"}, 5, clone_pidfd},
};

static const struct definition *find_case(const char *id) {
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        if (strcmp(cases[i].id, id) == 0) return &cases[i];
    }
    return NULL;
}

bool lifecycle_is_case(const char *case_id) { return find_case(case_id) != NULL; }

struct lifecycle_result lifecycle_run(const char *case_id, const char *self_path, lifecycle_emit_fn emit, void *context) {
    struct lifecycle_result run = {0, LIFECYCLE_OK};
    const struct definition *test = find_case(case_id);
    if (!test) { run.error = LIFECYCLE_UNKNOWN_CASE; return run; }
    struct outcome result = {0};
    bool no_children = false;
    bool cleanup_observed = false;
    int fds[2], tracked[2];
    pid_t worker = -1;
    if (pipe(fds) == 0) {
        if (pipe(tracked) != 0) {
            close(fds[0]);
            close(fds[1]);
            run.error = LIFECYCLE_SETUP_FAILED;
            goto emit_results;
        }
        worker = fork();
        if (worker == 0) {
            close(fds[0]);
            close(tracked[0]);
            tracked_fd = tracked[1];
            if (setpgid(0, 0) != 0) _exit(100);
            test->run(&result, self_path);
            ssize_t ignored = write(fds[1], &result, sizeof(result));
            (void)ignored;
            _exit(0);
        }
        close(fds[1]);
        close(tracked[1]);
        if (worker > 0) {
            (void)setpgid(worker, worker);
            int status = 0;
            bool received = read_bounded(fds[0], &result, sizeof(result));
            bool reaped = received && wait_bounded(worker, &status);
            if (!reaped) {
                kill(-worker, SIGKILL);
                kill(worker, SIGKILL);
                reaped = wait_bounded(worker, &status);
            }
            if (!received) memset(&result, 0, sizeof(result));
            if (!received || !reaped || !WIFEXITED(status) || WEXITSTATUS(status) != 0) {
                run.error = LIFECYCLE_WORKER_FAILED;
            }
            int flags = fcntl(tracked[0], F_GETFL);
            if (flags >= 0 && fcntl(tracked[0], F_SETFL, flags | O_NONBLOCK) == 0) {
                pid_t live[8] = {0};
                pid_t event;
                while (read(tracked[0], &event, sizeof(event)) == sizeof(event)) {
                    pid_t pid = event < 0 ? -event : event;
                    if (pid <= 1 || pid == worker) continue;
                    for (size_t i = 0; i < sizeof(live) / sizeof(live[0]); i++) {
                        if (event < 0 && live[i] == pid) live[i] = 0;
                        if (event > 0 && (live[i] == pid || live[i] == 0)) {
                            live[i] = pid;
                            break;
                        }
                    }
                }
                for (size_t i = 0; i < sizeof(live) / sizeof(live[0]); i++) {
                    if (live[i] > 1) kill(live[i], SIGKILL);
                }
            } else {
                run.error = LIFECYCLE_SETUP_FAILED;
            }
        }
        if (worker < 0) run.error = LIFECYCLE_SETUP_FAILED;
        close(tracked[0]);
        close(fds[0]);
    } else {
        run.error = LIFECYCLE_SETUP_FAILED;
    }
    if (getpid() == 1) {
        int status;
        if (test->run == reparent && result.adopted > 1) {
            if (wait_bounded(result.adopted, &status)) {
                observe(&result, 2, WIFEXITED(status) && WEXITSTATUS(status) == 0);
            }
        }
        struct timespec pause = {.tv_nsec = 10000000};
        for (int i = 0; i < 200; i++) {
            pid_t pid = waitpid(-1, &status, WNOHANG);
            if (pid > 0) continue;
            if (pid < 0 && errno == ECHILD) { no_children = true; cleanup_observed = true; break; }
            if (pid < 0 && errno != EINTR) break;
            if (pid == 0) cleanup_observed = true;
            nanosleep(&pause, NULL);
        }
    }
emit_results:
    for (size_t i = 0; i < test->count; i++) {
        if (!(result.observed & (1u << i))) continue;
        struct lifecycle_observation observation = {test->names[i], result.value[i], result.value[i] == 1};
        emit(context, &observation);
        run.emitted++;
    }
    if (cleanup_observed) {
        struct lifecycle_observation cleanup = {"children-reaped", no_children, no_children};
        emit(context, &cleanup);
        run.emitted++;
    }
    if (run.error == LIFECYCLE_OK && run.emitted != test->count + 1) run.error = LIFECYCLE_INCOMPLETE;
    return run;
}
