// SPDX-License-Identifier: MPL-2.0
#ifndef QUAL_DIAG_H
#define QUAL_DIAG_H

#include "observations.h"

bool diag_is_case(const char *case_id);
struct probe_result diag_run(const char *case_id, probe_emit_fn emit, void *context);

#endif
