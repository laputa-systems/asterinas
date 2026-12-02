// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <fcntl.h>
#include <sched.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include "../../common/test.h"

FN_TEST(anonymous_residency_and_errors)
{
	size_t page = (size_t)sysconf(_SC_PAGESIZE);
	char *p = TEST_RES(mmap(NULL, page * 2, PROT_READ | PROT_WRITE,
				MAP_PRIVATE | MAP_ANONYMOUS, -1, 0), _ret != MAP_FAILED);
	char vec[2] = { 9, 9 };
	TEST_SUCC(mincore(p, 0, (void *)vec));
	TEST_SUCC(mincore(p, page * 2, (void *)vec));
	TEST_RES(vec[0] & 1, _ret == 0);
	TEST_RES(vec[1] & 1, _ret == 0);
	p[0] = 1;
	TEST_SUCC(mincore(p, 1, (void *)vec));
	TEST_RES(vec[0] & 1, _ret == 1);
	TEST_ERRNO(mincore(p + 1, page, (void *)vec), EINVAL);
	TEST_ERRNO(mincore(p, page, NULL), EFAULT);
	TEST_SUCC(munmap(p + page, page));
	TEST_ERRNO(mincore(p, page * 2, (void *)vec), ENOMEM);
	TEST_SUCC(munmap(p, page));
}
END_TEST()

static int write_map(const char *path, const char *text)
{
	int fd = open(path, O_WRONLY | O_CLOEXEC);
	if (fd < 0)
		return -1;
	size_t len = strlen(text);
	int result = write(fd, text, len) == (ssize_t)len ? 0 : -1;
	if (close(fd) != 0)
		return -1;
	return result;
}

FN_TEST(unmapped_owner_explicit_write_access)
{
	size_t page = (size_t)sysconf(_SC_PAGESIZE);
	char name[] = "/tmp/mincore-userns-XXXXXX";
	int fd = TEST_SUCC(mkstemp(name));
	TEST_SUCC(fchown(fd, 12345, 12345));
	TEST_SUCC(fchmod(fd, 0666));
	TEST_SUCC(ftruncate(fd, page));
	char *p = TEST_RES(mmap(NULL, page, PROT_READ, MAP_SHARED, fd, 0),
			   _ret != MAP_FAILED);
	pid_t child = TEST_SUCC(fork());
	if (child == 0) {
		if (unshare(CLONE_NEWUSER) ||
		    write_map("/proc/self/uid_map", "0 0 1\n") ||
		    write_map("/proc/self/setgroups", "deny\n") ||
		    write_map("/proc/self/gid_map", "0 0 1\n"))
			_exit(2);
		int writable = open(name, O_WRONLY | O_CLOEXEC);
		if (writable < 0 || close(writable) != 0)
			_exit(3);
		unsigned char resident = 1;
		if (mincore(p, page, &resident) != 0 || (resident & 1) != 0)
			_exit(4);
		_exit(0);
	}
	int status;
	TEST_RES(waitpid(child, &status, 0), _ret == child);
	TEST_RES(WIFEXITED(status) && WEXITSTATUS(status) == 0, _ret);
	TEST_SUCC(munmap(p, page));
	TEST_SUCC(close(fd));
	TEST_SUCC(unlink(name));
}
END_TEST()

FN_TEST(file_cache_residency)
{
	size_t page = (size_t)sysconf(_SC_PAGESIZE);
	char name[] = "/tmp/mincore-XXXXXX";
	int fd = TEST_SUCC(mkstemp(name));
	TEST_SUCC(unlink(name));
	TEST_SUCC(ftruncate(fd, page * 2));
	TEST_RES(pwrite(fd, "x", 1, page), _ret == 1);
	char *p = TEST_RES(mmap(NULL, page * 2, PROT_READ, MAP_SHARED, fd, 0),
			   _ret != MAP_FAILED);
	char vec[2];
	TEST_SUCC(mincore(p, page * 2, (void *)vec));
	TEST_RES(vec[1] & 1, _ret == 1);
	TEST_SUCC(fchmod(fd, 0));
	TEST_SUCC(mincore(p + page, page, (void *)vec));
	TEST_RES(vec[0] & 1, _ret == 1);
	TEST_SUCC(munmap(p, page * 2));
	TEST_SUCC(close(fd));
}
END_TEST()
