// SPDX-License-Identifier: MPL-2.0
#ifndef QUAL_MEMORY_H
#define QUAL_MEMORY_H

#include "observations.h"

bool memory_is_case(const char *case_id);
struct probe_result memory_run(const char *case_id, probe_emit_fn emit, void *context);

#endif
