// SPDX-License-Identifier: MPL-2.0
#ifndef QUAL_CLOCKS_H
#define QUAL_CLOCKS_H

#include "observations.h"

bool clocks_is_case(const char *case_id);
struct probe_result clocks_run(const char *case_id, probe_emit_fn emit, void *context);

#endif
