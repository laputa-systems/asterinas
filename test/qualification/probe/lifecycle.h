// SPDX-License-Identifier: MPL-2.0
#ifndef QUAL_LIFECYCLE_H
#define QUAL_LIFECYCLE_H

#include "observations.h"

bool lifecycle_is_case(const char *case_id);
struct probe_result lifecycle_run(const char *case_id, const char *self_path, probe_emit_fn emit, void *context);
int lifecycle_exec_helper(int argc, char **argv);

#endif
