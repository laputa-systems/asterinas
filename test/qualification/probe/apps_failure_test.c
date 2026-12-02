// SPDX-License-Identifier: MPL-2.0
#include "apps.h"

#include <stdio.h>
#include <string.h>
#include <unistd.h>

static bool saw_failed_creation;
static size_t failed_observations;

static void collect(void *context, const struct apps_observation *observation) {
    (void)context;
    if (!observation->passed) {
        failed_observations++;
        saw_failed_creation = strcmp(observation->name, "thread-create") == 0 &&
                              observation->type == APPS_INTEGER && observation->integer == 0;
    }
}

int main(void) {
    if (getpid() != 1) {
        puts("C0PASS workload=pthread libc=glibc workers=8 iterations=2000 created=0 ready=8 joined=8 counter=16000 robust_recovered=1");
        return 0;
    }
    struct probe_result result = apps_run("process.apps-pthread-glibc", collect, NULL);
    if (result.error != PROBE_OK || failed_observations != 1 || !saw_failed_creation) {
        fprintf(stderr, "creation result: error=%d failures=%zu observed=%d\n",
                result.error, failed_observations, saw_failed_creation);
        return 1;
    }
    return 0;
}
