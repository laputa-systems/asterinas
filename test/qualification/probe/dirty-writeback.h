// SPDX-License-Identifier: MPL-2.0
#ifndef QUAL_DIRTY_WRITEBACK_H
#define QUAL_DIRTY_WRITEBACK_H

#include "vfs-path.h"

#define DIRTY_WRITEBACK_CASE_ID "memory.ext2-dirty-writeback"

struct vfs_path_result dirty_writeback_run(struct mounted_volume volume, vfs_path_emit_fn emit,
                                           void *context);

#endif
