// SPDX-License-Identifier: MPL-2.0
#ifndef QUAL_RECLAIM_H
#define QUAL_RECLAIM_H

#include "vfs-path.h"

bool reclaim_is_case(const char *case_id);
struct vfs_path_result reclaim_run(struct mounted_volume volume, vfs_path_emit_fn emit, void *context);

#endif
