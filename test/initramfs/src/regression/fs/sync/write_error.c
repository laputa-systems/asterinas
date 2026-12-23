// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <fcntl.h>
#include <sched.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/test.h"

#define MOUNT_DIR "/tmp/sync_write_error"
#define TEST_FILE MOUNT_DIR "/file"
#define CHUNK_SIZE (1 << 20)
#define NR_CHUNKS 32

static char chunk[CHUNK_SIZE];
static const char *bad_disk;

FN_SETUP(mount_bad_disk)
{
	bad_disk = CHECK_WITH(getenv("TEST_BAD_DISK"), _ret != NULL);
	CHECK_WITH(mkdir(MOUNT_DIR, 0755), _ret == 0 || errno == EEXIST);
	CHECK(unshare(CLONE_NEWNS));
	CHECK(mount(bad_disk, MOUNT_DIR, "ext2", 0, NULL));
	memset(chunk, 'a', sizeof(chunk));
}
END_SETUP()

/*
 * The disk has an ext2 filesystem and one block that rejects writes, 16 MiB
 * from its start. A 32 MiB file in an otherwise empty filesystem covers it.
 */
FN_TEST(fsync_reports_a_write_error_once_per_open_file)
{
	int first = TEST_SUCC(
		open(TEST_FILE, O_CREAT | O_EXCL | O_RDWR, 0600));
	int second = TEST_SUCC(open(TEST_FILE, O_RDWR));

	for (int i = 0; i < NR_CHUNKS; i++) {
		TEST_RES(write(first, chunk, sizeof(chunk)),
			 _ret == CHUNK_SIZE);
	}

	TEST_ERRNO(fsync(first), EIO);
	TEST_SUCC(fsync(first));

	TEST_ERRNO(fsync(second), EIO);
	TEST_SUCC(fsync(second));

	TEST_SUCC(close(first));
	TEST_SUCC(close(second));
}
END_TEST()

FN_TEST(fsync_after_a_reported_error_covers_new_writes)
{
	int fd = TEST_SUCC(open(TEST_FILE, O_RDWR));

	TEST_SUCC(fsync(fd));
	TEST_RES(write(fd, chunk, sizeof(chunk)), _ret == CHUNK_SIZE);
	TEST_SUCC(fsync(fd));

	TEST_SUCC(close(fd));
	TEST_SUCC(unlink(TEST_FILE));
}
END_TEST()

FN_SETUP(unmount_bad_disk)
{
	CHECK(umount(MOUNT_DIR));
	CHECK(rmdir(MOUNT_DIR));
}
END_SETUP()
