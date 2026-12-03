// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#include "identity.h"

enum failure {
    CLOCK_BEFORE_FORK,
    INTERRUPTED_SIGNAL_AND_WAIT,
    SIGNAL_CHILD_ABSENT,
    SIGNAL_DENIED,
    WAIT_STAYS_INTERRUPTED,
    CHILD_ALREADY_REAPED,
};

static enum failure mode;
static int gate[2];
static pid_t child;
static unsigned int clock_calls;
static unsigned int clock_calls_after_signal;
static unsigned int signals;
static unsigned int waits_after_signal;
static bool normal_exit_reported;

pid_t __real_fork(void);
pid_t __real_waitpid(pid_t, int *, int);
int __real_clock_gettime(clockid_t, struct timespec *);
int __real_kill(pid_t, int);

static void require(bool condition, const char *expression) {
    if (condition) return;
    fprintf(stderr, "identity failure control %d: %s\n", mode, expression);
    exit(1);
}

#define REQUIRE(condition) require((condition), #condition)

pid_t __wrap_fork(void) {
    pid_t result = __real_fork();
    if (result == 0) {
        close(gate[1]);
        char byte;
        _exit(read(gate[0], &byte, 1) == 1 ? 0 : 1);
    }
    REQUIRE(result > 0);
    child = result;
    if (mode == CHILD_ALREADY_REAPED) {
        REQUIRE(write(gate[1], "x", 1) == 1);
        REQUIRE(__real_waitpid(child, NULL, 0) == child);
    }
    return result;
}

int __wrap_clock_gettime(clockid_t clock, struct timespec *now) {
    clock_calls++;
    if (signals != 0) clock_calls_after_signal++;
    if (mode == CLOCK_BEFORE_FORK || clock_calls > 1) {
        errno = EIO;
        return -1;
    }
    return __real_clock_gettime(clock, now);
}

int __wrap_kill(pid_t pid, int signal) {
    REQUIRE(pid == child && signal == SIGKILL);
    signals++;
    if (mode == INTERRUPTED_SIGNAL_AND_WAIT && signals == 1) {
        errno = EINTR;
        return -1;
    }
    if (mode == SIGNAL_CHILD_ABSENT || mode == SIGNAL_DENIED) {
        REQUIRE(write(gate[1], "x", 1) == 1);
        errno = mode == SIGNAL_CHILD_ABSENT ? ESRCH : EPERM;
        return -1;
    }
    return __real_kill(pid, signal);
}

pid_t __wrap_waitpid(pid_t pid, int *status, int options) {
    if (signals != 0) {
        waits_after_signal++;
        if (mode == WAIT_STAYS_INTERRUPTED ||
            (mode == INTERRUPTED_SIGNAL_AND_WAIT && waits_after_signal == 1)) {
            errno = EINTR;
            return -1;
        }
    }
    return __real_waitpid(pid, status, options);
}

static void collect(void *context, const struct probe_observation *observation) {
    (void)context;
    if (strcmp(observation->name, "child-exited-and-reaped") == 0) {
        normal_exit_reported = observation->passed;
    }
}

int main(void) {
    for (mode = CLOCK_BEFORE_FORK; mode <= CHILD_ALREADY_REAPED; mode++) {
        REQUIRE(pipe(gate) == 0);
        child = 0;
        clock_calls = clock_calls_after_signal = signals = waits_after_signal = 0;
        normal_exit_reported = false;
        struct probe_result result = identity_run("/init", collect, NULL);
        close(gate[0]);
        close(gate[1]);
        REQUIRE(clock_calls_after_signal == 0 && !normal_exit_reported);

        if (mode == CLOCK_BEFORE_FORK) {
            REQUIRE(result.error == PROBE_SETUP_FAILED && child == 0 && signals == 0);
            continue;
        }
        if (mode == WAIT_STAYS_INTERRUPTED) {
            REQUIRE(result.error == PROBE_WORKER_FAILED && signals == 1);
            REQUIRE(waits_after_signal > 0 && waits_after_signal <= 200);
            int status;
            REQUIRE(__real_waitpid(child, &status, 0) == child && WIFSIGNALED(status));
            continue;
        }
        errno = 0;
        REQUIRE(child > 0 && __real_waitpid(child, NULL, WNOHANG) == -1 && errno == ECHILD);
        if (mode == CHILD_ALREADY_REAPED) {
            REQUIRE(result.error == PROBE_WORKER_FAILED && signals == 0);
        } else {
            REQUIRE(result.error == PROBE_OK && waits_after_signal >= 1);
            REQUIRE(signals == (mode == INTERRUPTED_SIGNAL_AND_WAIT ? 2u : 1u));
            if (mode == INTERRUPTED_SIGNAL_AND_WAIT) REQUIRE(waits_after_signal >= 2);
        }
    }
    puts("identity child cleanup failure controls passed");
    return 0;
}
