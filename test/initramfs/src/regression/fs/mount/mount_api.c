// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <linux/stat.h>
#include <sched.h>
#include <sys/mount.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#include "../../common/test.h"

static void ensure_dir(const char *path)
{
	CHECK_WITH(mkdir(path, 0755), _ret == 0 || errno == EEXIST);
}

static int create_detached_tmpfs(void)
{
	int fs_fd = CHECK(syscall(SYS_fsopen, "tmpfs", 0));
	CHECK(syscall(SYS_fsconfig, fs_fd, FSCONFIG_CMD_CREATE, NULL, NULL, 0));
	int mount_fd = CHECK(syscall(SYS_fsmount, fs_fd, 0, 0));
	CHECK(close(fs_fd));
	return mount_fd;
}

FN_TEST(fsopen_invalid_fsname)
{
	TEST_ERRNO(syscall(SYS_fsopen, "invalid_fs_name", 0), ENODEV);
	TEST_ERRNO(syscall(SYS_fsopen, "", 0), ENODEV);
}
END_TEST()

FN_TEST(fsopen_null_fsname)
{
	TEST_ERRNO(syscall(SYS_fsopen, NULL, 0), EFAULT);
}
END_TEST()

FN_TEST(fsopen_tmpfs)
{
	int fd = TEST_SUCC(syscall(SYS_fsopen, "tmpfs", 0));
	TEST_SUCC(close(fd));
}
END_TEST()

FN_TEST(fsopen_cloexec)
{
	int fd = TEST_SUCC(syscall(SYS_fsopen, "tmpfs", FSOPEN_CLOEXEC));
	TEST_SUCC(close(fd));
}
END_TEST()

FN_TEST(fsconfig_and_fsmount)
{
	int fs_fd = TEST_SUCC(syscall(SYS_fsopen, "tmpfs", 0));
	TEST_SUCC(syscall(SYS_fsconfig, fs_fd, FSCONFIG_SET_STRING, "source",
			  "test_source", 0));
	TEST_SUCC(syscall(SYS_fsconfig, fs_fd, FSCONFIG_CMD_CREATE, NULL, NULL,
			  0));
	int mount_fd =
		TEST_SUCC(syscall(SYS_fsmount, fs_fd, FSMOUNT_CLOEXEC, 0));
	TEST_RES(fcntl(mount_fd, F_GETFL), _ret == O_PATH);
	TEST_SUCC(close(mount_fd));
	TEST_SUCC(close(fs_fd));
}
END_TEST()

FN_TEST(fsmount_fdinfo_matches_statx)
{
	int fs_fd = TEST_SUCC(syscall(SYS_fsopen, "tmpfs", 0));
	TEST_SUCC(syscall(SYS_fsconfig, fs_fd, FSCONFIG_CMD_CREATE, NULL, NULL,
			  0));
	int mount_fd = TEST_SUCC(syscall(SYS_fsmount, fs_fd, 0, 0));
	TEST_SUCC(close(fs_fd));

	struct statx stx = { 0 };
	TEST_SUCC(statx(mount_fd, "", AT_EMPTY_PATH, STATX_INO | STATX_MNT_ID,
			&stx));
	TEST_RES(stx.stx_mask & (STATX_INO | STATX_MNT_ID),
		 _ret == (STATX_INO | STATX_MNT_ID));

	char path[64];
	TEST_RES(snprintf(path, sizeof(path), "/proc/self/fdinfo/%d", mount_fd),
		 _ret > 0 && _ret < sizeof(path));
	FILE *info = TEST_RES(fopen(path, "r"), _ret != NULL);

	unsigned long long mnt_id = 0, ino = 0;
	TEST_RES(fscanf(info,
			"pos:\t%*u\nflags:\t%*o\nmnt_id:\t%llu\nino:\t%llu",
			&mnt_id, &ino),
		 _ret == 2);
	TEST_RES(mnt_id, _ret == stx.stx_mnt_id);
	TEST_RES(ino, _ret == stx.stx_ino);
	TEST_SUCC(fclose(info));

	TEST_SUCC(close(mount_fd));
}
END_TEST()

FN_TEST(fsconfig_reconfigures_after_fsmount)
{
	int fs_fd = TEST_SUCC(syscall(SYS_fsopen, "tmpfs", FSOPEN_CLOEXEC));

	TEST_ERRNO(syscall(SYS_fsconfig, fs_fd, FSCONFIG_CMD_RECONFIGURE, NULL,
			   NULL, 0),
		   EBUSY);
	TEST_SUCC(syscall(SYS_fsconfig, fs_fd, FSCONFIG_SET_STRING, "nr_inodes",
			  "1024", 0));
	TEST_SUCC(syscall(SYS_fsconfig, fs_fd, FSCONFIG_CMD_CREATE, NULL, NULL,
			  0));
	TEST_ERRNO(syscall(SYS_fsconfig, fs_fd, FSCONFIG_SET_STRING, "size",
			   "1048576", 0),
		   EBUSY);

	int mount_fd =
		TEST_SUCC(syscall(SYS_fsmount, fs_fd, FSMOUNT_CLOEXEC, 0));
	TEST_ERRNO(syscall(SYS_fsmount, fs_fd, FSMOUNT_CLOEXEC, 0), EBUSY);

	TEST_SUCC(syscall(SYS_fsconfig, fs_fd, FSCONFIG_SET_STRING, "size",
			  "1048576", 0));
	TEST_SUCC(syscall(SYS_fsconfig, fs_fd, FSCONFIG_CMD_RECONFIGURE, NULL,
			  NULL, 0));
	TEST_SUCC(
		syscall(SYS_fsconfig, fs_fd, FSCONFIG_SET_FLAG, "ro", NULL, 0));
	TEST_SUCC(syscall(SYS_fsconfig, fs_fd, FSCONFIG_CMD_RECONFIGURE, NULL,
			  NULL, 0));

	TEST_SUCC(close(mount_fd));
	TEST_SUCC(close(fs_fd));
}
END_TEST()

FN_TEST(fsconfig_rejects_operations_after_creation_failure)
{
	int fs_fd = TEST_SUCC(syscall(SYS_fsopen, "ext2", FSOPEN_CLOEXEC));

	TEST_ERRNO(syscall(SYS_fsconfig, fs_fd, FSCONFIG_CMD_CREATE, NULL, NULL,
			   0),
		   EINVAL);
	TEST_ERRNO(syscall(SYS_fsconfig, fs_fd, FSCONFIG_SET_FLAG, "ro", NULL,
			   0),
		   EBUSY);

	TEST_SUCC(close(fs_fd));
}
END_TEST()

FN_TEST(move_mount_flags_zero_nonempty_from_path)
{
	const char *src = "/tmp/move_mount_flags_zero_src";
	const char *dst = "/tmp/move_mount_flags_zero_dst";

	TEST_SUCC(unshare(CLONE_NEWNS));
	ensure_dir(src);
	ensure_dir(dst);
	TEST_SUCC(mount("tmpfs", src, "tmpfs", 0, NULL));

	TEST_SUCC(syscall(SYS_move_mount, AT_FDCWD, src, AT_FDCWD, dst, 0));

	TEST_SUCC(umount(dst));
	TEST_SUCC(rmdir(src));
	TEST_SUCC(rmdir(dst));
}
END_TEST()

FN_TEST(move_mount_flags_zero_empty_from_path)
{
	const char *dst = "/tmp/move_mount_empty_without_flag_dst";

	TEST_SUCC(unshare(CLONE_NEWNS));
	ensure_dir(dst);
	int mount_fd = create_detached_tmpfs();

	TEST_ERRNO(syscall(SYS_move_mount, mount_fd, "", AT_FDCWD, dst, 0),
		   ENOENT);

	TEST_SUCC(close(mount_fd));
	TEST_SUCC(rmdir(dst));
}
END_TEST()

FN_TEST(move_mount_empty_path_detached_mount)
{
	const char *dst = "/tmp/move_mount_empty_detached_dst";

	TEST_SUCC(unshare(CLONE_NEWNS));
	ensure_dir(dst);
	int mount_fd = create_detached_tmpfs();

	TEST_SUCC(syscall(SYS_move_mount, mount_fd, "", AT_FDCWD, dst,
			  MOVE_MOUNT_F_EMPTY_PATH));

	TEST_SUCC(close(mount_fd));
	TEST_SUCC(umount(dst));
	TEST_SUCC(rmdir(dst));
}
END_TEST()

FN_TEST(move_mount_empty_path_nonempty_from_path)
{
	const char *src = "/tmp/move_mount_empty_flag_src";
	const char *dst = "/tmp/move_mount_empty_flag_dst";

	TEST_SUCC(unshare(CLONE_NEWNS));
	ensure_dir(src);
	ensure_dir(dst);
	TEST_SUCC(mount("tmpfs", src, "tmpfs", 0, NULL));

	TEST_SUCC(syscall(SYS_move_mount, AT_FDCWD, src, AT_FDCWD, dst,
			  MOVE_MOUNT_F_EMPTY_PATH));

	TEST_SUCC(umount(dst));
	TEST_SUCC(rmdir(src));
	TEST_SUCC(rmdir(dst));
}
END_TEST()

FN_TEST(open_tree_clone_can_be_used_and_published)
{
	const char *src = "/tmp/open_tree_clone_src";
	const char *dst = "/tmp/open_tree_clone_dst";
	const char *name = "/tmp/open_tree_clone_src/marker";

	TEST_SUCC(unshare(CLONE_NEWNS));
	TEST_SUCC(mount(NULL, "/", NULL, MS_REC | MS_PRIVATE, NULL));
	ensure_dir(src);
	ensure_dir(dst);
	TEST_SUCC(mount("tmpfs", src, "tmpfs", 0, NULL));
	int marker = TEST_SUCC(open(name, O_CREAT | O_RDWR, 0600));
	TEST_RES(write(marker, "x", 1), _ret == 1);
	TEST_SUCC(close(marker));

	int tree = TEST_SUCC(syscall(SYS_open_tree, AT_FDCWD, src,
				     OPEN_TREE_CLONE | OPEN_TREE_CLOEXEC));
	TEST_RES(fcntl(tree, F_GETFD), _ret & FD_CLOEXEC);
	marker = TEST_SUCC(openat(tree, "marker", O_RDWR));
	char data = 0;
	TEST_RES(read(marker, &data, 1), _ret == 1);
	TEST_RES(data, _ret == 'x');
	TEST_SUCC(close(marker));
	TEST_SUCC(syscall(SYS_move_mount, tree, "", AT_FDCWD, dst,
			  MOVE_MOUNT_F_EMPTY_PATH));
	TEST_SUCC(close(tree));
	TEST_SUCC(umount(dst));
	TEST_SUCC(umount(src));
	TEST_SUCC(rmdir(src));
	TEST_SUCC(rmdir(dst));
}
END_TEST()

FN_TEST(mount_setattr_readonly_waits_for_writers_and_shared_mapping)
{
	const char *src = "/tmp/mount_setattr_src";
	const char *dst = "/tmp/mount_setattr_dst";
	const char *name = "/tmp/mount_setattr_src/marker";
	const char *published = "/tmp/mount_setattr_dst/marker";
	struct mount_attr attr = { .attr_set = MOUNT_ATTR_RDONLY };

	TEST_SUCC(unshare(CLONE_NEWNS));
	TEST_SUCC(mount(NULL, "/", NULL, MS_REC | MS_PRIVATE, NULL));
	ensure_dir(src);
	ensure_dir(dst);
	TEST_SUCC(mount("tmpfs", src, "tmpfs", 0, NULL));
	int marker = TEST_SUCC(open(name, O_CREAT | O_RDWR, 0600));
	TEST_SUCC(ftruncate(marker, 4096));
	TEST_SUCC(close(marker));
	int tree = TEST_SUCC(syscall(SYS_open_tree, AT_FDCWD, src,
				     OPEN_TREE_CLONE | OPEN_TREE_CLOEXEC));
	marker = TEST_SUCC(openat(tree, "marker", O_RDWR));
	TEST_ERRNO(syscall(SYS_mount_setattr, tree, "", AT_EMPTY_PATH, &attr,
			   sizeof(attr)), EBUSY);
	void *mapping = TEST_RES(mmap(NULL, 4096, PROT_READ | PROT_WRITE,
				      MAP_SHARED, marker, 0), _ret != MAP_FAILED);
	TEST_SUCC(close(marker));
	TEST_ERRNO(syscall(SYS_mount_setattr, tree, "", AT_EMPTY_PATH, &attr,
			   sizeof(attr)), EBUSY);
	TEST_SUCC(munmap(mapping, 4096));
	TEST_SUCC(syscall(SYS_mount_setattr, tree, "", AT_EMPTY_PATH, &attr,
			  sizeof(attr)));
	TEST_ERRNO(openat(tree, "marker", O_WRONLY), EROFS);
	marker = TEST_SUCC(openat(tree, "marker", O_RDONLY));
	TEST_SUCC(close(marker));
	TEST_SUCC(syscall(SYS_move_mount, tree, "", AT_FDCWD, dst,
			  MOVE_MOUNT_F_EMPTY_PATH));
	TEST_ERRNO(open(published, O_WRONLY), EROFS);
	marker = TEST_SUCC(open(published, O_RDONLY));
	TEST_SUCC(close(marker));
	TEST_SUCC(close(tree));
	TEST_SUCC(umount(dst));
	TEST_SUCC(umount(src));
	TEST_SUCC(rmdir(src));
	TEST_SUCC(rmdir(dst));
}
END_TEST()

FN_TEST(readonly_bind_clone_does_not_block_a_writer_on_the_source_mount)
{
	const char *src = "/tmp/mount_writer_alias_src";
	const char *name = "/tmp/mount_writer_alias_src/marker";
	struct mount_attr attr = { .attr_set = MOUNT_ATTR_RDONLY };

	TEST_SUCC(unshare(CLONE_NEWNS));
	TEST_SUCC(mount(NULL, "/", NULL, MS_REC | MS_PRIVATE, NULL));
	ensure_dir(src);
	TEST_SUCC(mount("tmpfs", src, "tmpfs", 0, NULL));
	int writer = TEST_SUCC(open(name, O_CREAT | O_RDWR, 0600));
	int tree = TEST_SUCC(syscall(SYS_open_tree, AT_FDCWD, src,
				     OPEN_TREE_CLONE | OPEN_TREE_CLOEXEC));
	TEST_SUCC(syscall(SYS_mount_setattr, tree, "", AT_EMPTY_PATH, &attr,
			  sizeof(attr)));
	TEST_ERRNO(openat(tree, "marker", O_WRONLY), EROFS);
	TEST_RES(write(writer, "x", 1), _ret == 1);
	TEST_ERRNO(mount(NULL, src, NULL, MS_REMOUNT | MS_BIND | MS_RDONLY,
			 NULL), EBUSY);
	TEST_SUCC(close(writer));
	TEST_SUCC(mount(NULL, src, NULL, MS_REMOUNT | MS_BIND | MS_RDONLY,
			NULL));
	TEST_SUCC(close(tree));
	TEST_SUCC(umount(src));
	TEST_SUCC(rmdir(src));
}
END_TEST()

struct mount_writer_race {
	pthread_barrier_t start;
	pthread_barrier_t finish;
	int tree;
	int fd;
	int error;
};

static void *race_mount_writer(void *arg)
{
	struct mount_writer_race *race = arg;
	pthread_barrier_wait(&race->start);
	race->fd = openat(race->tree, "marker", O_RDWR);
	race->error = race->fd < 0 ? errno : 0;
	pthread_barrier_wait(&race->finish);
	if (race->fd >= 0)
		close(race->fd);
	return NULL;
}

FN_TEST(readonly_transition_and_open_are_serialized_per_mount)
{
	const char *src = "/tmp/mount_writer_race_src";
	const char *name = "/tmp/mount_writer_race_src/marker";
	struct mount_attr attr = { .attr_set = MOUNT_ATTR_RDONLY };

	TEST_SUCC(unshare(CLONE_NEWNS));
	TEST_SUCC(mount(NULL, "/", NULL, MS_REC | MS_PRIVATE, NULL));
	ensure_dir(src);
	TEST_SUCC(mount("tmpfs", src, "tmpfs", 0, NULL));
	int alias_writer = TEST_SUCC(open(name, O_CREAT | O_RDWR, 0600));
	for (int i = 0; i < 16; i++) {
		struct mount_writer_race race = { .fd = -1 };
		race.tree = TEST_SUCC(syscall(SYS_open_tree, AT_FDCWD, src,
					     OPEN_TREE_CLONE | OPEN_TREE_CLOEXEC));
		CHECK_WITH(pthread_barrier_init(&race.start, NULL, 2), _ret == 0);
		CHECK_WITH(pthread_barrier_init(&race.finish, NULL, 2), _ret == 0);
		pthread_t thread;
		CHECK_WITH(pthread_create(&thread, NULL, race_mount_writer, &race), _ret == 0);
		pthread_barrier_wait(&race.start);
		int result = (int)syscall(SYS_mount_setattr, race.tree, "", AT_EMPTY_PATH,
					  &attr, sizeof(attr));
		int error = result < 0 ? errno : 0;
		pthread_barrier_wait(&race.finish);
		TEST_RES(pthread_join(thread, NULL), _ret == 0);
		TEST_RES(result == 0 || error == EBUSY, _ret);
		if (result == 0) {
			TEST_RES(race.fd == -1 && race.error == EROFS, _ret);
		} else {
			TEST_RES(race.fd >= 0, _ret);
			TEST_SUCC(syscall(SYS_mount_setattr, race.tree, "", AT_EMPTY_PATH,
					  &attr, sizeof(attr)));
		}
		TEST_RES(pthread_barrier_destroy(&race.start), _ret == 0);
		TEST_RES(pthread_barrier_destroy(&race.finish), _ret == 0);
		TEST_SUCC(close(race.tree));
	}
	TEST_RES(write(alias_writer, "x", 1), _ret == 1);
	TEST_SUCC(close(alias_writer));
	TEST_SUCC(umount(src));
	TEST_SUCC(rmdir(src));
}
END_TEST()
