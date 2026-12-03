// SPDX-License-Identifier: MPL-2.0
#ifndef QUAL_LOCKS_NOTIFY_H
#define QUAL_LOCKS_NOTIFY_H

#include "vfs-path.h"

bool locks_notify_is_case(const char *case_id);
struct vfs_path_result locks_notify_run(struct mounted_volume volume, vfs_path_emit_fn emit, void *context);
int locks_notify_exec_helper(int argc, char **argv);

#endif
