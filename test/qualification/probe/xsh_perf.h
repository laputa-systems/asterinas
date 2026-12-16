// SPDX-License-Identifier: MPL-2.0
#ifndef QUAL_XSH_PERF_H
#define QUAL_XSH_PERF_H

#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

struct xsh_measurement {
    long long wall_ns;
    long long cpu_us;
    long peak_kib;
};

static long long xsh_clock(void) {
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &now)) return -1;
    return now.tv_sec * 1000000000LL + now.tv_nsec;
}

static long long children_cpu_us(void) {
    struct rusage usage;
    if (getrusage(RUSAGE_CHILDREN, &usage)) return -1;
    return (usage.ru_utime.tv_sec + usage.ru_stime.tv_sec) * 1000000LL +
           usage.ru_utime.tv_usec + usage.ru_stime.tv_usec;
}

static int measure_xsh(const char *arg, const char *expected, struct xsh_measurement *sample) {
    int fds[2];
    if (pipe2(fds, O_CLOEXEC)) return -1;
    long long cpu = children_cpu_us();
    long long start = xsh_clock();
    pid_t child = fork();
    if (!child) {
        close(fds[0]);
        if (dup2(fds[1], STDOUT_FILENO) < 0 || dup2(fds[1], STDERR_FILENO) < 0 ||
            syscall(SYS_close_range, 3u, UINT_MAX, 0u)) _exit(126);
        execve("./xsh", (char *[]){"./xsh", (char *)arg, NULL},
               (char *[]){"PATH=/", "HOME=/tmp", "TMPDIR=/tmp", NULL});
        _exit(127);
    }
    close(fds[1]);
    if (child < 0) {
        close(fds[0]);
        return -1;
    }
    char output[256];
    size_t used = 0;
    ssize_t n;
    do {
        n = read(fds[0], output + used, sizeof(output) - used);
        if (n > 0) used += (size_t)n;
    } while (used < sizeof(output) && (n > 0 || (n < 0 && errno == EINTR)));
    close(fds[0]);
    int status;
    struct rusage usage = {0};
    pid_t waited;
    do {
        waited = wait4(child, &status, 0, &usage);
    } while (waited < 0 && errno == EINTR);
    long long end = xsh_clock();
    if (waited != child || !WIFEXITED(status) || WEXITSTATUS(status) || n != 0 ||
        start < 0 || end <= start || used != strlen(expected) || memcmp(output, expected, used)) {
        fprintf(stderr, "XSH %s failed verification, output: %.*s\n", arg, (int)used, output);
        return -1;
    }
    sample->wall_ns = end - start;
    sample->cpu_us = children_cpu_us() - cpu;
    if (cpu < 0 || sample->cpu_us < 0) return -1;
    sample->peak_kib = usage.ru_maxrss;
    return 0;
}

static int xsh_perf(struct xsh_measurement samples[4]) {
    const char *version = "xsh 0.0.1 (a9b1734fa817c90c79a9cfc93c350408751c9e1e)\n";
    for (int i = 0; i < 4; ++i) {
        if (measure_xsh(i < 2 ? "--version" : "./orchestrate.xsh",
                        i < 2 ? version : "four children verified\n", &samples[i])) return -1;
    }
    if (waitpid(-1, NULL, WNOHANG) != -1 || errno != ECHILD) return -1;
    return 0;
}

#endif
