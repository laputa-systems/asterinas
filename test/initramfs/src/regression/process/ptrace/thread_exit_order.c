// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <pthread.h>
#include <signal.h>
#include <sys/ptrace.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"
#include "../../common/yama_ptrace_scope.h"

static void *wait_forever(void *arg)
{
	for (;;) {
		pause();
	}
	return arg;
}

// Linux reports the exit of a main thread only after the tracer has waited for
// the other threads. Each exit is reported once, whichever comes first.
FN_TEST(main_thread_exit_is_reported_last)
{
	SKIP_TEST_IF(read_yama_scope() == YAMA_SCOPE_NO_ATTACH);

	pid_t pid = TEST_SUCC(fork());
	if (pid == 0) {
		pthread_t thread;
		CHECK(ptrace(PTRACE_TRACEME, 0, 0, 0));
		CHECK(raise(SIGSTOP));
		CHECK_WITH(pthread_create(&thread, NULL, wait_forever, NULL),
			   _ret == 0);
		_exit(3);
	}

	int status;
	unsigned long tid = 0;
	TEST_RES(waitpid(pid, &status, 0), _ret == pid && WIFSTOPPED(status) &&
						   WSTOPSIG(status) == SIGSTOP);
	TEST_SUCC(ptrace(PTRACE_SETOPTIONS, pid, 0, PTRACE_O_TRACECLONE));
	TEST_SUCC(ptrace(PTRACE_CONT, pid, 0, 0));
	TEST_RES(waitpid(pid, &status, 0),
		 _ret == pid && (status >> 8) ==
					(SIGTRAP | (PTRACE_EVENT_CLONE << 8)));
	TEST_SUCC(ptrace(PTRACE_GETEVENTMSG, pid, 0, &tid));
	TEST_RES(waitpid((pid_t)tid, &status, __WALL),
		 _ret == (pid_t)tid && WIFSTOPPED(status) &&
			 WSTOPSIG(status) == SIGSTOP);
	TEST_SUCC(ptrace(PTRACE_CONT, (pid_t)tid, 0, 0));
	TEST_SUCC(ptrace(PTRACE_CONT, pid, 0, 0));

	// Let both threads exit before the first wait.
	TEST_SUCC(usleep(200 * 1000));
	TEST_RES(waitpid(pid, &status, WNOHANG), _ret == 0);
	TEST_RES(waitpid(-1, &status, __WALL),
		 _ret == (pid_t)tid && WIFEXITED(status) &&
			 WEXITSTATUS(status) == 3);
	TEST_RES(waitpid(-1, &status, __WALL),
		 _ret == pid && WIFEXITED(status) && WEXITSTATUS(status) == 3);
	TEST_ERRNO(waitpid(-1, &status, __WALL), ECHILD);
}
END_TEST()
