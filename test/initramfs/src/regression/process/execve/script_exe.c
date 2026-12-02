// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"

FN_TEST(script_proc_exe_identifies_the_interpreter)
{
	char path[] = "/tmp/x-XXXXXX";
	const char script[] = "#!/bin/sh\nread -r name < /proc/$$/comm\nprintf '%s\\n' \"$0\" \"$1\" \"$name\"\nreadlink /proc/$$/exe\n";
	char expected[PATH_MAX];
	int pipefd[2], status;
	char *resolved = realpath("/bin/sh", expected);
	CHECK_WITH(resolved, _ret != NULL);
	int script_fd = CHECK(mkstemp(path));
	CHECK_WITH(write(script_fd, script, sizeof(script) - 1), _ret == sizeof(script) - 1);
	CHECK(fchmod(script_fd, 0755));
	CHECK(close(script_fd));
	CHECK(pipe(pipefd));
	pid_t child = CHECK(fork());
	if (child == 0) {
		close(pipefd[0]);
		if (dup2(pipefd[1], STDOUT_FILENO) < 0) _exit(120);
		close(pipefd[1]);
		execl(path, "custom-argv0", "argument", (char *)NULL);
		_exit(121);
	}
	CHECK(close(pipefd[1]));
	FILE *output = CHECK_WITH(fdopen(pipefd[0], "r"), _ret != NULL);
	char script_name[PATH_MAX], argument[64], comm[64], interpreter[PATH_MAX];
	CHECK_WITH(fgets(script_name, sizeof(script_name), output), _ret != NULL);
	CHECK_WITH(fgets(argument, sizeof(argument), output), _ret != NULL);
	CHECK_WITH(fgets(comm, sizeof(comm), output), _ret != NULL);
	CHECK_WITH(fgets(interpreter, sizeof(interpreter), output), _ret != NULL);
	CHECK(fclose(output));
	TEST_RES(waitpid(child, &status, 0), _ret == child && WIFEXITED(status) && WEXITSTATUS(status) == 0);
	script_name[strcspn(script_name, "\n")] = 0;
	argument[strcspn(argument, "\n")] = 0;
	comm[strcspn(comm, "\n")] = 0;
	interpreter[strcspn(interpreter, "\n")] = 0;
	TEST_RES(strcmp(script_name, path), _ret == 0);
	TEST_RES(strcmp(argument, "argument"), _ret == 0);
	TEST_RES(strcmp(comm, path + sizeof("/tmp/") - 1), _ret == 0);
	TEST_RES(strcmp(interpreter, expected), _ret == 0);
	TEST_SUCC(unlink(path));
}
END_TEST()
