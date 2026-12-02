// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"

static int lock_rows(const struct stat *st, const char *kind, pid_t pid)
{
	FILE *locks = fopen("/proc/locks", "r");
	if (!locks)
		return -1;
	char *line = NULL;
	size_t size = 0;
	int count = 0;
	while (getline(&line, &size, locks) >= 0) {
		char type[32], mode[32], access[32];
		unsigned int id, maj, min;
		unsigned long long ino;
		int owner;
		if (sscanf(line, "%u: %31s %31s %31s %d %x:%x:%llu", &id,
			   type, mode, access, &owner, &maj, &min, &ino) == 8 &&
		    maj == major(st->st_dev) && min == minor(st->st_dev) &&
		    ino == st->st_ino && strcmp(type, kind) == 0 && owner == pid)
			count++;
	}
	free(line);
	fclose(locks);
	errno = 0;
	return count;
}

static int fdinfo_lock(int fd, const struct stat *st, const char *kind, pid_t pid)
{
	char path[64];
	snprintf(path, sizeof(path), "/proc/self/fdinfo/%d", fd);
	FILE *info = fopen(path, "r");
	if (!info)
		return -1;
	char *line = NULL;
	size_t size = 0;
	int count = 0;
	while (getline(&line, &size, info) >= 0) {
		char type[32], mode[32], access[32];
		unsigned int id, maj, min;
		unsigned long long ino;
		int owner;
		if (sscanf(line, "lock: %u: %31s %31s %31s %d %x:%x:%llu", &id,
			   type, mode, access, &owner, &maj, &min, &ino) == 8 &&
		    maj == major(st->st_dev) && min == minor(st->st_dev) &&
		    ino == st->st_ino && strcmp(type, kind) == 0 && owner == pid)
			count++;
	}
	free(line);
	fclose(info);
	errno = 0;
	return count;
}

FN_TEST(ofd_lock_listing)
{
	char path[] = "/tmp/proc-ofd-locks-XXXXXX";
	int fd = CHECK(mkstemp(path));
	CHECK(unlink(path));
	int duplicate = CHECK(dup(fd));
	struct stat st;
	CHECK(fstat(fd, &st));
	struct flock lock = { .l_type = F_WRLCK, .l_whence = SEEK_SET };
	TEST_SUCC(fcntl(fd, F_OFD_SETLK, &lock));
	TEST_RES(lock_rows(&st, "OFDLCK", -1), _ret == 1);
	TEST_RES(fdinfo_lock(duplicate, &st, "OFDLCK", -1), _ret == 1);
	TEST_SUCC(close(fd));
	TEST_RES(lock_rows(&st, "OFDLCK", -1), _ret == 1);
	TEST_SUCC(close(duplicate));
	TEST_RES(lock_rows(&st, "OFDLCK", -1), _ret == 0);
}
END_TEST()

FN_TEST(exited_flock_owner)
{
	char path[] = "/tmp/proc-locks-XXXXXX";
	int fd = TEST_SUCC(mkstemp(path));
	int other = TEST_SUCC(open(path, O_RDWR));
	TEST_SUCC(unlink(path));
	struct stat st;
	TEST_SUCC(fstat(fd, &st));
	int duplicate = TEST_SUCC(dup(fd));
	pid_t child = CHECK(fork());
	if (child == 0)
		_exit(flock(fd, LOCK_EX) == 0 ? 0 : 1);
	int status = 0;
	TEST_SUCC(waitpid(child, &status, 0));
	TEST_RES(WIFEXITED(status) && WEXITSTATUS(status) == 0, _ret == 1);
	TEST_RES(lock_rows(&st, "FLOCK", child), _ret == 1);
	TEST_RES(fdinfo_lock(fd, &st, "FLOCK", child), _ret == 1);
	TEST_RES(fdinfo_lock(duplicate, &st, "FLOCK", child), _ret == 1);
	TEST_RES(fdinfo_lock(other, &st, "FLOCK", child), _ret == 0);
	TEST_SUCC(close(fd));
	TEST_RES(lock_rows(&st, "FLOCK", child), _ret == 1);
	TEST_SUCC(close(duplicate));
	TEST_RES(lock_rows(&st, "FLOCK", child), _ret == 0);
	TEST_SUCC(close(other));
}
END_TEST()

FN_TEST(posix_lock_release)
{
	char path[] = "/tmp/proc-locks-XXXXXX";
	int fd = TEST_SUCC(mkstemp(path));
	int other = TEST_SUCC(open(path, O_RDWR));
	TEST_SUCC(unlink(path));
	struct stat st;
	TEST_SUCC(fstat(fd, &st));
	struct flock lock = { .l_type = F_WRLCK, .l_whence = SEEK_SET };
	TEST_SUCC(fcntl(fd, F_SETLK, &lock));
	TEST_RES(lock_rows(&st, "POSIX", getpid()), _ret == 1);
	TEST_RES(fdinfo_lock(fd, &st, "POSIX", getpid()), _ret == 1);
	TEST_RES(fdinfo_lock(other, &st, "POSIX", getpid()), _ret == 0);
	pid_t child = CHECK(fork());
	if (child == 0)
		_exit(fdinfo_lock(fd, &st, "POSIX", getppid()) == 0 ? 0 : 1);
	int status = 0;
	TEST_SUCC(waitpid(child, &status, 0));
	TEST_RES(WIFEXITED(status) && WEXITSTATUS(status) == 0, _ret == 1);
	lock.l_type = F_UNLCK;
	TEST_SUCC(fcntl(fd, F_SETLK, &lock));
	TEST_RES(lock_rows(&st, "POSIX", getpid()), _ret == 0);
	TEST_RES(fdinfo_lock(fd, &st, "POSIX", getpid()), _ret == 0);
	TEST_SUCC(close(fd));
	TEST_SUCC(close(other));
}
END_TEST()

static int waiter_rows(const struct stat *st, const char *kind, pid_t pid)
{
	FILE *locks = fopen("/proc/locks", "r");
	if (!locks)
		return -1;
	char *line = NULL;
	size_t size = 0;
	int count = 0;
	while (getline(&line, &size, locks) >= 0) {
		char type[32], mode[32], access[32];
		unsigned int id, maj, min;
		unsigned long long ino;
		int owner;
		if (sscanf(line, "%u: -> %31s %31s %31s %d %x:%x:%llu", &id,
			   type, mode, access, &owner, &maj, &min, &ino) == 8 &&
		    maj == major(st->st_dev) && min == minor(st->st_dev) &&
		    ino == st->st_ino && strcmp(type, kind) == 0 && owner == pid)
			count++;
	}
	free(line);
	fclose(locks);
	errno = 0;
	return count;
}

static int lock_id(const struct stat *st, const char *kind, pid_t pid, int waiting)
{
	FILE *locks = fopen("/proc/locks", "r");
	if (!locks)
		return -1;
	char *line = NULL;
	size_t size = 0;
	int result = -1;
	while (getline(&line, &size, locks) >= 0) {
		char type[32], mode[32], access[32];
		unsigned int id, maj, min;
		unsigned long long ino;
		int owner;
		const char *format = waiting ? "%u: -> %31s %31s %31s %d %x:%x:%llu" :
					       "%u: %31s %31s %31s %d %x:%x:%llu";
		if (sscanf(line, format, &id, type, mode, access, &owner, &maj, &min, &ino) == 8 &&
		    maj == major(st->st_dev) && min == minor(st->st_dev) && ino == st->st_ino &&
		    strcmp(type, kind) == 0 && owner == pid) {
			result = id;
			break;
		}
	}
	free(line);
	fclose(locks);
	errno = 0;
	return result;
}

static void interrupt(int signo)
{
	(void)signo;
}

static void check_waiter(int use_flock, int cancel, int *passed, int *failed)
{
	int __tests_passed = 0, __tests_failed = 0;
	char path[] = "/tmp/proc-locks-XXXXXX";
	int fd = TEST_SUCC(mkstemp(path));
	struct stat st;
	TEST_SUCC(fstat(fd, &st));
	struct flock lock = { .l_type = F_WRLCK, .l_whence = SEEK_SET };
	if (use_flock)
		TEST_SUCC(flock(fd, LOCK_EX));
	else
		TEST_SUCC(fcntl(fd, F_SETLK, &lock));
	int ready[2], finish[2];
	CHECK(pipe(ready));
	CHECK(pipe(finish));
	pid_t child = CHECK(fork());
	if (child == 0) {
		struct sigaction action = { .sa_handler = interrupt };
		if (sigaction(SIGUSR1, &action, NULL) < 0)
			_exit(2);
		int child_fd = open(path, O_RDWR);
		if (child_fd < 0 || write(ready[1], "x", 1) != 1)
			_exit(3);
		errno = 0;
		int ret = use_flock ? flock(child_fd, LOCK_EX) : fcntl(child_fd, F_SETLKW, &lock);
		if (cancel)
			_exit(ret == -1 && errno == EINTR ? 0 : 4);
		if (ret != 0 || write(ready[1], "a", 1) != 1)
			_exit(4);
		char release;
		_exit(read(finish[0], &release, 1) == 1 ? 0 : 5);
	}
	TEST_SUCC(close(ready[1]));
	char byte;
	TEST_RES(read(ready[0], &byte, 1), _ret == 1);
	const char *kind = use_flock ? "FLOCK" : "POSIX";
	int count = 0;
	for (int i = 0; i < 400 && count == 0; i++) {
		count = waiter_rows(&st, kind, child);
		if (count == 0)
			usleep(5000);
	}
	TEST_RES(count, _ret == 1);
	int holder_id = TEST_SUCC(lock_id(&st, kind, getpid(), 0));
	TEST_RES(lock_id(&st, kind, child, 1), _ret == holder_id);
	if (cancel) {
		TEST_SUCC(kill(child, SIGUSR1));
	} else {
		if (use_flock)
			TEST_SUCC(flock(fd, LOCK_UN));
		else {
			lock.l_type = F_UNLCK;
			TEST_SUCC(fcntl(fd, F_SETLK, &lock));
		}
		TEST_RES(read(ready[0], &byte, 1), _ret == 1 && byte == 'a');
		TEST_RES(waiter_rows(&st, kind, child), _ret == 0);
		TEST_RES(lock_rows(&st, kind, child), _ret == 1);
		TEST_RES(write(finish[1], "x", 1), _ret == 1);
	}
	int status = 0;
	TEST_SUCC(waitpid(child, &status, 0));
	TEST_RES(WIFEXITED(status) && WEXITSTATUS(status) == 0, _ret == 1);
	TEST_RES(waiter_rows(&st, kind, child), _ret == 0);
	TEST_RES(lock_rows(&st, kind, getpid()), _ret == cancel);
	TEST_RES(lock_rows(&st, kind, child), _ret == 0);
	TEST_SUCC(close(finish[0]));
	TEST_SUCC(close(finish[1]));
	TEST_SUCC(close(ready[0]));
	TEST_SUCC(close(fd));
	TEST_SUCC(unlink(path));
	*passed += __tests_passed;
	*failed += __tests_failed;
}

FN_TEST(flock_waiter_interrupted)
{
	check_waiter(1, 1, &__tests_passed, &__tests_failed);
}
END_TEST()

FN_TEST(posix_waiter_interrupted)
{
	check_waiter(0, 1, &__tests_passed, &__tests_failed);
}
END_TEST()

FN_TEST(flock_waiter_acquires_on_unlock)
{
	check_waiter(1, 0, &__tests_passed, &__tests_failed);
}
END_TEST()

FN_TEST(posix_waiter_acquires_on_unlock)
{
	check_waiter(0, 0, &__tests_passed, &__tests_failed);
}
END_TEST()

FN_TEST(posix_fdinfo_range_merge)
{
	char path[] = "/tmp/proc-locks-XXXXXX";
	int first = TEST_SUCC(mkstemp(path));
	int second = TEST_SUCC(open(path, O_RDWR));
	TEST_SUCC(unlink(path));
	struct stat st;
	TEST_SUCC(fstat(first, &st));
	struct flock lock = { .l_type = F_WRLCK, .l_whence = SEEK_SET, .l_len = 10 };
	TEST_SUCC(fcntl(first, F_SETLK, &lock));
	lock.l_start = 20;
	TEST_SUCC(fcntl(second, F_SETLK, &lock));
	TEST_RES(fdinfo_lock(first, &st, "POSIX", getpid()), _ret == 1);
	TEST_RES(fdinfo_lock(second, &st, "POSIX", getpid()), _ret == 1);
	lock.l_start = 10;
	TEST_SUCC(fcntl(second, F_SETLK, &lock));
	TEST_RES(lock_rows(&st, "POSIX", getpid()), _ret == 1);
	TEST_RES(fdinfo_lock(first, &st, "POSIX", getpid()), _ret == 1);
	TEST_RES(fdinfo_lock(second, &st, "POSIX", getpid()), _ret == 0);
	TEST_SUCC(close(second));
	TEST_RES(fdinfo_lock(first, &st, "POSIX", getpid()), _ret == 0);
	TEST_SUCC(close(first));
}
END_TEST()

FN_TEST(multiple_flock_waiters_cancel)
{
	enum { WAITERS = 8 };
	char path[] = "/tmp/proc-locks-XXXXXX";
	int fd = TEST_SUCC(mkstemp(path));
	struct stat st;
	TEST_SUCC(fstat(fd, &st));
	TEST_SUCC(flock(fd, LOCK_EX));
	int ready[2];
	CHECK(pipe(ready));
	pid_t children[WAITERS];
	for (int i = 0; i < WAITERS; i++) {
		children[i] = CHECK(fork());
		if (children[i] == 0) {
			struct sigaction action = { .sa_handler = interrupt };
			if (sigaction(SIGUSR1, &action, NULL) < 0)
				_exit(2);
			int child_fd = open(path, O_RDWR);
			if (child_fd < 0 || write(ready[1], "x", 1) != 1)
				_exit(3);
			errno = 0;
			_exit(flock(child_fd, LOCK_EX) == -1 && errno == EINTR ? 0 : 4);
		}
	}
	TEST_SUCC(close(ready[1]));
	for (int i = 0; i < WAITERS; i++) {
		char byte;
		TEST_RES(read(ready[0], &byte, 1), _ret == 1);
	}
	int visible = 0;
	for (int retry = 0; retry < 400; retry++) {
		visible = 0;
		for (int i = 0; i < WAITERS; i++)
			visible += waiter_rows(&st, "FLOCK", children[i]) == 1;
		if (visible == WAITERS)
			break;
		usleep(5000);
	}
	TEST_RES(visible, _ret == WAITERS);
	for (int i = 0; i < WAITERS; i++)
		TEST_SUCC(kill(children[i], visible == WAITERS ? SIGUSR1 : SIGKILL));
	for (int i = 0; i < WAITERS; i++) {
		int status = 0;
		TEST_SUCC(waitpid(children[i], &status, 0));
		TEST_RES(WIFEXITED(status) && WEXITSTATUS(status) == 0, _ret == 1);
		TEST_RES(waiter_rows(&st, "FLOCK", children[i]), _ret == 0);
	}
	TEST_RES(lock_rows(&st, "FLOCK", getpid()), _ret == 1);
	TEST_SUCC(close(ready[0]));
	TEST_SUCC(close(fd));
	TEST_SUCC(unlink(path));
}
END_TEST()
