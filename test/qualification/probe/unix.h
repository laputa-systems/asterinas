// SPDX-License-Identifier: MPL-2.0
#ifndef QUAL_UNIX_H
#define QUAL_UNIX_H

#include "observations.h"

bool unix_is_case(const char *case_id);
struct probe_result unix_run(const char *case_id, probe_emit_fn emit, void *context);

#endif
