// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include "../common/test.h"

#include <sys/timex.h>
#include <time.h>

#define NANOS 1000000000LL
#define SAMPLES 100
#define MAX_LAG_NS 20000000LL

// These go through the libc wrappers, and so through the vDSO.
static long long read_ns(clockid_t clock)
{
	struct timespec now;

	CHECK(clock_gettime(clock, &now));
	return now.tv_sec * NANOS + now.tv_nsec;
}

static int samples_within_lag(clockid_t coarse, clockid_t precise)
{
	int within = 0;

	// 7 ms apart, so that the samples spread over any longer refresh interval.
	for (int i = 0; i < SAMPLES; i++) {
		struct timespec pause = { .tv_nsec = 7000000 };
		long long lag;

		CHECK(nanosleep(&pause, NULL));
		lag = read_ns(coarse);
		lag = read_ns(precise) - lag;
		within += lag >= 0 && lag <= MAX_LAG_NS;
	}
	return within;
}

// A busy host can delay a tick, so a few samples may lag more.
FN_TEST(coarse_clocks_follow_the_precise_ones)
{
	TEST_RES(samples_within_lag(CLOCK_MONOTONIC_COARSE, CLOCK_MONOTONIC),
		 _ret >= SAMPLES * 3 / 4);
	TEST_RES(samples_within_lag(CLOCK_REALTIME_COARSE, CLOCK_REALTIME),
		 _ret >= SAMPLES * 3 / 4);
}
END_TEST()

FN_TEST(adjusting_the_clock_does_not_turn_the_coarse_one_back)
{
	int backward = 0;

	for (int i = 0; i < SAMPLES; i++) {
		struct timespec pause = { .tv_nsec = 3000000 };
		struct timex change = { .modes = ADJ_SETOFFSET };
		long long before;

		CHECK(nanosleep(&pause, NULL));
		before = read_ns(CLOCK_MONOTONIC_COARSE);
		CHECK(adjtimex(&change));
		backward += read_ns(CLOCK_MONOTONIC_COARSE) < before;
	}
	TEST_RES(backward, _ret == 0);
}
END_TEST()
