// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#define BASE_DIR "/ovl_rename"

#include <linux/openat2.h>
#include <stdio.h>
#include <sys/syscall.h>

#include "ovl_common.h"

#define DIR_NAME "dir"
#define OUTSIDE_DIR BASE_DIR "/outside"

FN_SETUP(init)
{
	create_overlay_dirs();
	write_file(LOWER_DIR "/lower", "lower-data");
	write_file(LOWER_DIR "/opened", "opened-data");
	write_file(UPPER_DIR "/upper", "upper-data");
	create_dir(LOWER_DIR "/" DIR_NAME);
	create_dir(OUTSIDE_DIR);
	mount_overlay();
}
END_SETUP()

FN_TEST(rename_upper_file)
{
	TEST_SUCC(rename(MERGED_DIR "/upper", MERGED_DIR "/upper_renamed"));
	TEST_ERRNO(access(MERGED_DIR "/upper", F_OK), ENOENT);
	TEST_SUCC(access(MERGED_DIR "/upper_renamed", F_OK));
	TEST_SUCC(access(UPPER_DIR "/upper_renamed", F_OK));
}
END_TEST()

FN_TEST(rename_lower_file_into_lower_dir)
{
	char data[16] = { 0 };

	TEST_SUCC(rename(MERGED_DIR "/lower", MERGED_DIR "/" DIR_NAME "/moved"));
	TEST_ERRNO(access(MERGED_DIR "/lower", F_OK), ENOENT);

	int fd = TEST_SUCC(open(MERGED_DIR "/" DIR_NAME "/moved", O_RDONLY));
	TEST_RES(read(fd, data, sizeof(data)),
		 _ret == 10 && memcmp(data, "lower-data", 10) == 0);
	TEST_SUCC(close(fd));
	TEST_SUCC(access(LOWER_DIR "/lower", F_OK));
}
END_TEST()

FN_TEST(openat2_copies_up)
{
	struct open_how how = {
		.flags = O_WRONLY,
		.resolve = RESOLVE_BENEATH,
	};
	int dir_fd = TEST_SUCC(open(MERGED_DIR, O_RDONLY | O_DIRECTORY));
	int fd = TEST_SUCC(
		syscall(SYS_openat2, dir_fd, "opened", &how, sizeof(how)));

	TEST_RES(write(fd, "OPENED", 6), _ret == 6);
	TEST_SUCC(close(fd));
	TEST_SUCC(close(dir_fd));
	TEST_SUCC(access(UPPER_DIR "/opened", F_OK));
}
END_TEST()

FN_TEST(rename_outside_overlay)
{
	TEST_SUCC(rename(OUTSIDE_DIR, OUTSIDE_DIR "_renamed"));
	TEST_SUCC(rename(OUTSIDE_DIR "_renamed", OUTSIDE_DIR));
}
END_TEST()

FN_SETUP(cleanup)
{
	CHECK(umount(MERGED_DIR));
	CHECK(unlink(UPPER_DIR "/" DIR_NAME "/moved"));
	CHECK(rmdir(UPPER_DIR "/" DIR_NAME));
	CHECK(unlink(UPPER_DIR "/lower"));
	CHECK(unlink(UPPER_DIR "/opened"));
	CHECK(unlink(UPPER_DIR "/upper_renamed"));
	CHECK(unlink(LOWER_DIR "/lower"));
	CHECK(unlink(LOWER_DIR "/opened"));
	CHECK(rmdir(LOWER_DIR "/" DIR_NAME));
	CHECK(rmdir(OUTSIDE_DIR));
	remove_overlay_dirs();
	CHECK(rmdir(LOWER_DIR));
	CHECK(rmdir(BASE_DIR));
}
END_SETUP()
