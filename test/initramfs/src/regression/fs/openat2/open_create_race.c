// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/openat2.h>
#include <limits.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#include "../../common/test.h"

#define ROUNDS 300

struct race {
	pthread_barrier_t start;
	pthread_barrier_t finish;
	int dirfd;
	int use_openat2;
	int exclusive;
	int results[2];
};

struct worker {
	struct race *race;
	int index;
};

static void *create_worker(void *arg)
{
	struct worker *worker = arg;
	struct race *race = worker->race;
	for (int round = 0; round < ROUNDS; round++) {
		CHECK_WITH(pthread_barrier_wait(&race->start), _ret == 0 || _ret == PTHREAD_BARRIER_SERIAL_THREAD);
		int flags = O_CREAT | O_RDWR | (race->exclusive ? O_EXCL : 0);
		int fd;
		if (race->use_openat2) {
			struct open_how how = { .flags = flags, .mode = 0600, .resolve = RESOLVE_BENEATH };
			fd = syscall(SYS_openat2, race->dirfd, "shared", &how, sizeof(how));
		} else {
			fd = openat(race->dirfd, "shared", flags, 0600);
		}
		race->results[worker->index] = fd < 0 ? -errno : 0;
		if (fd >= 0)
			CHECK(close(fd));
		CHECK_WITH(pthread_barrier_wait(&race->finish), _ret == 0 || _ret == PTHREAD_BARRIER_SERIAL_THREAD);
	}
	return NULL;
}

static int race_creators(int use_openat2, int exclusive)
{
	const char *directory = getenv("OPEN_CREATE_DIR");
	if (!directory)
		directory = "/ext2";
	char path[PATH_MAX];
	CHECK_WITH(snprintf(path, sizeof(path), "%s/open-create-XXXXXX", directory),
		   _ret >= 0 && (size_t)_ret < sizeof(path));
	CHECK_WITH(mkdtemp(path), _ret != NULL);
	struct race race = { .use_openat2 = use_openat2, .exclusive = exclusive };
	race.dirfd = CHECK(open(path, O_RDONLY | O_DIRECTORY));
	CHECK(pthread_barrier_init(&race.start, NULL, 3));
	CHECK(pthread_barrier_init(&race.finish, NULL, 3));
	pthread_t threads[2];
	struct worker workers[2] = { { &race, 0 }, { &race, 1 } };
	for (int i = 0; i < 2; i++)
		CHECK(pthread_create(&threads[i], NULL, create_worker, &workers[i]));
	int failures = 0;
	for (int round = 0; round < ROUNDS; round++) {
		CHECK_WITH(unlinkat(race.dirfd, "shared", 0), _ret == 0 || errno == ENOENT);
		CHECK_WITH(pthread_barrier_wait(&race.start), _ret == 0 || _ret == PTHREAD_BARRIER_SERIAL_THREAD);
		CHECK_WITH(pthread_barrier_wait(&race.finish), _ret == 0 || _ret == PTHREAD_BARRIER_SERIAL_THREAD);
		int first = race.results[0], second = race.results[1];
		int valid = exclusive ? (first == 0 && second == -EEXIST) ||
					(second == 0 && first == -EEXIST) :
					first == 0 && second == 0;
		if (!valid) {
			if (failures == 0)
				fprintf(stderr, "round %d results %d %d\n", round, first, second);
			failures++;
		}
	}
	for (int i = 0; i < 2; i++)
		CHECK(pthread_join(threads[i], NULL));
	CHECK(pthread_barrier_destroy(&race.start));
	CHECK(pthread_barrier_destroy(&race.finish));
	CHECK(unlinkat(race.dirfd, "shared", 0));
	CHECK(close(race.dirfd));
	CHECK(rmdir(path));
	errno = 0;
	return failures;
}

FN_TEST(concurrent_openat_creators)
{
	TEST_RES(race_creators(0, 0), _ret == 0);
}
END_TEST()

FN_TEST(concurrent_openat_exclusive_creators)
{
	TEST_RES(race_creators(0, 1), _ret == 0);
}
END_TEST()

FN_TEST(concurrent_openat2_creators)
{
	TEST_RES(race_creators(1, 0), _ret == 0);
}
END_TEST()

FN_TEST(concurrent_openat2_exclusive_creators)
{
	TEST_RES(race_creators(1, 1), _ret == 0);
}
END_TEST()

FN_TEST(existing_file_access_and_symlinks)
{
	const char *directory = getenv("OPEN_CREATE_DIR");
	if (!directory)
		directory = "/ext2";
	char path[PATH_MAX];
	CHECK_WITH(snprintf(path, sizeof(path), "%s/open-create-XXXXXX", directory),
		   _ret >= 0 && (size_t)_ret < sizeof(path));
	CHECK_WITH(mkdtemp(path), _ret != NULL);
	int dirfd = CHECK(open(path, O_RDONLY | O_DIRECTORY));
	CHECK(symlinkat("target", dirfd, "link"));
	int fd = TEST_SUCC(openat(dirfd, "link", O_CREAT | O_RDWR, 0600));
	TEST_SUCC(close(fd));
	TEST_ERRNO(openat(dirfd, "link", O_CREAT | O_EXCL | O_RDWR, 0600), EEXIST);
	TEST_ERRNO(openat(dirfd, "link", O_CREAT | O_NOFOLLOW | O_RDWR, 0600), ELOOP);
	struct open_how how = {
		.flags = O_CREAT | O_RDWR,
		.mode = 0600,
		.resolve = RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS,
	};
	TEST_ERRNO(syscall(SYS_openat2, dirfd, "link", &how, sizeof(how)), ELOOP);
	CHECK(fchmodat(dirfd, "target", 0000, 0));
	if (geteuid() != 0) {
		TEST_ERRNO(openat(dirfd, "target", O_CREAT | O_RDWR, 0600), EACCES);
		TEST_ERRNO(syscall(SYS_openat2, dirfd, "target", &how, sizeof(how)), EACCES);
	}
	CHECK(unlinkat(dirfd, "link", 0));
	CHECK(unlinkat(dirfd, "target", 0));
	CHECK(close(dirfd));
	CHECK(rmdir(path));
}
END_TEST()
