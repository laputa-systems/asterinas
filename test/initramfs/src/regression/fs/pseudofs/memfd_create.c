// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <fcntl.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

#include "../../common/test.h"

FN_TEST(name_too_long)
{
	char name[251];
	int fd;

	memset(name, 'X', sizeof(name));

	name[250] = '\0';
	TEST_ERRNO(memfd_create(name, MFD_CLOEXEC), EINVAL);

	name[249] = '\0';
	fd = TEST_SUCC(memfd_create(name, MFD_CLOEXEC));
	TEST_SUCC(close(fd));
}
END_TEST()

FN_TEST(keymap_seals)
{
	const char keymap[] = "keymap";
	const int seals = F_SEAL_SEAL | F_SEAL_SHRINK | F_SEAL_GROW |
			  F_SEAL_FUTURE_WRITE;
	int fd = TEST_SUCC(memfd_create("tinyland-keymap", MFD_CLOEXEC | MFD_ALLOW_SEALING));

	TEST_RES(write(fd, keymap, sizeof(keymap)), _ret == sizeof(keymap));
	TEST_SUCC(fcntl(fd, F_ADD_SEALS, seals));
	TEST_RES(fcntl(fd, F_GET_SEALS), _ret == seals);
	TEST_ERRNO(fcntl(fd, F_ADD_SEALS, F_SEAL_WRITE), EPERM);
	TEST_ERRNO(pwrite(fd, "x", 1, 0), EPERM);
	TEST_ERRNO(ftruncate(fd, sizeof(keymap) - 1), EPERM);
	TEST_ERRNO(ftruncate(fd, sizeof(keymap) + 1), EPERM);
	TEST_ERRNO(mmap(NULL, sizeof(keymap), PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0), EPERM);
	void *mapping = TEST_RES(mmap(NULL, sizeof(keymap), PROT_READ, MAP_SHARED, fd, 0),
				_ret != MAP_FAILED);
	if (mapping != MAP_FAILED) {
		TEST_RES(memcmp(mapping, keymap, sizeof(keymap)), _ret == 0);
		TEST_SUCC(munmap(mapping, sizeof(keymap)));
	}
	TEST_SUCC(close(fd));
}
END_TEST()
