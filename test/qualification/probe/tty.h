// SPDX-License-Identifier: MPL-2.0
#ifndef QUAL_TTY_H
#define QUAL_TTY_H

#include "observations.h"

bool tty_is_case(const char *case_id);
struct probe_result tty_run(const char *case_id, probe_emit_fn emit, void *context);

#endif
