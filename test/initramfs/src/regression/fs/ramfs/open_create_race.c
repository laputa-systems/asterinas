/* SPDX-License-Identifier: MPL-2.0 */

/*
 * Opens racing to create one name must all succeed without `O_EXCL`, and
 * exactly one must succeed with it.
 */

#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <unistd.h>

#include "../../common/test.h"

#define FILE_PATH "/tmp/aster_open_create_race"
#define THREADS 4
#define ROUNDS 5000

static pthread_barrier_t opening, opened;
static int extra_flags;
static _Atomic int nr_opened, nr_eexist, nr_wrong_rounds;

static void *open_repeatedly(void *arg)
{
	for (int i = 0; i < ROUNDS; i++) {
		pthread_barrier_wait(&opening);
		int fd = open(FILE_PATH, O_CREAT | O_RDWR | extra_flags, 0600);
		if (fd >= 0) {
			nr_opened++;
			CHECK(close(fd));
		} else if (errno == EEXIST) {
			nr_eexist++;
		}

		/* One thread checks the round and removes the file. */
		if (pthread_barrier_wait(&opened) !=
		    PTHREAD_BARRIER_SERIAL_THREAD)
			continue;
		int expected = extra_flags & O_EXCL ? 1 : THREADS;
		if (nr_opened != expected || nr_eexist != THREADS - expected)
			nr_wrong_rounds++;
		nr_opened = nr_eexist = 0;
		CHECK(unlink(FILE_PATH));
	}

	return NULL;
}

static int count_wrong_rounds(int flags)
{
	pthread_t threads[THREADS];

	extra_flags = flags;
	nr_wrong_rounds = 0;
	for (int i = 0; i < THREADS; i++)
		CHECK_WITH(pthread_create(&threads[i], NULL, open_repeatedly,
					  NULL),
			   _ret == 0);
	for (int i = 0; i < THREADS; i++)
		CHECK_WITH(pthread_join(threads[i], NULL), _ret == 0);

	return nr_wrong_rounds;
}

FN_SETUP(init_barriers)
{
	CHECK_WITH(pthread_barrier_init(&opening, NULL, THREADS), _ret == 0);
	CHECK_WITH(pthread_barrier_init(&opened, NULL, THREADS), _ret == 0);
	CHECK_WITH(unlink(FILE_PATH), _ret == 0 || errno == ENOENT);
}
END_SETUP()

FN_TEST(nonexclusive_creators_all_open_the_file)
{
	TEST_RES(count_wrong_rounds(0), _ret == 0);
}
END_TEST()

FN_TEST(exclusive_creation_has_one_winner)
{
	TEST_RES(count_wrong_rounds(O_EXCL), _ret == 0);
}
END_TEST()
