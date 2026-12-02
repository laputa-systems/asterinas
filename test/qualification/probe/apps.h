// SPDX-License-Identifier: MPL-2.0
#ifndef QUAL_APPS_H
#define QUAL_APPS_H

#include "observations.h"

enum apps_value_type { APPS_INTEGER, APPS_TEXT };
struct apps_observation {
    const char *name;
    const char *assertion;
    enum apps_value_type type;
    long integer;
    const char *text;
    bool passed;
};
typedef void (*apps_emit_fn)(void *context, const struct apps_observation *observation);

bool apps_is_case(const char *case_id);
struct probe_result apps_run(const char *case_id, apps_emit_fn emit, void *context);

#endif
