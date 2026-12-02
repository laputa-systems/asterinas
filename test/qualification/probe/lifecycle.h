// SPDX-License-Identifier: MPL-2.0
#ifndef QUAL_LIFECYCLE_H
#define QUAL_LIFECYCLE_H

#include <stdbool.h>
#include <stddef.h>

struct lifecycle_observation {
    const char *name;
    long value;
    bool passed;
};

typedef void (*lifecycle_emit_fn)(void *context, const struct lifecycle_observation *observation);

enum lifecycle_error {
    LIFECYCLE_OK,
    LIFECYCLE_UNKNOWN_CASE,
    LIFECYCLE_SETUP_FAILED,
    LIFECYCLE_WORKER_FAILED,
    LIFECYCLE_INCOMPLETE,
};

struct lifecycle_result {
    size_t emitted;
    enum lifecycle_error error;
};

bool lifecycle_is_case(const char *case_id);
struct lifecycle_result lifecycle_run(const char *case_id, const char *self_path, lifecycle_emit_fn emit, void *context);
int lifecycle_exec_helper(int argc, char **argv);

#endif
