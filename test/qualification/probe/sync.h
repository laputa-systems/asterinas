// SPDX-License-Identifier: MPL-2.0
#ifndef QUAL_SYNC_H
#define QUAL_SYNC_H

#include <stdbool.h>
#include <stddef.h>

struct sync_observation {
    const char *name;
    long value;
    bool passed;
};

typedef void (*sync_emit_fn)(void *, const struct sync_observation *);

enum sync_error { SYNC_OK, SYNC_UNKNOWN_CASE, SYNC_SETUP_FAILED, SYNC_WORKER_FAILED, SYNC_INCOMPLETE };
struct sync_result { size_t emitted; enum sync_error error; };

bool sync_is_case(const char *case_id);
struct sync_result sync_run(const char *case_id, sync_emit_fn emit, void *context);

#endif
