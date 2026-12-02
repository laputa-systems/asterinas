// SPDX-License-Identifier: MPL-2.0
#ifndef QUAL_SYNC_H
#define QUAL_SYNC_H

#include "observations.h"

bool sync_is_case(const char *case_id);
struct probe_result sync_run(const char *case_id, probe_emit_fn emit, void *context);

#endif
