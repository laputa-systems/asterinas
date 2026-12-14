// SPDX-License-Identifier: MPL-2.0

#include "../../common/test.h"

#include <sys/prctl.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static void *exit_group_after_main_thread(void *arg)
{
	(void)arg;
	usleep(200 * 1000);
	syscall(SYS_exit_group, 7);
	return NULL;
}

FN_SETUP(subreaper)
{
	CHECK(prctl(PR_SET_CHILD_SUBREAPER, 1));
}
END_SETUP()

FN_TEST(last_non_main_thread_moves_zombie_child_to_reaper)
{
	int pipefd[2];
	pid_t child, grandchild;
	pthread_t thread;
	siginfo_t info;
	int status;

	CHECK(pipe(pipefd));
	child = CHECK(fork());
	if (child == 0) {
		grandchild = CHECK(fork());
		if (grandchild == 0)
			_exit(5);
		CHECK(waitid(P_PID, grandchild, &info, WEXITED | WNOWAIT));
		CHECK_WITH(write(pipefd[1], &grandchild, sizeof(grandchild)),
			   _ret == sizeof(grandchild));
		CHECK(pthread_create(&thread, NULL,
				     exit_group_after_main_thread, NULL));
		syscall(SYS_exit, 0);
	}
	CHECK(close(pipefd[1]));
	CHECK_WITH(read(pipefd[0], &grandchild, sizeof(grandchild)),
		   _ret == sizeof(grandchild));
	CHECK(close(pipefd[0]));

	TEST_RES(waitpid(child, &status, 0), _ret == child &&
						     WIFEXITED(status) &&
						     WEXITSTATUS(status) == 7);
	TEST_RES(waitpid(grandchild, &status, 0),
		 _ret == grandchild && WIFEXITED(status) &&
			 WEXITSTATUS(status) == 5);
}
END_TEST()
