// SPDX-License-Identifier: MPL-2.0

#include <sys/mman.h>
#include <sys/stat.h>
#include <fcntl.h>
#include <stdlib.h>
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
