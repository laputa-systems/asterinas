// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <stdint.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"

#define TEST_FILE "/tmp/fcntl_lock_regression"
#define CLONE_STACK_SIZE 4096

static char clone_stack[CLONE_STACK_SIZE];

static int open_test_file(void)
{
	return open(TEST_FILE, O_CREAT | O_RDWR | O_TRUNC, 0666);
}

static int try_write_lock(int fd, off_t start, off_t len)
{
	struct flock lock = {
		.l_type = F_WRLCK,
		.l_whence = SEEK_SET,
		.l_start = start,
		.l_len = len,
	};

	return fcntl(fd, F_SETLK, &lock);
}

static int unlock_range(int fd, off_t start, off_t len)
{
	struct flock lock = {
		.l_type = F_UNLCK,
		.l_whence = SEEK_SET,
		.l_start = start,
		.l_len = len,
	};

	return fcntl(fd, F_SETLK, &lock);
}

static int child_try_write_lock(off_t start, off_t len)
{
	pid_t child = CHECK(fork());
	if (child == 0) {
		int fd = CHECK(open(TEST_FILE, O_RDWR));
		int ret = try_write_lock(fd, start, len);

		if (ret == 0) {
			_exit(0);
		}

		_exit(errno);
	}

	int status = 0;
	CHECK(waitpid(child, &status, 0));
	if (!WIFEXITED(status)) {
		errno = ECHILD;
		return -1;
	}

	return WEXITSTATUS(status);
}

static int clone_child_exit(void *arg)
{
	(void)arg;
	return 0;
}

static int clone_child_close(void *arg)
{
	CHECK(close((int)(intptr_t)arg));
	return 0;
}

FN_SETUP(create)
{
	int fd = CHECK(open_test_file());
	CHECK(close(fd));
}
END_SETUP()

FN_TEST(unlock_middle_range)
{
	int fd = TEST_SUCC(open(TEST_FILE, O_RDWR));

	TEST_SUCC(try_write_lock(fd, 0, 100));
	TEST_SUCC(unlock_range(fd, 20, 60));
	TEST_RES(child_try_write_lock(20, 60), _ret == 0);

	TEST_SUCC(close(fd));
}
END_TEST()

FN_TEST(close_dup_fd_releases_locks)
{
	int fd = TEST_SUCC(open(TEST_FILE, O_RDWR));
	int duplicated_fd = TEST_SUCC(dup(fd));

	TEST_SUCC(try_write_lock(fd, 0, 100));
	TEST_SUCC(close(duplicated_fd));
	TEST_RES(child_try_write_lock(0, 100), _ret == 0);

	TEST_SUCC(close(fd));
}
END_TEST()

FN_TEST(process_exit_releases_locks)
{
	int fd = TEST_SUCC(open(TEST_FILE, O_RDWR));

	pid_t child = TEST_SUCC(fork());
	if (child == 0) {
		CHECK(try_write_lock(fd, 0, 100));
		_exit(0);
	}

	/* Exiting the sole owner closes its file table and releases its locks. */
	int status = 0;
	TEST_RES(waitpid(child, &status, 0), _ret == child &&
						     WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);
	TEST_SUCC(try_write_lock(fd, 0, 100));

	TEST_SUCC(close(fd));
}
END_TEST()

FN_TEST(forked_process_close_keeps_parent_locks)
{
	int fd = TEST_SUCC(open(TEST_FILE, O_RDWR));

	TEST_SUCC(try_write_lock(fd, 0, 100));
	pid_t child = TEST_SUCC(fork());
	if (child == 0) {
		/* fork() gives the child a distinct file table and lock owner. */
		CHECK(close(fd));
		_exit(0);
	}

	int status = 0;
	TEST_RES(waitpid(child, &status, 0), _ret == child &&
						     WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);
	TEST_RES(child_try_write_lock(0, 100), _ret == EAGAIN);

	TEST_SUCC(close(fd));
}
END_TEST()

FN_TEST(shared_file_table_exit_keeps_locks)
{
	int fd = TEST_SUCC(open(TEST_FILE, O_RDWR));

	TEST_SUCC(try_write_lock(fd, 0, 100));
	/* CLONE_FILES makes the child share the parent's file table. */
	pid_t child = TEST_SUCC(clone(clone_child_exit,
				      clone_stack + sizeof(clone_stack),
				      CLONE_FILES | SIGCHLD, NULL));

	/* One sharer exiting must not release locks owned by the shared table. */
	int status = 0;
	TEST_RES(waitpid(child, &status, 0), _ret == child &&
						     WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);
	TEST_RES(child_try_write_lock(0, 100), _ret == EAGAIN);

	TEST_SUCC(close(fd));
}
END_TEST()

FN_TEST(shared_file_table_close_releases_locks)
{
	int fd = TEST_SUCC(open(TEST_FILE, O_RDWR));
	int duplicated_fd = TEST_SUCC(dup(fd));

	TEST_SUCC(try_write_lock(fd, 0, 100));
	/* The child closes the duplicate in the file table shared with its parent. */
	pid_t child = TEST_SUCC(
		clone(clone_child_close, clone_stack + sizeof(clone_stack),
		      CLONE_FILES | SIGCHLD, (void *)(intptr_t)duplicated_fd));

	/* Closing any fd for the file releases this table owner's POSIX locks. */
	int status = 0;
	TEST_RES(waitpid(child, &status, 0), _ret == child &&
						     WIFEXITED(status) &&
						     WEXITSTATUS(status) == 0);
	TEST_RES(child_try_write_lock(0, 100), _ret == 0);

	TEST_SUCC(close(fd));
}
END_TEST()

FN_TEST(ofd_owner_lifetime_and_conflicts)
{
	int fd = TEST_SUCC(open(TEST_FILE, O_RDWR));
	int duplicate = TEST_SUCC(dup(fd));
	int other = TEST_SUCC(open(TEST_FILE, O_RDWR));
	struct flock lock = { .l_type = F_WRLCK, .l_whence = SEEK_SET,
			      .l_start = 0, .l_len = 100, .l_pid = 0 };
	TEST_SUCC(fcntl(fd, F_OFD_SETLK, &lock));
	TEST_SUCC(fcntl(duplicate, F_OFD_SETLK, &lock));
	TEST_ERRNO(fcntl(other, F_OFD_SETLK, &lock), EAGAIN);
	TEST_ERRNO(fcntl(fd, F_SETLK, &lock), EAGAIN);
	struct flock query = lock;
	TEST_SUCC(fcntl(other, F_GETLK, &query));
	TEST_RES(query.l_type, _ret == F_WRLCK);
	TEST_RES(query.l_pid, _ret == -1);
	query = lock;
	TEST_SUCC(fcntl(duplicate, F_OFD_GETLK, &query));
	TEST_RES(query.l_type, _ret == F_UNLCK);
	query = lock;
	query.l_type = F_UNLCK;
	TEST_SUCC(fcntl(duplicate, F_OFD_GETLK, &query));
	TEST_RES(query.l_type, _ret == F_WRLCK);
	TEST_RES(query.l_pid, _ret == -1);
	query = lock;
	query.l_type = F_UNLCK;
	TEST_SUCC(fcntl(other, F_OFD_GETLK, &query));
	TEST_RES(query.l_type, _ret == F_UNLCK);
	TEST_ERRNO(fcntl(other, F_GETLK, &query), EINVAL);
	query = lock;
	query.l_pid = 1;
	TEST_ERRNO(fcntl(other, F_OFD_GETLK, &query), EINVAL);
	TEST_ERRNO(fcntl(other, F_OFD_SETLK, &query), EINVAL);
	query.l_start = INT64_MAX;
	query.l_len = 2;
	TEST_ERRNO(fcntl(other, F_OFD_GETLK, &query), EOVERFLOW);
	TEST_ERRNO(fcntl(other, F_OFD_SETLK, &query), EOVERFLOW);
	TEST_ERRNO(fcntl(other, F_OFD_SETLKW, &query), EOVERFLOW);
	int path = CHECK(open(TEST_FILE, O_PATH));
	TEST_ERRNO(fcntl(path, F_OFD_GETLK, NULL), EBADF);
	TEST_ERRNO(fcntl(path, F_OFD_SETLK, NULL), EBADF);
	TEST_ERRNO(fcntl(path, F_OFD_SETLKW, NULL), EBADF);
	TEST_SUCC(close(path));
	TEST_SUCC(close(fd));
	TEST_ERRNO(fcntl(other, F_OFD_SETLK, &lock), EAGAIN);
	TEST_SUCC(close(duplicate));
	TEST_SUCC(fcntl(other, F_OFD_SETLK, &lock));
	TEST_SUCC(close(other));
}
END_TEST()

FN_TEST(ofd_shared_across_fork)
{
	int fd = TEST_SUCC(open(TEST_FILE, O_RDWR));
	int other = TEST_SUCC(open(TEST_FILE, O_RDWR));
	struct flock lock = { .l_type = F_WRLCK, .l_whence = SEEK_SET,
			      .l_start = 0, .l_len = 100, .l_pid = 0 };
	TEST_SUCC(fcntl(fd, F_OFD_SETLK, &lock));
	int ready[2], release[2];
	CHECK(pipe(ready));
	CHECK(pipe(release));
	pid_t child = CHECK(fork());
	if (child == 0) {
		CHECK(close(ready[0]));
		CHECK(close(release[1]));
		CHECK(close(other));
		char byte = 1;
		CHECK(write(ready[1], &byte, 1));
		CHECK(read(release[0], &byte, 1));
		CHECK(close(fd));
		_exit(0);
	}
	CHECK(close(ready[1]));
	CHECK(close(release[0]));
	char byte;
	CHECK(read(ready[0], &byte, 1));
	TEST_SUCC(close(fd));
	TEST_ERRNO(fcntl(other, F_OFD_SETLK, &lock), EAGAIN);
	CHECK(write(release[1], &byte, 1));
	int status;
	TEST_RES(waitpid(child, &status, 0), _ret == child && WIFEXITED(status) && WEXITSTATUS(status) == 0);
	TEST_SUCC(fcntl(other, F_OFD_SETLK, &lock));
	TEST_SUCC(close(other));
	CHECK(close(ready[0]));
	CHECK(close(release[1]));
}
END_TEST()

FN_TEST(ofd_read_write_and_split)
{
	int first = CHECK(open(TEST_FILE, O_RDWR));
	int second = CHECK(open(TEST_FILE, O_RDWR));
	int readonly = CHECK(open(TEST_FILE, O_RDONLY));
	int writeonly = CHECK(open(TEST_FILE, O_WRONLY));
	struct flock lock = { .l_type = F_RDLCK, .l_whence = SEEK_SET, .l_len = 100 };
	TEST_ERRNO(fcntl(writeonly, F_OFD_SETLK, &lock), EBADF);
	TEST_SUCC(fcntl(first, F_OFD_SETLK, &lock));
	TEST_SUCC(fcntl(second, F_OFD_SETLK, &lock));
	lock.l_type = F_WRLCK;
	TEST_ERRNO(fcntl(readonly, F_OFD_SETLK, &lock), EBADF);
	lock.l_pid = 1;
	TEST_ERRNO(fcntl(readonly, F_OFD_SETLK, &lock), EBADF);
	TEST_ERRNO(fcntl(readonly, F_OFD_SETLKW, &lock), EBADF);
	lock.l_pid = 0;
	TEST_ERRNO(fcntl(second, F_OFD_SETLK, &lock), EAGAIN);
	TEST_SUCC(close(first));
	TEST_SUCC(fcntl(second, F_OFD_SETLK, &lock));
	lock.l_type = F_UNLCK;
	lock.l_start = 20;
	lock.l_len = 60;
	TEST_SUCC(fcntl(second, F_OFD_SETLK, &lock));
	lock.l_type = F_WRLCK;
	TEST_SUCC(fcntl(writeonly, F_OFD_SETLK, &lock));
	lock.l_start = 0;
	lock.l_len = 10;
	TEST_ERRNO(fcntl(writeonly, F_OFD_SETLK, &lock), EAGAIN);
	TEST_SUCC(close(readonly));
	TEST_SUCC(close(writeonly));
	TEST_SUCC(close(second));
}
END_TEST()

static int ofd_waiter_count(const struct stat *st)
{
	FILE *file = fopen("/proc/locks", "r");
	if (!file)
		return -1;
	char *line = NULL;
	size_t size = 0;
	int count = 0;
	while (getline(&line, &size, file) >= 0) {
		char kind[32], access[32], mode[32];
		unsigned int id, maj, min;
		unsigned long long ino;
		int owner;
		if (sscanf(line, "%u: -> %31s %31s %31s %d %x:%x:%llu",
			   &id, kind, access, mode, &owner, &maj, &min, &ino) == 8 &&
		    strcmp(kind, "OFDLCK") == 0 && owner == -1 &&
		    maj == major(st->st_dev) && min == minor(st->st_dev) &&
		    ino == st->st_ino)
			count++;
	}
	free(line);
	fclose(file);
	errno = 0;
	return count;
}

static void ignore_signal(int signal_number)
{
	(void)signal_number;
}

static void check_ofd_waiter(int interrupt, int *passed, int *failed)
{
	int __tests_passed = 0, __tests_failed = 0;
	int fd = CHECK(open(TEST_FILE, O_RDWR));
	struct stat st;
	CHECK(fstat(fd, &st));
	struct flock lock = { .l_type = F_WRLCK, .l_whence = SEEK_SET, .l_len = 100 };
	CHECK(fcntl(fd, F_OFD_SETLK, &lock));
	int ready[2];
	CHECK(pipe(ready));
	pid_t child = CHECK(fork());
	if (child == 0) {
		struct sigaction action = { .sa_handler = ignore_signal };
		CHECK(sigaction(SIGUSR1, &action, NULL));
		CHECK(close(fd));
		int other = CHECK(open(TEST_FILE, O_RDWR));
		CHECK(write(ready[1], "x", 1));
		alarm(5);
		errno = 0;
		int result = fcntl(other, F_OFD_SETLKW, &lock);
		_exit(interrupt ? (result == -1 && errno == EINTR ? 0 : 1)
				: (result == 0 ? 0 : 1));
	}
	CHECK(close(ready[1]));
	char byte;
	CHECK(read(ready[0], &byte, 1));
	int count = 0;
	for (int i = 0; i < 10000 && count == 0; i++) {
		count = ofd_waiter_count(&st);
		if (count == 0)
			sched_yield();
	}
	TEST_RES(count, _ret == 1);
	if (interrupt)
		TEST_SUCC(kill(child, SIGUSR1));
	else {
		lock.l_type = F_UNLCK;
		TEST_SUCC(fcntl(fd, F_OFD_SETLK, &lock));
	}
	int status;
	CHECK(waitpid(child, &status, 0));
	TEST_RES(status, WIFEXITED(_ret) && WEXITSTATUS(_ret) == 0);
	TEST_RES(ofd_waiter_count(&st), _ret == 0);
	CHECK(close(ready[0]));
	CHECK(close(fd));
	*passed += __tests_passed;
	*failed += __tests_failed;
}

FN_TEST(ofd_blocked_lock_wakes)
{
	check_ofd_waiter(0, &__tests_passed, &__tests_failed);
}
END_TEST()

FN_TEST(ofd_blocked_lock_interrupts)
{
	check_ofd_waiter(1, &__tests_passed, &__tests_failed);
}
END_TEST()

FN_SETUP(cleanup)
{
	CHECK(unlink(TEST_FILE));
}
END_SETUP()
