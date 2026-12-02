// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <fcntl.h>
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

static int fdinfo_flock(int fd, const struct stat *st, pid_t pid)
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
		    ino == st->st_ino && strcmp(type, "FLOCK") == 0 && owner == pid)
			count++;
	}
	free(line);
	fclose(info);
	errno = 0;
	return count;
}

FN_TEST(exited_flock_owner)
{
	char path[] = "/tmp/proc-locks-XXXXXX";
	int fd = TEST_SUCC(mkstemp(path));
	int other = TEST_SUCC(open(path, O_RDWR));
	TEST_SUCC(unlink(path));
	struct stat st;
	TEST_SUCC(fstat(fd, &st));
	int duplicate = TEST_SUCC(dup(fd));
	pid_t child = TEST_SUCC(fork());
	if (child == 0)
		_exit(flock(fd, LOCK_EX) == 0 ? 0 : 1);
	int status = 0;
	TEST_SUCC(waitpid(child, &status, 0));
	TEST_RES(WIFEXITED(status) && WEXITSTATUS(status) == 0, _ret == 1);
	TEST_RES(lock_rows(&st, "FLOCK", child), _ret == 1);
	TEST_RES(fdinfo_flock(fd, &st, child), _ret == 1);
	TEST_RES(fdinfo_flock(duplicate, &st, child), _ret == 1);
	TEST_RES(fdinfo_flock(other, &st, child), _ret == 0);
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
	TEST_SUCC(unlink(path));
	struct stat st;
	TEST_SUCC(fstat(fd, &st));
	struct flock lock = { .l_type = F_WRLCK, .l_whence = SEEK_SET };
	TEST_SUCC(fcntl(fd, F_SETLK, &lock));
	TEST_RES(lock_rows(&st, "POSIX", getpid()), _ret == 1);
	lock.l_type = F_UNLCK;
	TEST_SUCC(fcntl(fd, F_SETLK, &lock));
	TEST_RES(lock_rows(&st, "POSIX", getpid()), _ret == 0);
	TEST_SUCC(close(fd));
}
END_TEST()
