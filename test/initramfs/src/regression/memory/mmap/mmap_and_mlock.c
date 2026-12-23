// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../../common/test.h"

#define PAGE_SIZE 4096

static long locked_kb(void)
{
	FILE *file = fopen("/proc/self/status", "r");
	if (!file)
		return -1;
	char line[256];
	long value = -1;
	while (fgets(line, sizeof(line), file)) {
		if (sscanf(line, "VmLck: %ld kB", &value) == 1)
			break;
	}
	fclose(file);
	return value;
}

FN_SETUP(memlock_limit)
{
	struct rlimit limit = { 2 * PAGE_SIZE, 2 * PAGE_SIZE };
	CHECK(setrlimit(RLIMIT_MEMLOCK, &limit));
	if (geteuid() == 0)
		CHECK(setuid(1000));
}
END_SETUP()

FN_TEST(lock_ranges)
{
	char *addr = CHECK_WITH(mmap(NULL, 3 * PAGE_SIZE, PROT_READ | PROT_WRITE,
				     MAP_PRIVATE | MAP_ANONYMOUS, -1, 0),
			       _ret != MAP_FAILED);
	TEST_RES(locked_kb(), _ret == 0);
	TEST_SUCC(mlock(addr, 0));
	TEST_RES(locked_kb(), _ret == 0);
	TEST_SUCC(mlock(addr + 1, 0));
	TEST_RES(locked_kb(), _ret == 4);
	TEST_SUCC(mlock(addr, PAGE_SIZE));
	TEST_RES(locked_kb(), _ret == 4);
	TEST_SUCC(mlock(addr + PAGE_SIZE, PAGE_SIZE));
	TEST_RES(locked_kb(), _ret == 8);
	TEST_ERRNO(mlock(addr + 2 * PAGE_SIZE, PAGE_SIZE), ENOMEM);
	TEST_SUCC(munlock(addr + 1, 0));
	TEST_RES(locked_kb(), _ret == 4);
	TEST_SUCC(munlock(addr + PAGE_SIZE, PAGE_SIZE));
	TEST_RES(locked_kb(), _ret == 0);
	TEST_SUCC(munmap(addr, 3 * PAGE_SIZE));
}
END_TEST()

FN_TEST(inaccessible_and_hole)
{
	char *addr = CHECK_WITH(mmap(NULL, 3 * PAGE_SIZE, PROT_READ | PROT_WRITE,
				     MAP_PRIVATE | MAP_ANONYMOUS, -1, 0),
			       _ret != MAP_FAILED);
	CHECK(mprotect(addr, PAGE_SIZE, PROT_NONE));
	TEST_ERRNO(mlock(addr, PAGE_SIZE), ENOMEM);
	TEST_RES(locked_kb(), _ret == 4);
	TEST_SUCC(munlock(addr, PAGE_SIZE));
	CHECK(mprotect(addr, PAGE_SIZE, PROT_READ | PROT_WRITE));
	CHECK(munmap(addr + PAGE_SIZE, PAGE_SIZE));
	TEST_ERRNO(mlock(addr, 2 * PAGE_SIZE), ENOMEM);
	TEST_RES(locked_kb(), _ret == 4);
	TEST_ERRNO(munlock(addr, 2 * PAGE_SIZE), ENOMEM);
	TEST_RES(locked_kb(), _ret == 0);
	TEST_SUCC(munmap(addr, PAGE_SIZE));
	TEST_SUCC(munmap(addr + 2 * PAGE_SIZE, PAGE_SIZE));
}
END_TEST()

FN_TEST(remap_and_fork)
{
	char *addr = CHECK_WITH(mmap(NULL, 3 * PAGE_SIZE, PROT_READ | PROT_WRITE,
				     MAP_PRIVATE | MAP_ANONYMOUS, -1, 0),
			       _ret != MAP_FAILED);
	CHECK(munmap(addr + PAGE_SIZE, 2 * PAGE_SIZE));
	CHECK(mlock(addr, PAGE_SIZE));
	pid_t child = CHECK(fork());
	if (child == 0)
		_exit(locked_kb() == 0 ? 0 : 1);
	int status;
	CHECK(waitpid(child, &status, 0));
	TEST_RES(status, WIFEXITED(_ret) && WEXITSTATUS(_ret) == 0);
	TEST_RES(mremap(addr, PAGE_SIZE, 2 * PAGE_SIZE, 0), _ret == addr);
	TEST_RES(locked_kb(), _ret == 8);
	TEST_ERRNO(mremap(addr, 2 * PAGE_SIZE, 3 * PAGE_SIZE, 0), EAGAIN);
	TEST_RES(locked_kb(), _ret == 8);
	TEST_ERRNO(mremap(addr, 2 * PAGE_SIZE, 1UL << 47, 0), EINVAL);
	TEST_RES(locked_kb(), _ret == 8);
	TEST_SUCC(munmap(addr, 2 * PAGE_SIZE));
	TEST_RES(locked_kb(), _ret == 0);
}
END_TEST()

FN_TEST(partial_mapping_remap)
{
	char *addr = CHECK_WITH(mmap(NULL, 4 * PAGE_SIZE, PROT_READ | PROT_WRITE,
				     MAP_PRIVATE | MAP_ANONYMOUS, -1, 0),
			       _ret != MAP_FAILED);
	CHECK(munmap(addr + 3 * PAGE_SIZE, PAGE_SIZE));
	CHECK(mlock(addr + PAGE_SIZE, PAGE_SIZE));
	TEST_RES(locked_kb(), _ret == 4);
	TEST_ERRNO(mremap(addr + PAGE_SIZE, PAGE_SIZE, 2 * PAGE_SIZE, 0), ENOMEM);
	TEST_RES(mremap(addr + PAGE_SIZE, PAGE_SIZE, PAGE_SIZE,
			MREMAP_MAYMOVE | MREMAP_FIXED, addr + 3 * PAGE_SIZE),
		 _ret == addr + 3 * PAGE_SIZE);
	TEST_RES(locked_kb(), _ret == 4);
	TEST_SUCC(munlock(addr + 3 * PAGE_SIZE, PAGE_SIZE));
	TEST_SUCC(munmap(addr, PAGE_SIZE));
	TEST_SUCC(munmap(addr + 2 * PAGE_SIZE, 2 * PAGE_SIZE));
}
END_TEST()

FN_TEST(remap_inaccessible_locked_memory)
{
	char *addr = CHECK_WITH(mmap(NULL, 2 * PAGE_SIZE, PROT_NONE,
				     MAP_PRIVATE | MAP_ANONYMOUS, -1, 0),
			       _ret != MAP_FAILED);
	CHECK(munmap(addr + PAGE_SIZE, PAGE_SIZE));
	TEST_ERRNO(mlock(addr, PAGE_SIZE), ENOMEM);
	TEST_RES(locked_kb(), _ret == 4);
	TEST_RES(mremap(addr, PAGE_SIZE, 2 * PAGE_SIZE, 0), _ret == addr);
	TEST_RES(locked_kb(), _ret == 8);
	TEST_SUCC(munmap(addr, 2 * PAGE_SIZE));
	TEST_RES(locked_kb(), _ret == 0);
}
END_TEST()

FN_TEST(fixed_remap_lock_limit)
{
	char *addr = CHECK_WITH(mmap(NULL, 4 * PAGE_SIZE, PROT_READ | PROT_WRITE,
				     MAP_PRIVATE | MAP_ANONYMOUS, -1, 0),
			       _ret != MAP_FAILED);
	CHECK(mlock(addr, PAGE_SIZE));
	CHECK(mlock(addr + 2 * PAGE_SIZE, PAGE_SIZE));
	TEST_ERRNO(mremap(addr, PAGE_SIZE, 2 * PAGE_SIZE,
			  MREMAP_MAYMOVE | MREMAP_FIXED, addr + 2 * PAGE_SIZE),
		   EAGAIN);
	TEST_RES(locked_kb(), _ret == 8);
	TEST_SUCC(munmap(addr, 4 * PAGE_SIZE));
	TEST_RES(locked_kb(), _ret == 0);
}
END_TEST()
