// SPDX-License-Identifier: MPL-2.0
#ifndef QUAL_IDENTITY_H
#define QUAL_IDENTITY_H

#include "observations.h"

#define IDENTITY_CASE_ID "credentials.fork-drop-and-exec"

struct probe_result identity_run(const char *self_path, probe_emit_fn emit, void *context);
int identity_exec_helper(int argc, char **argv);

#endif
