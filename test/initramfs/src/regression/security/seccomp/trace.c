// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include <errno.h>
#include <linux/audit.h>
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/user.h>
#include <sys/wait.h>
#include <unistd.h>

/* Use an explicit ABI layout, independent of the installed libc headers. */
struct syscall_info {
    uint8_t op, pad[3];
    uint32_t arch;
    uint64_t ip, sp;
    union {
        struct { uint64_t nr, args[6]; } entry;
        struct { int64_t rval; uint8_t is_error; } exit;
        struct { uint64_t nr, args[6]; uint32_t data; } seccomp;
    };
};

enum scenario { NO_TRACER, NO_OPTION, CONT, EXIT_INFO, NEGATIVE, DENIED, ENTRY_FIRST };

static int install(void)
{
    struct sock_filter filter[] = {
        BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, nr)),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_getpid, 0, 1),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_TRACE | 0x1234),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_getppid, 0, 1),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | EACCES),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
    };
    struct sock_fprog prog = { .len = sizeof(filter) / sizeof(filter[0]), .filter = filter };
    return prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) ||
           prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &prog);
}

static void child(enum scenario mode)
{
    if (install()) _exit(10);
    /* raise() may itself call getpid(), which the filter above traps. */
    if (mode != NO_TRACER && (ptrace(PTRACE_TRACEME, 0, 0, 0) ||
                              syscall(SYS_tkill, syscall(SYS_gettid), SIGSTOP))) _exit(11);
    errno = 0;
    long ret = syscall(SYS_getpid, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66);
    if (mode == NO_TRACER || mode == NO_OPTION) _exit(ret == -1 && errno == ENOSYS ? 0 : 12);
    if (mode == NEGATIVE) _exit(ret == 12345 ? 0 : 13);
    if (mode == DENIED) _exit(ret == -1 && errno == EACCES ? 0 : 14);
    _exit(ret > 0 ? 0 : 15);
}

#define CHECK(x) do { if (!(x)) { fprintf(stderr, "trace: %s:%d: %s (errno=%d)\n", __FILE__, __LINE__, #x, errno); goto fail; } } while (0)

static int run(enum scenario mode)
{
    pid_t pid = fork();
    int status = 0, reaped = 0;
    struct syscall_info info;
    CHECK(pid >= 0);
    if (!pid) child(mode);
    if (mode == NO_TRACER) goto finish;
    CHECK(waitpid(pid, &status, 0) == pid && WIFSTOPPED(status) && WSTOPSIG(status) == SIGSTOP);
    memset(&info, 0xa5, sizeof(info));
    CHECK(ptrace(PTRACE_GET_SYSCALL_INFO, pid, sizeof(info), &info) == 24);
    CHECK(info.op == 0 && info.arch == AUDIT_ARCH_X86_64 && info.ip && info.sp);
    CHECK(ptrace(PTRACE_SETOPTIONS, pid, 0, PTRACE_O_TRACESYSGOOD | PTRACE_O_EXITKILL |
                 (mode == NO_OPTION ? 0 : PTRACE_O_TRACESECCOMP)) == 0);
    CHECK(ptrace(mode == ENTRY_FIRST ? PTRACE_SYSCALL : PTRACE_CONT, pid, 0, 0) == 0);
    if (mode == NO_OPTION) goto finish;
    if (mode == ENTRY_FIRST) {
        CHECK(waitpid(pid, &status, 0) == pid && WIFSTOPPED(status) && WSTOPSIG(status) == (SIGTRAP | 0x80));
        CHECK(ptrace(PTRACE_GET_SYSCALL_INFO, pid, sizeof(info), &info) == 80);
        CHECK(info.op == 1 && info.entry.nr == SYS_getpid && info.entry.args[0] == 0x11);
        CHECK(ptrace(PTRACE_SYSCALL, pid, 0, 0) == 0);
    }
    CHECK(waitpid(pid, &status, 0) == pid && WIFSTOPPED(status) && ((unsigned)status >> 16) == PTRACE_EVENT_SECCOMP);
    unsigned long msg = 0;
    CHECK(ptrace(PTRACE_GETEVENTMSG, pid, 0, &msg) == 0 && msg == 0x1234);
    memset(&info, 0xa5, sizeof(info));
    CHECK(ptrace(PTRACE_GET_SYSCALL_INFO, pid, 4, &info) == 84);
    CHECK(info.op == 3 && info.pad[0] == 0 && info.arch == 0xa5a5a5a5);
    CHECK(ptrace(PTRACE_GET_SYSCALL_INFO, pid, sizeof(info), &info) == 84);
    CHECK(info.op == 3 && info.arch == AUDIT_ARCH_X86_64 && info.ip && info.sp &&
          info.seccomp.nr == SYS_getpid && info.seccomp.data == 0x1234 &&
          info.seccomp.args[0] == 0x11 && info.seccomp.args[1] == 0x22 &&
          info.seccomp.args[2] == 0x33 && info.seccomp.args[3] == 0x44 &&
          info.seccomp.args[4] == 0x55 && info.seccomp.args[5] == 0x66);
    if (mode == NEGATIVE || mode == DENIED) {
        struct user_regs_struct regs;
        CHECK(ptrace(PTRACE_GETREGS, pid, 0, &regs) == 0);
        regs.orig_rax = mode == NEGATIVE ? (unsigned long)-1 : SYS_getppid;
        regs.rax = 12345;
        CHECK(ptrace(PTRACE_SETREGS, pid, 0, &regs) == 0);
    }
    CHECK(ptrace(mode == EXIT_INFO || mode == ENTRY_FIRST ? PTRACE_SYSCALL : PTRACE_CONT, pid, 0, 0) == 0);
    if (mode == EXIT_INFO || mode == ENTRY_FIRST) {
        CHECK(waitpid(pid, &status, 0) == pid && WIFSTOPPED(status) && WSTOPSIG(status) == (SIGTRAP | 0x80));
        CHECK(ptrace(PTRACE_GET_SYSCALL_INFO, pid, sizeof(info), &info) == 33);
        CHECK(info.op == 2 && info.exit.rval == pid && info.exit.is_error == 0);
        CHECK(ptrace(PTRACE_CONT, pid, 0, 0) == 0);
    }
finish:
    CHECK(waitpid(pid, &status, 0) == pid);
    reaped = 1;
    CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    return 0;
fail:
    if (pid > 0 && !reaped) { kill(pid, SIGKILL); waitpid(pid, &status, 0); }
    return 1;
}

int main(void)
{
    alarm(30);
    for (enum scenario mode = NO_TRACER; mode <= ENTRY_FIRST; mode++) {
        if (run(mode)) { fprintf(stderr, "seccomp trace scenario %d failed\n", mode); return 1; }
    }
    puts("seccomp trace: all scenarios passed");
    return 0;
}
