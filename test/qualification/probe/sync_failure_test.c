// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include "sync.h"
#include <errno.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <unistd.h>
static int mode;
static pid_t owner;
static int emitted;
pid_t __real_fork(void);
int __real_poll(struct pollfd *, nfds_t, int);
ssize_t __real_write(int, const void *, size_t);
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
    return __real_poll(fds, count, timeout);
}
ssize_t __wrap_write(int fd, const void *data, size_t size) {
    ssize_t result = __real_write(fd, data, size);
    if (mode == 5 && getpid() != owner) _exit(77);
    return result;
}
static void collect(void *context, const struct probe_observation *observation) {
    (void)context;
    if (!observation->passed) _exit(2);
    emitted++;
}
int main(void) {
    owner = getpid();
    for (mode = 1; mode <= 5; mode++) {
        emitted = 0;
        struct probe_result result = sync_run("sync.futex-private", collect, NULL);
        enum probe_error expected = mode == 1 ? PROBE_SETUP_FAILED : PROBE_WORKER_FAILED;
        int expected_emitted = mode == 5 ? 4 : 0;
        if (result.error != expected || result.emitted != (size_t)expected_emitted || emitted != expected_emitted) {
            fprintf(stderr,"mode %d error=%d expected=%d emitted=%d expected=%d\n",mode,result.error,expected,emitted,expected_emitted);
            return 1;
        }
    }
    puts("sync failure controls passed");
}
