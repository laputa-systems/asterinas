// SPDX-License-Identifier: MPL-2.0
#ifndef QUAL_VFS_PATH_H
#define QUAL_VFS_PATH_H

#include <stdbool.h>
#include <stddef.h>

struct mounted_volume {
    const char *root;
    const char *device_path;
};

struct vfs_path_observation {
    const char *subtest;
    const char *assertion;
    long value;
    int error_number;
    bool passed;
};

typedef void (*vfs_path_emit_fn)(void *context, const struct vfs_path_observation *observation);

enum vfs_path_error {
    VFS_PATH_OK,
    VFS_PATH_SETUP_FAILED,
    VFS_PATH_CLEANUP_FAILED,
};

struct vfs_path_result {
    size_t emitted;
    enum vfs_path_error error;
};

bool vfs_path_is_case(const char *case_id);
struct vfs_path_result vfs_path_run(struct mounted_volume volume, vfs_path_emit_fn emit, void *context);

#endif
