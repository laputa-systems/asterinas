// SPDX-License-Identifier: MPL-2.0
#ifndef QUAL_OBSERVATIONS_H
#define QUAL_OBSERVATIONS_H

#include <stdbool.h>
#include <stddef.h>

struct probe_observation {
    const char *name;
    long value;
    bool passed;
};

typedef void (*probe_emit_fn)(void *context, const struct probe_observation *observation);

enum probe_error {
    PROBE_OK,
    PROBE_UNKNOWN_CASE,
    PROBE_SETUP_FAILED,
    PROBE_WORKER_FAILED,
    PROBE_INCOMPLETE,
};

struct probe_result {
    size_t emitted;
    enum probe_error error;
};

#endif
