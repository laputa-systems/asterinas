// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <fcntl.h>
#include <linux/futex.h>
#include <poll.h>
#include <sched.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

struct clone_probe {
    int report_fd;
    _Atomic int tid;
    _Atomic int ready_to_exit;
};

static _Alignas(16) char tls_token[16];

static inline long raw_call(long number, long first, long second, long third)
{
    register long x8 asm("x8") = number;
    register long x0 asm("x0") = first;
    register long x1 asm("x1") = second;
    register long x2 asm("x2") = third;
    asm volatile("svc #0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2) : "memory");
    return x0;
}

static int child(void *argument)
{
    struct clone_probe *probe = argument;
    uintptr_t tls;
    asm volatile("mrs %0, tpidr_el0" : "=r"(tls));
    long tid = raw_call(SYS_gettid, 0, 0, 0);
    unsigned char result = (tls == (uintptr_t)tls_token) |
                           ((atomic_load(&probe->tid) == tid) << 1);
    raw_call(SYS_write, probe->report_fd, (long)&result, sizeof(result));
    while (!atomic_load(&probe->ready_to_exit)) raw_call(SYS_sched_yield, 0, 0, 0);
    struct timespec delay = {.tv_nsec = 50000000};
    raw_call(SYS_nanosleep, (long)&delay, 0, 0);
    return 0;
}

static int run_clone(void)
{
    const size_t stack_size = 64 * 1024;
    char *stack = mmap(NULL, stack_size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    int fds[2];
    if (stack == MAP_FAILED || pipe(fds) != 0) return 0;

    struct clone_probe probe = {.report_fd = fds[1], .tid = -1};
    int flags = CLONE_VM | CLONE_SETTLS | CLONE_CHILD_SETTID | CLONE_CHILD_CLEARTID | SIGCHLD;
    pid_t pid = clone(child, stack + stack_size, flags, &probe, NULL, tls_token, &probe.tid);
    if (pid < 0) {
        perror("legacy clone");
        return 0;
    }
    unsigned char result = 0;
    struct pollfd fd = {.fd = fds[0], .events = POLLIN};
    int reported = poll(&fd, 1, 2000) == 1 && read(fd.fd, &result, sizeof(result)) == sizeof(result);
    atomic_store(&probe.ready_to_exit, 1);
    struct timespec deadline = {.tv_sec = 2};
    long wake = syscall(SYS_futex, &probe.tid, FUTEX_WAIT, pid, &deadline, NULL, 0);
    int status = 0;
    int exited = waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0;
    int cleared = atomic_load(&probe.tid) == 0;
    printf("legacy clone reported=%d tls=%d child_tid_set=%d child_tid_cleared=%d futex_woke=%d exited=%d\n",
           reported, !!(result & 1), !!(result & 2), cleared, wake == 0, exited);
    return reported && result == 3 && cleared && wake == 0 && exited;
}

int main(void)
{
    mount("devtmpfs", "/dev", "devtmpfs", 0, NULL);
    int console = open("/dev/console", O_RDWR);
    if (console >= 0) {
        dup2(console, 1);
        dup2(console, 2);
        close(console);
    }
    setvbuf(stdout, NULL, _IONBF, 0);
    printf("legacy clone result=%s\n", run_clone() ? "pass" : "fail");
    reboot(RB_POWER_OFF);
    for (;;) pause();
}
