// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <signal.h>
#include <sys/ptrace.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"
#include "../../common/yama_ptrace_scope.h"

static pid_t start_tracee(void (*body)(void))
{
	pid_t pid = CHECK(fork());
	if (pid == 0) {
		CHECK(ptrace(PTRACE_TRACEME, 0, 0, 0));
		CHECK(raise(SIGSTOP));
		body();
		_exit(-1);
	}

	int status;
	CHECK_WITH(waitpid(pid, &status, 0),
		   _ret == pid && WIFSTOPPED(status) &&
			   WSTOPSIG(status) == SIGSTOP);
	return pid;
}

static void exit_with_seven(void)
{
	// A traced thread would stop at this signal.
	CHECK_WITH(signal(SIGUSR1, SIG_IGN), _ret != SIG_ERR);
	CHECK(raise(SIGUSR1));
	_exit(7);
}

static void wait_forever(void)
{
	for (;;) {
		pause();
	}
}

static void fork_and_reap(void)
{
	pid_t child = CHECK(fork());
	if (child == 0) {
		exit_with_seven();
	}

	int status;
	CHECK_WITH(waitpid(child, &status, 0),
		   _ret == child && WIFEXITED(status) &&
			   WEXITSTATUS(status) == 7);
	_exit(0);
}

FN_TEST(detached_thread_runs_untraced)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	int status;
	pid_t pid = TEST_SUCC(start_tracee(exit_with_seven));
	TEST_SUCC(ptrace(PTRACE_DETACH, pid, 0, 0));
	TEST_ERRNO(ptrace(PTRACE_CONT, pid, 0, 0), ESRCH);
	TEST_ERRNO(ptrace(PTRACE_DETACH, pid, 0, 0), ESRCH);
	TEST_RES(waitpid(pid, &status, 0),
		 _ret == pid && WIFEXITED(status) && WEXITSTATUS(status) == 7);
}
END_TEST()

FN_TEST(detach_delivers_the_signal)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	int status;
	pid_t pid = TEST_SUCC(start_tracee(wait_forever));
	TEST_SUCC(ptrace(PTRACE_DETACH, pid, 0, SIGUSR1));
	TEST_RES(waitpid(pid, &status, 0), _ret == pid && WIFSIGNALED(status) &&
						   WTERMSIG(status) == SIGUSR1);
}
END_TEST()

FN_TEST(detach_needs_a_stopped_tracee)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	int status;
	pid_t pid = TEST_SUCC(start_tracee(wait_forever));
	TEST_SUCC(ptrace(PTRACE_CONT, pid, 0, 0));
	TEST_ERRNO(ptrace(PTRACE_DETACH, pid, 0, 0), ESRCH);
	TEST_SUCC(kill(pid, SIGKILL));
	TEST_RES(waitpid(pid, &status, 0), _ret == pid && WIFSIGNALED(status) &&
						   WTERMSIG(status) == SIGKILL);
}
END_TEST()

FN_TEST(detach_from_a_forked_child)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	int status;
	unsigned long child = 0;
	pid_t pid = TEST_SUCC(start_tracee(fork_and_reap));
	TEST_SUCC(ptrace(PTRACE_SETOPTIONS, pid, 0, PTRACE_O_TRACEFORK));
	TEST_SUCC(ptrace(PTRACE_CONT, pid, 0, 0));
	TEST_RES(waitpid(pid, &status, 0),
		 _ret == pid &&
			 (status >> 8) == (SIGTRAP | (PTRACE_EVENT_FORK << 8)));
	TEST_SUCC(ptrace(PTRACE_GETEVENTMSG, pid, 0, &child));
	TEST_RES(waitpid((pid_t)child, &status, __WALL),
		 _ret == (pid_t)child && WIFSTOPPED(status) &&
			 WSTOPSIG(status) == SIGSTOP);
	TEST_SUCC(ptrace(PTRACE_DETACH, (pid_t)child, 0, 0));
	TEST_SUCC(ptrace(PTRACE_DETACH, pid, 0, 0));
	TEST_RES(waitpid(pid, &status, 0),
		 _ret == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
}
END_TEST()
