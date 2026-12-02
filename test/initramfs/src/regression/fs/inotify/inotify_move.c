// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <fcntl.h>
#include <errno.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/inotify.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../../common/test.h"

static const char *limit_path = "/proc/sys/fs/inotify/max_queued_events";

static int read_limit(void)
{
	FILE *f = fopen(limit_path, "r");
	int value = -1;
	if (f == NULL) return -1;
	if (fscanf(f, "%d", &value) != 1) value = -1;
	if (fclose(f) != 0) return -1;
	return value;
}

static int write_limit(int value)
{
	FILE *f = fopen(limit_path, "w");
	if (f == NULL) return -1;
	int result = fprintf(f, "%d\n", value) < 0 ? -1 : 0;
	if (fclose(f) != 0) result = -1;
	return result;
}

FN_TEST(rename_pair_and_queue_limit)
{
	char dir[] = "/tmp/inotify-move-XXXXXX";
	TEST_RES(mkdtemp(dir), _ret != NULL);
	char old[128], new[128];
	TEST_RES(snprintf(old, sizeof(old), "%s/old", dir), _ret > 0);
	TEST_RES(snprintf(new, sizeof(new), "%s/new", dir), _ret > 0);
	int file = TEST_SUCC(open(old, O_CREAT | O_WRONLY | O_EXCL, 0600));
	TEST_SUCC(close(file));
	int fd = TEST_SUCC(inotify_init1(IN_NONBLOCK));
	int wd = TEST_SUCC(inotify_add_watch(fd, dir, IN_MOVED_FROM | IN_MOVED_TO));
	TEST_SUCC(rename(old, new));
	char buffer[256] __attribute__((aligned(8)));
	ssize_t count = TEST_RES(read(fd, buffer, sizeof(buffer)), _ret >= (ssize_t)(2 * sizeof(struct inotify_event)));
	if (count >= (ssize_t)(2 * sizeof(struct inotify_event))) {
		struct inotify_event *from = (struct inotify_event *)buffer;
		if ((size_t)count >= sizeof(*from) + from->len + sizeof(*from)) {
			struct inotify_event *to = (struct inotify_event *)(buffer + sizeof(*from) + from->len);
			if ((size_t)count >= sizeof(*from) + from->len + sizeof(*to) + to->len &&
			    memchr(from->name, 0, from->len) != NULL && memchr(to->name, 0, to->len) != NULL) {
				TEST_RES(from->wd == wd && from->mask == IN_MOVED_FROM && strcmp(from->name, "old") == 0, _ret);
				TEST_RES(to->wd == wd && to->mask == IN_MOVED_TO && strcmp(to->name, "new") == 0, _ret);
				TEST_RES(from->cookie != 0 && from->cookie == to->cookie, _ret);
			} else TEST_RES(0, _ret != 0);
		} else {
			TEST_RES(0, _ret != 0);
		}
	}
	TEST_SUCC(close(fd));
	TEST_RES(read_limit(), _ret >= 0);
	TEST_SUCC(unlink(new));
	TEST_SUCC(rmdir(dir));
}
END_TEST()

FN_TEST(oneshot_does_not_disable_other_watches)
{
	char a[] = "/tmp/inotify-one-XXXXXX";
	char b[] = "/tmp/inotify-other-XXXXXX";
	int first_file = TEST_SUCC(mkstemp(a));
	int other_file = TEST_SUCC(mkstemp(b));
	int fd = TEST_SUCC(inotify_init1(IN_NONBLOCK));
	int first = TEST_SUCC(inotify_add_watch(fd, a, IN_MODIFY | IN_ONESHOT));
	int other = TEST_SUCC(inotify_add_watch(fd, b, IN_MODIFY));
	TEST_RES(write(first_file, "a", 1), _ret == 1);
	TEST_RES(write(other_file, "b", 1), _ret == 1);
	char buffer[256] __attribute__((aligned(8)));
	ssize_t count = TEST_RES(read(fd, buffer, sizeof(buffer)), _ret >= (ssize_t)(3 * sizeof(struct inotify_event)));
	if (count >= (ssize_t)(3 * sizeof(struct inotify_event))) {
		struct inotify_event *events = (struct inotify_event *)buffer;
		TEST_RES(events[0].wd == first && events[0].mask == IN_MODIFY, _ret);
		TEST_RES(events[1].wd == first && events[1].mask == IN_IGNORED, _ret);
		TEST_RES(events[2].wd == other && events[2].mask == IN_MODIFY, _ret);
	}
	TEST_SUCC(close(fd));
	TEST_SUCC(close(first_file));
	TEST_SUCC(close(other_file));
	TEST_SUCC(unlink(a));
	TEST_SUCC(unlink(b));
}
END_TEST()

FN_TEST(replaced_open_inode_can_be_watched)
{
	char old[] = "/tmp/inotify-replace-old-XXXXXX";
	char target[] = "/tmp/inotify-replace-target-XXXXXX";
	int old_fd = TEST_SUCC(mkstemp(old));
	int target_fd = TEST_SUCC(mkstemp(target));
	TEST_SUCC(close(old_fd));
	TEST_SUCC(rename(old, target));
	int fd = TEST_SUCC(inotify_init1(IN_NONBLOCK));
	char fd_path[64];
	snprintf(fd_path, sizeof(fd_path), "/proc/self/fd/%d", target_fd);
	int wd = TEST_SUCC(inotify_add_watch(fd, fd_path, IN_DELETE_SELF));
	TEST_SUCC(close(target_fd));
	char buffer[128] __attribute__((aligned(8)));
	ssize_t count = TEST_RES(read(fd, buffer, sizeof(buffer)), _ret >= (ssize_t)(2 * sizeof(struct inotify_event)));
	if (count >= (ssize_t)(2 * sizeof(struct inotify_event))) {
		struct inotify_event *event = (struct inotify_event *)buffer;
		if ((size_t)count >= sizeof(*event) + event->len + sizeof(*event)) {
			struct inotify_event *ignored = (struct inotify_event *)(buffer + sizeof(*event) + event->len);
			TEST_RES(event->wd == wd && event->mask == IN_DELETE_SELF, _ret);
			TEST_RES(ignored->wd == wd && ignored->mask == IN_IGNORED, _ret);
		} else TEST_RES(0, _ret != 0);
	}
	TEST_SUCC(close(fd));
	TEST_SUCC(unlink(target));
}
END_TEST()

FN_TEST(reopened_unlinked_file_keeps_late_watch)
{
	char name[] = "/tmp/inotify-reopen-XXXXXX";
	int original = TEST_SUCC(mkstemp(name));
	TEST_SUCC(unlink(name));
	char fd_path[64];
	snprintf(fd_path, sizeof(fd_path), "/proc/self/fd/%d", original);
	int fd = TEST_SUCC(inotify_init1(IN_NONBLOCK));
	int wd = TEST_SUCC(inotify_add_watch(fd, fd_path, IN_DELETE_SELF));
	int reopened = TEST_SUCC(open(fd_path, O_RDONLY));
	TEST_SUCC(close(original));
	char buffer[128] __attribute__((aligned(8)));
	TEST_ERRNO(read(fd, buffer, sizeof(buffer)), EAGAIN);
	TEST_SUCC(close(reopened));
	ssize_t count = TEST_RES(read(fd, buffer, sizeof(buffer)), _ret >= (ssize_t)(2 * sizeof(struct inotify_event)));
	if (count >= (ssize_t)(2 * sizeof(struct inotify_event))) {
		struct inotify_event *event = (struct inotify_event *)buffer;
		if ((size_t)count >= sizeof(*event) + event->len + sizeof(*event)) {
			struct inotify_event *ignored = (struct inotify_event *)(buffer + sizeof(*event) + event->len);
			TEST_RES(event->wd == wd && event->mask == IN_DELETE_SELF, _ret);
			TEST_RES(ignored->wd == wd && ignored->mask == IN_IGNORED, _ret);
		} else TEST_RES(0, _ret != 0);
	}
	TEST_SUCC(close(fd));
}
END_TEST()

FN_TEST(tmpfile_watch_follows_publication)
{
	char dir[] = "/tmp/inotify-tmpfile-XXXXXX";
	TEST_RES(mkdtemp(dir), _ret != NULL);
	int dirfd = TEST_SUCC(open(dir, O_RDONLY | O_DIRECTORY));
	int fd = TEST_SUCC(inotify_init1(IN_NONBLOCK));
	char path[64];
	char buffer[128] __attribute__((aligned(8)));
	for (int publish = 0; publish < 2; publish++) {
		int tmp = TEST_SUCC(openat(dirfd, ".", O_TMPFILE | O_RDWR, 0600));
		snprintf(path, sizeof(path), "/proc/self/fd/%d", tmp);
		int wd = TEST_SUCC(inotify_add_watch(fd, path, IN_DELETE_SELF));
		if (publish) TEST_SUCC(linkat(tmp, "", dirfd, "published", AT_EMPTY_PATH));
		TEST_SUCC(close(tmp));
		if (publish) {
			TEST_ERRNO(read(fd, buffer, sizeof(buffer)), EAGAIN);
			TEST_SUCC(unlinkat(dirfd, "published", 0));
		}
		ssize_t count = TEST_RES(read(fd, buffer, sizeof(buffer)), _ret >= (ssize_t)(2 * sizeof(struct inotify_event)));
		if (count >= (ssize_t)(2 * sizeof(struct inotify_event))) {
			struct inotify_event *event = (struct inotify_event *)buffer;
			if ((size_t)count >= sizeof(*event) + event->len + sizeof(*event)) {
				struct inotify_event *ignored = (struct inotify_event *)(buffer + sizeof(*event) + event->len);
				TEST_RES(event->wd == wd && event->mask == IN_DELETE_SELF, _ret);
				TEST_RES(ignored->wd == wd && ignored->mask == IN_IGNORED, _ret);
			} else TEST_RES(0, _ret != 0);
		}
	}
	TEST_SUCC(close(fd));
	TEST_SUCC(close(dirfd));
	TEST_SUCC(rmdir(dir));
}
END_TEST()

FN_TEST(queue_retains_the_documented_limit)
{
	char dir[] = "/tmp/inotify-queue-XXXXXX";
	TEST_RES(mkdtemp(dir), _ret != NULL);
	char a[128], b[128];
	snprintf(a, sizeof(a), "%s/a", dir);
	snprintf(b, sizeof(b), "%s/b", dir);
	int file = TEST_SUCC(open(a, O_CREAT | O_WRONLY | O_EXCL, 0600));
	TEST_SUCC(close(file));
	int original_limit = TEST_RES(read_limit(), _ret >= 0);
	TEST_SUCC(write_limit(4));
	int fd = TEST_SUCC(inotify_init1(IN_NONBLOCK));
	TEST_SUCC(write_limit(original_limit));
	TEST_SUCC(inotify_add_watch(fd, dir, IN_MOVED_FROM | IN_MOVED_TO));
	int ok = 1;
	for (int i = 0; i < 3; i++) {
		if (rename(i % 2 ? b : a, i % 2 ? a : b) != 0) {
			ok = 0;
			break;
		}
	}
	TEST_RES(ok, _ret == 1);
	char buffer[4096] __attribute__((aligned(8)));
	int normal = 0, overflow = 0;
	ssize_t count;
	while ((count = read(fd, buffer, sizeof(buffer))) > 0) {
		for (size_t at = 0; at < (size_t)count;) {
			if ((size_t)count - at < sizeof(struct inotify_event)) { ok = 0; break; }
			struct inotify_event *event = (struct inotify_event *)(buffer + at);
			if (event->len > (size_t)count - at - sizeof(*event)) { ok = 0; break; }
			if (event->mask == IN_Q_OVERFLOW) overflow++;
			else normal++;
			at += sizeof(*event) + event->len;
		}
	}
	TEST_RES(ok, _ret == 1);
	TEST_RES(normal, _ret == 4);
	TEST_RES(overflow, _ret == 1);
	TEST_SUCC(close(fd));
	TEST_SUCC(unlink(b));
	TEST_SUCC(rmdir(dir));
}
END_TEST()

FN_TEST(queue_limit_is_snapshotted_on_creation)
{
	char dir[] = "/tmp/inotify-snapshot-XXXXXX";
	TEST_RES(mkdtemp(dir), _ret != NULL);
	char a[128], b[128];
	snprintf(a, sizeof(a), "%s/a", dir);
	snprintf(b, sizeof(b), "%s/b", dir);
	int file = TEST_SUCC(open(a, O_CREAT | O_WRONLY | O_EXCL, 0600));
	TEST_SUCC(close(file));
	int original_limit = TEST_RES(read_limit(), _ret >= 0);
	TEST_SUCC(write_limit(2));
	int old_fd = TEST_SUCC(inotify_init1(IN_NONBLOCK));
	TEST_SUCC(write_limit(0));
	int new_fd = TEST_SUCC(inotify_init1(IN_NONBLOCK));
	TEST_SUCC(write_limit(original_limit));
	TEST_SUCC(inotify_add_watch(old_fd, dir, IN_MOVED_FROM | IN_MOVED_TO));
	TEST_SUCC(inotify_add_watch(new_fd, dir, IN_MOVED_FROM | IN_MOVED_TO));
	TEST_SUCC(rename(a, b));
	char buffer[256] __attribute__((aligned(8)));
	ssize_t bytes = TEST_RES(read(old_fd, buffer, sizeof(buffer)), _ret > 0);
	if (bytes >= (ssize_t)sizeof(struct inotify_event)) {
		struct inotify_event *first = (struct inotify_event *)buffer;
		TEST_RES(first->mask, _ret == IN_MOVED_FROM);
		if ((size_t)bytes >= sizeof(*first) + first->len + sizeof(*first)) {
			struct inotify_event *second = (struct inotify_event *)(buffer + sizeof(*first) + first->len);
			TEST_RES(second->mask, _ret == IN_MOVED_TO);
		} else TEST_RES(0, _ret != 0);
	}
	bytes = TEST_RES(read(new_fd, buffer, sizeof(buffer)), _ret == (ssize_t)sizeof(struct inotify_event));
	if (bytes >= (ssize_t)sizeof(struct inotify_event)) {
		struct inotify_event *event = (struct inotify_event *)buffer;
		TEST_RES(event->mask == IN_Q_OVERFLOW && event->wd == -1, _ret);
	}
	TEST_SUCC(close(old_fd));
	TEST_SUCC(close(new_fd));
	TEST_SUCC(unlink(b));
	TEST_SUCC(rmdir(dir));
}
END_TEST()

FN_TEST(unlink_waits_for_last_open)
{
	char name[] = "/tmp/inotify-open-XXXXXX";
	int file = TEST_SUCC(mkstemp(name));
	int fd = TEST_SUCC(inotify_init1(IN_NONBLOCK));
	int wd = TEST_SUCC(inotify_add_watch(fd, name, IN_ATTRIB | IN_MODIFY | IN_DELETE_SELF));
	TEST_SUCC(unlink(name));
	char buffer[256] __attribute__((aligned(8)));
	ssize_t count = TEST_RES(read(fd, buffer, sizeof(buffer)), _ret >= (ssize_t)sizeof(struct inotify_event));
	struct inotify_event *event = (struct inotify_event *)buffer;
	if (count >= (ssize_t)sizeof(*event))
		TEST_RES(event->wd == wd && event->mask == IN_ATTRIB, _ret);
	TEST_RES(write(file, "x", 1), _ret == 1);
	count = TEST_RES(read(fd, buffer, sizeof(buffer)), _ret >= (ssize_t)sizeof(*event));
	if (count >= (ssize_t)sizeof(*event))
		TEST_RES(event->wd == wd && event->mask == IN_MODIFY, _ret);
	TEST_SUCC(close(file));
	count = TEST_RES(read(fd, buffer, sizeof(buffer)), _ret >= (ssize_t)(2 * sizeof(*event)));
	if (count >= (ssize_t)(2 * sizeof(*event))) {
		if ((size_t)count >= sizeof(*event) + event->len + sizeof(*event)) {
			struct inotify_event *ignored = (struct inotify_event *)(buffer + sizeof(*event) + event->len);
			TEST_RES(event->wd == wd && event->mask == IN_DELETE_SELF, _ret);
			TEST_RES(ignored->wd == wd && ignored->mask == IN_IGNORED, _ret);
		} else TEST_RES(0, _ret != 0);
	}
	TEST_SUCC(close(fd));
}
END_TEST()

FN_TEST(unmount_keeps_watches_until_last_alias)
{
	char base[] = "/tmp/inotify-mount-XXXXXX";
	TEST_RES(mkdtemp(base), _ret != NULL);
	char src[128], alias[128], file[160];
	snprintf(src, sizeof(src), "%s/src", base);
	snprintf(alias, sizeof(alias), "%s/alias", base);
	snprintf(file, sizeof(file), "%s/file", src);
	TEST_SUCC(unshare(CLONE_NEWNS));
	TEST_SUCC(mount(NULL, "/", NULL, MS_REC | MS_PRIVATE, NULL));
	TEST_SUCC(mkdir(src, 0700));
	TEST_SUCC(mkdir(alias, 0700));
	TEST_SUCC(mount("tmpfs", src, "tmpfs", 0, NULL));
	int writer = TEST_SUCC(open(file, O_CREAT | O_WRONLY, 0600));
	TEST_SUCC(close(writer));
	TEST_SUCC(mount(src, alias, NULL, MS_BIND, NULL));
	int fd = TEST_SUCC(inotify_init1(IN_NONBLOCK));
	int wd = TEST_SUCC(inotify_add_watch(fd, file, IN_MODIFY));
	TEST_SUCC(umount(alias));
	char buffer[256] __attribute__((aligned(8)));
	TEST_ERRNO(read(fd, buffer, sizeof(buffer)), EAGAIN);
	TEST_SUCC(umount(src));
	ssize_t count = TEST_RES(read(fd, buffer, sizeof(buffer)), _ret >= (ssize_t)(2 * sizeof(struct inotify_event)));
	if (count >= (ssize_t)(2 * sizeof(struct inotify_event))) {
		struct inotify_event *event = (struct inotify_event *)buffer;
		if ((size_t)count >= sizeof(*event) + event->len + sizeof(*event)) {
			struct inotify_event *ignored = (struct inotify_event *)(buffer + sizeof(*event) + event->len);
			TEST_RES(event->wd == wd && event->mask == IN_UNMOUNT, _ret);
			TEST_RES(ignored->wd == wd && ignored->mask == IN_IGNORED, _ret);
		} else TEST_RES(0, _ret != 0);
	}
	TEST_SUCC(close(fd));
	TEST_SUCC(rmdir(src));
	TEST_SUCC(rmdir(alias));
	TEST_SUCC(rmdir(base));
}
END_TEST()
