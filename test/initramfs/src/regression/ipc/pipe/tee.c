// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include "../../common/test.h"
#include <fcntl.h>
#include <signal.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static int in[2];
static int out[2];

FN_SETUP()
{
	signal(SIGPIPE, SIG_IGN);
}
END_SETUP()

FN_TEST(copies_without_consuming)
{
	char buf[8] = { 0 };

	TEST_SUCC(pipe(in));
	TEST_SUCC(pipe(out));
	TEST_RES(write(in[1], "hello", 5), _ret == 5);

	TEST_RES(tee(in[0], out[1], 2, 0), _ret == 2);
	TEST_RES(tee(in[0], out[1], sizeof(buf), SPLICE_F_NONBLOCK), _ret == 5);
	TEST_RES(read(out[0], buf, sizeof(buf)),
		 _ret == 7 && memcmp(buf, "hehello", 7) == 0);
	TEST_RES(read(in[0], buf, sizeof(buf)),
		 _ret == 5 && memcmp(buf, "hello", 5) == 0);

	TEST_ERRNO(tee(in[0], out[1], 1, SPLICE_F_NONBLOCK), EAGAIN);
	TEST_RES(tee(in[0], out[1], 0, 0), _ret == 0);
	TEST_SUCC(close(in[1]));
	TEST_RES(tee(in[0], out[1], 1, 0), _ret == 0);

	TEST_SUCC(close(in[0]));
	TEST_SUCC(close(out[0]));
	TEST_SUCC(close(out[1]));
}
END_TEST()

FN_TEST(copies_data_that_wraps_around)
{
	static char input[65536], output[65536];
	int size;

	for (size_t i = 0; i < sizeof(input); i++)
		input[i] = i * 31 >> 3;

	TEST_SUCC(pipe(in));
	TEST_SUCC(pipe(out));
	size = TEST_RES(fcntl(in[1], F_GETPIPE_SZ), _ret == sizeof(input));
	TEST_RES(write(in[1], input, 5000), _ret == 5000);
	TEST_RES(read(in[0], output, 5000), _ret == 5000);
	TEST_RES(write(in[1], input, size - 4096), _ret == size - 4096);

	TEST_RES(tee(in[0], out[1], size, 0), _ret == size - 4096);
	TEST_RES(read(out[0], output, size), _ret == size - 4096);
	TEST_RES(memcmp(input, output, size - 4096), _ret == 0);

	TEST_SUCC(close(in[0]));
	TEST_SUCC(close(in[1]));
	TEST_SUCC(close(out[0]));
	TEST_SUCC(close(out[1]));
}
END_TEST()

FN_TEST(rejects_invalid_arguments)
{
	int null;

	TEST_SUCC(pipe(in));
	TEST_SUCC(pipe(out));
	null = TEST_SUCC(open("/dev/null", O_RDWR));
	TEST_RES(write(in[1], "x", 1), _ret == 1);

	TEST_ERRNO(tee(in[0], in[1], 1, 0), EINVAL);
	TEST_ERRNO(tee(null, out[1], 1, 0), EINVAL);
	TEST_ERRNO(tee(in[0], null, 1, 0), EINVAL);
	TEST_ERRNO(tee(in[0], out[1], 1, 0x10), EINVAL);
	TEST_ERRNO(tee(in[1], out[1], 1, 0), EBADF);
	TEST_ERRNO(tee(in[0], out[0], 1, 0), EBADF);
	TEST_ERRNO(tee(-1, out[1], 1, 0), EBADF);

	TEST_SUCC(close(out[0]));
	TEST_ERRNO(tee(in[0], out[1], 1, 0), EPIPE);

	TEST_SUCC(close(null));
	TEST_SUCC(close(in[0]));
	TEST_SUCC(close(in[1]));
	TEST_SUCC(close(out[1]));
}
END_TEST()

FN_TEST(reports_a_full_output)
{
	static char page[4096];

	TEST_SUCC(pipe(in));
	TEST_SUCC(pipe(out));
	TEST_RES(fcntl(out[1], F_SETPIPE_SZ, sizeof(page)),
		 _ret == sizeof(page));
	TEST_RES(write(out[1], page, sizeof(page)), _ret == sizeof(page));
	TEST_RES(write(in[1], "x", 1), _ret == 1);

	TEST_ERRNO(tee(in[0], out[1], 1, SPLICE_F_NONBLOCK), EAGAIN);
	TEST_SUCC(fcntl(out[1], F_SETFL, O_NONBLOCK));
	TEST_ERRNO(tee(in[0], out[1], 1, 0), EAGAIN);

	TEST_SUCC(close(in[0]));
	TEST_SUCC(close(in[1]));
	TEST_SUCC(close(out[0]));
	TEST_SUCC(close(out[1]));
}
END_TEST()

FN_TEST(waits_for_input_and_output)
{
	static char page[4096];
	char byte;
	int status;
	pid_t pid;

	TEST_SUCC(pipe(in));
	TEST_SUCC(pipe(out));
	TEST_RES(fcntl(out[1], F_SETPIPE_SZ, sizeof(page)),
		 _ret == sizeof(page));
	TEST_RES(write(out[1], page, sizeof(page)), _ret == sizeof(page));

	pid = TEST_SUCC(fork());
	if (pid == 0) {
		usleep(100 * 1000);
		CHECK_WITH(write(in[1], "x", 1), _ret == 1);
		usleep(100 * 1000);
		CHECK_WITH(read(out[0], page, sizeof(page)),
			   _ret == sizeof(page));
		_exit(0);
	}

	TEST_RES(tee(in[0], out[1], 1, 0), _ret == 1);
	TEST_RES(read(out[0], &byte, 1), _ret == 1 && byte == 'x');
	TEST_RES(waitpid(pid, &status, 0),
		 _ret == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);

	TEST_SUCC(close(in[0]));
	TEST_SUCC(close(in[1]));
	TEST_SUCC(close(out[0]));
	TEST_SUCC(close(out[1]));
}
END_TEST()
