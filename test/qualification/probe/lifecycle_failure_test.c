// SPDX-License-Identifier: MPL-2.0
/* Build with lifecycle.c and linker wraps for fork, poll, and waitid. */
#define _GNU_SOURCE
#include "lifecycle.h"

#include <errno.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

static int mode;
static pid_t owner;
static int emitted;
static int unobserved_emitted;
static int pidfd_ready;

pid_t __real_fork(void);
int __real_poll(struct pollfd *, nfds_t, int);

pid_t __wrap_fork(void) {
    if (mode == 1) { errno = EAGAIN; return -1; }
    pid_t child = __real_fork();
    if (child == 0 && mode == 2) _exit(77);
    if (child == 0 && mode == 3) for (;;) pause();
    if (child == 0 && mode == 4) _exit(0);
    return child;
}

int __wrap_poll(struct pollfd *fds, nfds_t count, int timeout) {
    if (mode == 3 && getpid() == owner) return 0;
    if (mode == 5 && getpid() != owner && timeout > 0) return 0;
    return __real_poll(fds, count, timeout);
}

int __wrap_waitid(idtype_t type, id_t id, siginfo_t *info, int options) {
    (void)type; (void)id; (void)info; (void)options;
    _exit(101);
}

static void collect(void *context, const struct lifecycle_observation *observation) {
    (void)context;
    emitted++;
    if (!strcmp(observation->name, "ready-on-exit")) pidfd_ready = observation->value == 0;
    if (mode != 5 && strcmp(observation->name, "children-reaped") != 0) unobserved_emitted++;
    if (mode == 5 && !strcmp(observation->name, "waitid-nowait")) unobserved_emitted++;
}

int main(void) {
    owner = getpid();
    for (mode = 1; mode <= 5; mode++) {
        emitted = unobserved_emitted = pidfd_ready = 0;
        struct lifecycle_result result = lifecycle_run(mode == 5 ? "lifecycle.pidfd" : "lifecycle.clone", "/init", collect, NULL);
        enum lifecycle_error expected = mode == 1 ? LIFECYCLE_SETUP_FAILED : mode == 5 ? LIFECYCLE_INCOMPLETE : LIFECYCLE_WORKER_FAILED;
        if (result.error != expected || result.emitted != (size_t)emitted || unobserved_emitted || (mode == 5 && !pidfd_ready)) {
            fprintf(stderr, "mode %d: error=%d expected=%d emitted=%d unobserved=%d ready=%d\n", mode, result.error, expected, emitted, unobserved_emitted, pidfd_ready);
            return 1;
        }
    }
    puts("lifecycle infrastructure failure controls passed");
    return 0;
}
