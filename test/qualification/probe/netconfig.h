// SPDX-License-Identifier: MPL-2.0
#ifndef QUAL_NETCONFIG_H
#define QUAL_NETCONFIG_H

#include "observations.h"

bool netconfig_is_case(const char *case_id);
struct probe_result netconfig_run(const char *case_id, probe_emit_fn emit, void *context);

#endif
