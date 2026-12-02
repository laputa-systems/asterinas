// SPDX-License-Identifier: MPL-2.0
#ifndef QUAL_INET_H
#define QUAL_INET_H

#include "observations.h"

bool inet_is_case(const char *case_id);
struct probe_result inet_run(const char *case_id, probe_emit_fn emit, void *context);

#endif
