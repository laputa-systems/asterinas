// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include "vfs-path.h"

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/mount.h>
#include <linux/openat2.h>
#include <sched.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/mount.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <unistd.h>

#ifndef SYS_openat2
#define SYS_openat2 437
#endif
#ifndef SYS_open_tree
#define SYS_open_tree 428
#endif
#ifndef SYS_move_mount
#define SYS_move_mount 429
#endif
#ifndef SYS_mount_setattr
#define SYS_mount_setattr 442
#endif

#define MARKER "lc29-vfs-marker"
#define MARKER_LEN (sizeof(MARKER) - 1)

struct linux_dirent64 {
    uint64_t inode;
    int64_t offset;
    unsigned short record_length;
    unsigned char type;
    char name[];
};

struct byte_span {
    const unsigned char *data;
    size_t length;
    size_t capacity;
};

static void record(struct vfs_path_result *result, vfs_path_emit_fn emit, void *context,
                   const char *subtest, const char *assertion, long value, int error_number,
                   bool passed) {
    struct vfs_path_observation observation = {
        .subtest = subtest,
        .assertion = assertion,
        .value = value,
        .error_number = error_number,
        .passed = passed,
    };
    int saved_errno = errno;
    emit(context, &observation);
    errno = saved_errno;
    result->emitted++;
}

static void clobber_errno_emit(void *context, const struct vfs_path_observation *observation) {
    (void)context;
    (void)observation;
    errno = ERANGE;
}

static bool emitter_preserves_errno(void) {
    struct vfs_path_result scratch = {.emitted = 0, .error = VFS_PATH_OK};
    errno = ENOSPC;
    record(&scratch, clobber_errno_emit, NULL, "emitter-errno-test", "value", 1, 0, true);
    bool preserved = errno == ENOSPC;
    errno = 0;
    return preserved;
}

static void record_syscall(struct vfs_path_result *result, vfs_path_emit_fn emit, void *context,
                           const char *subtest, long value, int error_number,
                           long expected_result, int expected_errno) {
    bool matches = value == expected_result && error_number == expected_errno;
    record(result, emit, context, subtest, "result", value, error_number, matches);
    record(result, emit, context, subtest, "errno", error_number, 0, matches);
    record(result, emit, context, subtest, "attempted", 1, 0, true);
}

static void record_unattempted(struct vfs_path_result *result, vfs_path_emit_fn emit, void *context,
                               const char *subtest, int cause_errno) {
    record(result, emit, context, subtest, "result", -2, cause_errno, false);
    record(result, emit, context, subtest, "errno", cause_errno, 0, false);
    record(result, emit, context, subtest, "attempted", 0, 0, false);
}

static void record_unattempted_cleanup(struct vfs_path_result *result, vfs_path_emit_fn emit,
                                       void *context, const char *subtest) {
    record(result, emit, context, subtest, "result", 0, 0, true);
    record(result, emit, context, subtest, "errno", 0, 0, true);
    record(result, emit, context, subtest, "attempted", 0, 0, true);
}

static void record_fd_syscall(struct vfs_path_result *result, vfs_path_emit_fn emit, void *context,
                              const char *subtest, long fd, int error_number) {
    record(result, emit, context, subtest, "result", fd, 0, fd >= 0);
    record(result, emit, context, subtest, "ok", fd >= 0, 0, fd >= 0);
    record(result, emit, context, subtest, "errno", error_number, 0, fd >= 0 && error_number == 0);
    record(result, emit, context, subtest, "attempted", 1, 0, true);
}

static int write_file(int dirfd, const char *name) {
    int fd = openat(dirfd, name, O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0600);
    if (fd < 0) return -1;
    size_t offset = 0;
    while (offset < MARKER_LEN) {
        ssize_t written = write(fd, MARKER + offset, MARKER_LEN - offset);
        if (written < 0 && errno == EINTR) continue;
        if (written <= 0) {
            int saved = written < 0 ? errno : EIO;
            (void)close(fd);
            errno = saved;
            return -1;
        }
        offset += (size_t)written;
    }
    return close(fd);
}

static int read_marker(int dirfd, const char *name) {
    char bytes[MARKER_LEN];
    int fd = openat(dirfd, name, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return -1;
    size_t offset = 0;
    while (offset < sizeof(bytes)) {
        ssize_t got = read(fd, bytes + offset, sizeof(bytes) - offset);
        if (got < 0 && errno == EINTR) continue;
        if (got <= 0) {
            int saved = got < 0 ? errno : EIO;
            (void)close(fd);
            errno = saved;
            return -1;
        }
        offset += (size_t)got;
    }
    int mismatch = memcmp(bytes, MARKER, sizeof(bytes)) != 0;
    int close_result = close(fd);
    if (mismatch) { errno = EIO; return -1; }
    return close_result;
}

static int unlink_if_present(int dirfd, const char *name, int flags) {
    if (unlinkat(dirfd, name, flags) == 0 || errno == ENOENT) return 0;
    return -1;
}

bool vfs_path_is_case(const char *case_id) {
    return case_id != NULL && strcmp(case_id, "vfs.paths") == 0;
}

static bool dirent_name_is(const char *entry_name, size_t available, const char *name) {
    const char *end = memchr(entry_name, '\0', available);
    size_t expected = strlen(name);
    return end != NULL && (size_t)(end - entry_name) == expected && memcmp(entry_name, name, expected) == 0;
}

static bool parse_dirents(struct byte_span input, bool *saw_target, bool *saw_alias) {
    const size_t fixed_header = offsetof(struct linux_dirent64, name);
    if (input.length > input.capacity || (input.length != 0 && input.data == NULL)) return false;
    const unsigned char *bytes = input.data;
    size_t offset = 0;
    while (offset < input.length) {
        if (input.length - offset < fixed_header + 1) return false;
        unsigned short record_length;
        memcpy(&record_length, bytes + offset + offsetof(struct linux_dirent64, record_length),
               sizeof(record_length));
        if (record_length < fixed_header + 1 || (record_length % sizeof(uint64_t)) != 0 ||
            record_length > input.length - offset)
            return false;
        const char *name = (const char *)(bytes + offset + fixed_header);
        size_t name_capacity = record_length - fixed_header;
        if (memchr(name, '\0', name_capacity) == NULL) return false;
        if (saw_target != NULL && dirent_name_is(name, name_capacity, "target")) *saw_target = true;
        if (saw_alias != NULL && dirent_name_is(name, name_capacity, "alias")) *saw_alias = true;
        offset += record_length;
    }
    return true;
}

static void parser_fixture_results(bool *truncated_rejected, bool *crossing_rejected,
                                  bool *unterminated_rejected, bool *valid_accepted,
                                  bool *capacity_rejected) {
    const size_t fixed_header = offsetof(struct linux_dirent64, name);
    unsigned char truncated[offsetof(struct linux_dirent64, name)];
    unsigned char crossing[24] = {0};
    unsigned char unterminated[24];
    unsigned char valid[24] = {0};
    unsigned short record_length = sizeof(crossing) + sizeof(uint64_t);
    memset(truncated, 0, sizeof(truncated));
    memcpy(crossing + offsetof(struct linux_dirent64, record_length), &record_length, sizeof(record_length));
    memset(unterminated, 'x', sizeof(unterminated));
    record_length = sizeof(valid);
    memcpy(unterminated + offsetof(struct linux_dirent64, record_length), &record_length, sizeof(record_length));
    memcpy(valid + offsetof(struct linux_dirent64, record_length), &record_length, sizeof(record_length));
    valid[fixed_header] = '\0';

    bool target = false, alias = false;
    *truncated_rejected = !parse_dirents((struct byte_span){truncated, sizeof(truncated), sizeof(truncated)},
                                        &target, &alias);
    *crossing_rejected = !parse_dirents((struct byte_span){crossing, sizeof(crossing), sizeof(crossing)},
                                       &target, &alias);
    *unterminated_rejected = !parse_dirents((struct byte_span){unterminated, sizeof(unterminated), sizeof(unterminated)},
                                           &target, &alias);
    *valid_accepted = parse_dirents((struct byte_span){valid, sizeof(valid), sizeof(valid)}, &target, &alias);
    *capacity_rejected = !parse_dirents((struct byte_span){valid, sizeof(valid), sizeof(valid) - 1},
                                       &target, &alias);
}

struct vfs_path_result vfs_path_run(struct mounted_volume volume, vfs_path_emit_fn emit, void *context) {
    struct vfs_path_result result = {.emitted = 0, .error = VFS_PATH_SETUP_FAILED};
    char scratch[4096];
    int rootfd = -1, pathfd = -1, tmpfd = -1, treefd = -1, old_namespace_fd = -1;
    bool mounted_bind = false, mounted_tree = false, namespace_ready = false, namespace_created = false;
    char *made;

    if (volume.root == NULL || emit == NULL) return result;
    int scratch_length = snprintf(scratch, sizeof(scratch), "%s/.lc29-vfs-XXXXXX", volume.root);
    if (scratch_length < 0 || scratch_length >= (int)sizeof(scratch) - 64) return result;
    made = mkdtemp(scratch);
    if (made == NULL) return result;
    rootfd = open(made, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    if (rootfd < 0 || write_file(rootfd, "target") != 0 || symlinkat("target", rootfd, "alias") != 0 ||
        mkdirat(rootfd, "bind-source", 0700) != 0 || write_file(rootfd, "bind-source/target") != 0 ||
        mkdirat(rootfd, "bind-target", 0700) != 0 || mkdirat(rootfd, "tree-target", 0700) != 0) goto cleanup;
    result.error = VFS_PATH_OK;

    bool errno_preserved = emitter_preserves_errno();
    record(&result, emit, context, "emitter-errno", "preserved", errno_preserved, 0, errno_preserved);
    bool truncated_rejected, crossing_rejected, unterminated_rejected, valid_accepted, capacity_rejected;
    parser_fixture_results(&truncated_rejected, &crossing_rejected, &unterminated_rejected,
                           &valid_accepted, &capacity_rejected);
    record(&result, emit, context, "getdents-parser-bounds", "truncated-rejected", truncated_rejected, 0,
           truncated_rejected);
    record(&result, emit, context, "getdents-parser-bounds", "crossing-rejected", crossing_rejected, 0,
           crossing_rejected);
    record(&result, emit, context, "getdents-parser-bounds", "unterminated-rejected", unterminated_rejected, 0,
           unterminated_rejected);
    record(&result, emit, context, "getdents-parser-bounds", "valid-accepted", valid_accepted, 0,
           valid_accepted);
    record(&result, emit, context, "getdents-parser-bounds", "capacity-rejected", capacity_rejected, 0,
           capacity_rejected);

    struct open_how how = {.flags = O_RDONLY | O_CLOEXEC, .resolve = RESOLVE_BENEATH | RESOLVE_NO_MAGICLINKS};
    int fd = (int)syscall(SYS_openat2, rootfd, "target", &how, sizeof(how));
    int saved = fd < 0 ? errno : 0;
    record_fd_syscall(&result, emit, context, "openat2-contained", fd, saved);
    if (fd >= 0) close(fd);
    how.resolve = RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS;
    fd = (int)syscall(SYS_openat2, rootfd, "alias", &how, sizeof(how));
    saved = fd < 0 ? errno : 0;
    record_syscall(&result, emit, context, "openat2-symlink-policy", fd, saved, -1, ELOOP);
    if (fd >= 0) close(fd);

    pathfd = openat(rootfd, "target", O_PATH | O_CLOEXEC);
    saved = pathfd < 0 ? errno : 0;
    record_fd_syscall(&result, emit, context, "opath-open", pathfd, saved);
    if (pathfd >= 0) {
        char byte;
        struct stat st;
        errno = 0;
        ssize_t count = read(pathfd, &byte, 1);
        saved = count < 0 ? errno : 0;
        record_syscall(&result, emit, context, "opath-read", count < 0 ? -1 : count, saved, -1, EBADF);
        int stat_result = fstat(pathfd, &st);
        saved = stat_result < 0 ? errno : 0;
        record_syscall(&result, emit, context, "opath-stat", stat_result, saved, 0, 0);
        record(&result, emit, context, "opath-stat", "size", stat_result == 0 ? (long)st.st_size : -1,
               saved, stat_result == 0 && st.st_size == MARKER_LEN);
        close(pathfd); pathfd = -1;
    } else {
        int cause_errno = saved;
        record_unattempted(&result, emit, context, "opath-read", cause_errno);
        record_unattempted(&result, emit, context, "opath-stat", cause_errno);
        record(&result, emit, context, "opath-stat", "size", -1, cause_errno, false);
    }

    tmpfd = openat(rootfd, ".", O_TMPFILE | O_RDWR | O_CLOEXEC, 0600);
    saved = tmpfd < 0 ? errno : 0;
    record_fd_syscall(&result, emit, context, "tmpfile-open", tmpfd, saved);
    if (tmpfd >= 0) {
        struct stat st;
        ssize_t written = write(tmpfd, MARKER, MARKER_LEN);
        saved = written < 0 ? errno : 0;
        record_syscall(&result, emit, context, "tmpfile-write", written, saved, (long)MARKER_LEN, 0);
        int stat_result = fstat(tmpfd, &st);
        saved = stat_result < 0 ? errno : 0;
        record(&result, emit, context, "tmpfile-unlinked", "nlink", stat_result == 0 ? (long)st.st_nlink : -1, saved,
               stat_result == 0 && st.st_nlink == 0);
        record(&result, emit, context, "tmpfile-unlinked", "errno", saved, 0, saved == 0);
        record(&result, emit, context, "tmpfile-unlinked", "attempted", 1, 0, true);
        int link_result = linkat(tmpfd, "", rootfd, "tmpfile-linked", AT_EMPTY_PATH);
        saved = link_result < 0 ? errno : 0;
        record_syscall(&result, emit, context, "tmpfile-link", link_result, saved, 0, 0);
        if (link_result == 0) {
            int stat_result = fstat(tmpfd, &st);
            saved = stat_result < 0 ? errno : 0;
            record(&result, emit, context, "tmpfile-linked", "nlink", stat_result == 0 ? (long)st.st_nlink : -1,
                   saved, stat_result == 0 && st.st_nlink == 1);
            record(&result, emit, context, "tmpfile-linked", "errno", saved, 0, saved == 0);
            record(&result, emit, context, "tmpfile-linked", "attempted", 1, 0, true);
            int content_result = read_marker(rootfd, "tmpfile-linked");
            saved = content_result < 0 ? errno : 0;
            record_syscall(&result, emit, context, "tmpfile-linked-data", content_result, saved, 0, 0);
        } else {
            int cause_errno = saved;
            record(&result, emit, context, "tmpfile-linked", "nlink", -1, cause_errno, false);
            record(&result, emit, context, "tmpfile-linked", "errno", cause_errno, 0, false);
            record(&result, emit, context, "tmpfile-linked", "attempted", 0, 0, false);
            record_unattempted(&result, emit, context, "tmpfile-linked-data", cause_errno);
        }
        close(tmpfd); tmpfd = -1;
    } else {
        int cause_errno = saved;
        record_unattempted(&result, emit, context, "tmpfile-write", cause_errno);
        record(&result, emit, context, "tmpfile-unlinked", "nlink", -1, cause_errno, false);
        record(&result, emit, context, "tmpfile-unlinked", "errno", cause_errno, 0, false);
        record(&result, emit, context, "tmpfile-unlinked", "attempted", 0, 0, false);
        record_unattempted(&result, emit, context, "tmpfile-link", cause_errno);
        record(&result, emit, context, "tmpfile-linked", "nlink", -1, cause_errno, false);
        record(&result, emit, context, "tmpfile-linked", "errno", cause_errno, 0, false);
        record(&result, emit, context, "tmpfile-linked", "attempted", 0, 0, false);
        record_unattempted(&result, emit, context, "tmpfile-linked-data", cause_errno);
    }

    char link_target[32];
    ssize_t link_size = readlinkat(rootfd, "alias", link_target, sizeof(link_target));
    saved = link_size < 0 ? errno : 0;
    record_syscall(&result, emit, context, "symlink-readlink", link_size, saved, 6, 0);
    record(&result, emit, context, "symlink-readlink", "length", link_size, saved,
           link_size == (ssize_t)strlen("target") && memcmp(link_target, "target", strlen("target")) == 0);
    int follow_result = read_marker(rootfd, "alias");
    saved = follow_result < 0 ? errno : 0;
    record_syscall(&result, emit, context, "symlink-follow", follow_result, saved, 0, 0);

    struct statx sx;
    memset(&sx, 0, sizeof(sx));
    int sxret = (int)syscall(SYS_statx, rootfd, "target", 0, STATX_BASIC_STATS, &sx);
    saved = sxret < 0 ? errno : 0;
    record_syscall(&result, emit, context, "statx", sxret, saved, 0, 0);
    record(&result, emit, context, "statx-size", "value", sx.stx_size, 0,
           sxret == 0 && sx.stx_size == MARKER_LEN);

    int scanfd = openat(rootfd, ".", O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    saved = scanfd < 0 ? errno : 0;
    record_fd_syscall(&result, emit, context, "getdents-open", scanfd, saved);
    if (scanfd < 0) {
        int cause_errno = saved;
        record_unattempted(&result, emit, context, "getdents-eof", cause_errno);
        record(&result, emit, context, "getdents-target", "present", 0, cause_errno, false);
        record(&result, emit, context, "getdents-target", "attempted", 0, 0, false);
        record(&result, emit, context, "getdents-symlink", "present", 0, cause_errno, false);
        record(&result, emit, context, "getdents-symlink", "attempted", 0, 0, false);
        goto cleanup;
    }
    char dir_buffer[4096];
    bool saw_target = false, saw_alias = false;
    long dir_result;
    int dir_error = 0;
    do {
        dir_result = syscall(SYS_getdents64, scanfd, dir_buffer, sizeof(dir_buffer));
        if (dir_result < 0) { dir_error = errno; break; }
        if ((unsigned long)dir_result > sizeof(dir_buffer) ||
            !parse_dirents((struct byte_span){(const unsigned char *)dir_buffer,
                                             (size_t)dir_result, sizeof(dir_buffer)},
                           &saw_target, &saw_alias)) {
            dir_error = EIO;
            dir_result = -1;
            break;
        }
    } while (dir_result > 0);
    int scan_close = close(scanfd);
    if (scan_close < 0 && dir_error == 0) dir_error = errno;
    record_syscall(&result, emit, context, "getdents-eof", dir_result, dir_error, 0, 0);
    record(&result, emit, context, "getdents-target", "present", saw_target, dir_error, saw_target && dir_error == 0);
    record(&result, emit, context, "getdents-target", "attempted", 1, 0, true);
    record(&result, emit, context, "getdents-symlink", "present", saw_alias, dir_error, saw_alias && dir_error == 0);
    record(&result, emit, context, "getdents-symlink", "attempted", 1, 0, true);

    old_namespace_fd = open("/proc/self/ns/mnt", O_RDONLY | O_CLOEXEC);
    saved = old_namespace_fd < 0 ? errno : 0;
    int namespace_save_errno = saved;
    record_fd_syscall(&result, emit, context, "mount-namespace-save", old_namespace_fd, saved);
    int unshare_result = old_namespace_fd >= 0 ? unshare(CLONE_NEWNS) : -1;
    int unshare_errno = unshare_result < 0 ? errno : 0;
    saved = old_namespace_fd < 0 ? namespace_save_errno : unshare_errno;
    if (old_namespace_fd >= 0)
        record_syscall(&result, emit, context, "mount-namespace", unshare_result, saved, 0, 0);
    else
        record_unattempted(&result, emit, context, "mount-namespace", saved);
    namespace_created = unshare_result == 0;
    int private_result = namespace_created ? mount(NULL, "/", NULL, MS_REC | MS_PRIVATE, NULL) : -1;
    int private_errno = private_result < 0 ? (namespace_created ? errno : saved) : 0;
    saved = private_errno;
    if (namespace_created)
        record_syscall(&result, emit, context, "mount-propagation-private", private_result, saved, 0, 0);
    else
        record_unattempted(&result, emit, context, "mount-propagation-private", saved);
    namespace_ready = namespace_created && private_result == 0;
    if (namespace_ready) {
        char bind_target[4096];
        if (snprintf(bind_target, sizeof(bind_target), "%s/bind-target", made) < (int)sizeof(bind_target)) {
            char bind_source[4096];
            int bind_result = -1;
            if (snprintf(bind_source, sizeof(bind_source), "%s/bind-source", made) < (int)sizeof(bind_source))
                bind_result = mount(bind_source, bind_target, NULL, MS_BIND, NULL);
            else errno = ENAMETOOLONG;
            saved = bind_result < 0 ? errno : 0;
            record_syscall(&result, emit, context, "bind-mount", bind_result, saved, 0, 0);
            mounted_bind = bind_result == 0;
            if (mounted_bind) {
                char bind_file[4096];
                int visible = snprintf(bind_file, sizeof(bind_file), "%s/target", bind_target) < (int)sizeof(bind_file)
                    ? read_marker(AT_FDCWD, bind_file) : -1;
                saved = visible < 0 ? errno : 0;
                record_syscall(&result, emit, context, "bind-mount-visible", visible, saved, 0, 0);
            } else {
                record_unattempted(&result, emit, context, "bind-mount-visible", saved);
            }

            treefd = (int)syscall(SYS_open_tree, AT_FDCWD, bind_target, OPEN_TREE_CLONE | OPEN_TREE_CLOEXEC);
            saved = treefd < 0 ? errno : 0;
            record_fd_syscall(&result, emit, context, "open-tree", treefd, saved);
            if (treefd >= 0) {
                struct mount_attr attr = {.attr_set = MOUNT_ATTR_RDONLY};
                int attr_result = (int)syscall(SYS_mount_setattr, treefd, "", AT_EMPTY_PATH, &attr, sizeof(attr));
                saved = attr_result < 0 ? errno : 0;
                record_syscall(&result, emit, context, "mount-setattr", attr_result, saved, 0, 0);
                char tree_target[4096];
                int move_result = -1;
                if (snprintf(tree_target, sizeof(tree_target), "%s/tree-target", made) < (int)sizeof(tree_target))
                    move_result = (int)syscall(SYS_move_mount, treefd, "", AT_FDCWD, tree_target,
                                               MOVE_MOUNT_F_EMPTY_PATH);
                else errno = ENAMETOOLONG;
                saved = move_result < 0 ? errno : 0;
                record_syscall(&result, emit, context, "move-mount", move_result, saved, 0, 0);
                mounted_tree = move_result == 0;
                if (mounted_tree) {
                    char tree_file[4096];
                    int path_result = snprintf(tree_file, sizeof(tree_file), "%s/tree-target/target", made);
                    int readable = path_result >= 0 && path_result < (int)sizeof(tree_file)
                        ? read_marker(AT_FDCWD, tree_file) : -1;
                    saved = readable < 0 ? errno : 0;
                    record_syscall(&result, emit, context, "move-mount-readable", readable, saved, 0, 0);
                    int writefd = path_result >= 0 && path_result < (int)sizeof(tree_file)
                        ? open(tree_file, O_WRONLY | O_CLOEXEC) : -1;
                    saved = writefd < 0 ? errno : 0;
                    record_syscall(&result, emit, context, "mount-setattr-readonly", writefd < 0 ? -1 : 0, saved, -1, EROFS);
                    if (writefd >= 0) close(writefd);
                } else {
                    int cause_errno = saved;
                    record_unattempted(&result, emit, context, "move-mount-readable", cause_errno);
                    record_unattempted(&result, emit, context, "mount-setattr-readonly", cause_errno);
                }
            } else {
                int cause_errno = saved;
                record_unattempted(&result, emit, context, "mount-setattr", cause_errno);
                record_unattempted(&result, emit, context, "move-mount", cause_errno);
                record_unattempted(&result, emit, context, "move-mount-readable", cause_errno);
                record_unattempted(&result, emit, context, "mount-setattr-readonly", cause_errno);
            }
        }
    } else {
        int cause_errno = namespace_created ? private_errno : saved;
        record_unattempted(&result, emit, context, "bind-mount", cause_errno);
        record_unattempted(&result, emit, context, "bind-mount-visible", cause_errno);
        record_unattempted(&result, emit, context, "open-tree", cause_errno);
        record_unattempted(&result, emit, context, "mount-setattr", cause_errno);
        record_unattempted(&result, emit, context, "move-mount", cause_errno);
        record_unattempted(&result, emit, context, "move-mount-readable", cause_errno);
        record_unattempted(&result, emit, context, "mount-setattr-readonly", cause_errno);
        record_unattempted_cleanup(&result, emit, context, "move-mount-cleanup");
        record_unattempted_cleanup(&result, emit, context, "bind-mount-cleanup");
    }

cleanup:
    if (treefd >= 0) close(treefd);
    if (tmpfd >= 0) close(tmpfd);
    if (pathfd >= 0) close(pathfd);
    if (mounted_tree) {
        char target[4096];
        if (snprintf(target, sizeof(target), "%s/tree-target", scratch) < (int)sizeof(target)) {
            int unmount_result = umount2(target, 0);
            record_syscall(&result, emit, context, "move-mount-cleanup", unmount_result, unmount_result < 0 ? errno : 0, 0, 0);
            if (unmount_result < 0) result.error = VFS_PATH_CLEANUP_FAILED;
        } else result.error = VFS_PATH_CLEANUP_FAILED;
    } else if (namespace_ready) {
        record_unattempted_cleanup(&result, emit, context, "move-mount-cleanup");
    }
    if (mounted_bind) {
        char target[4096];
        if (snprintf(target, sizeof(target), "%s/bind-target", scratch) < (int)sizeof(target)) {
            int unmount_result = umount2(target, 0);
            record_syscall(&result, emit, context, "bind-mount-cleanup", unmount_result, unmount_result < 0 ? errno : 0, 0, 0);
            if (unmount_result < 0) result.error = VFS_PATH_CLEANUP_FAILED;
        } else result.error = VFS_PATH_CLEANUP_FAILED;
    } else if (namespace_ready) {
        record_unattempted_cleanup(&result, emit, context, "bind-mount-cleanup");
    }
    if (namespace_created && old_namespace_fd >= 0) {
        int restore_result = setns(old_namespace_fd, CLONE_NEWNS);
        saved = restore_result < 0 ? errno : 0;
        record_syscall(&result, emit, context, "mount-namespace-restore", restore_result, saved, 0, 0);
        if (restore_result != 0) result.error = VFS_PATH_CLEANUP_FAILED;
    }
    if (old_namespace_fd >= 0) {
        int close_result = close(old_namespace_fd);
        saved = close_result < 0 ? errno : 0;
        record_syscall(&result, emit, context, "mount-namespace-fd-close", close_result, saved, 0, 0);
        if (close_result != 0) result.error = VFS_PATH_CLEANUP_FAILED;
    }
    if (rootfd >= 0) {
        int cleanup_error = 0;
        const struct { const char *name; int flags; } removals[] = {
            {"tmpfile-linked", 0}, {"alias", 0}, {"target", 0},
            {"bind-source/target", 0}, {"bind-source", AT_REMOVEDIR},
            {"bind-target", AT_REMOVEDIR}, {"tree-target", AT_REMOVEDIR},
        };
        for (size_t i = 0; i < sizeof(removals) / sizeof(removals[0]); i++) {
            if (unlink_if_present(rootfd, removals[i].name, removals[i].flags) != 0 && cleanup_error == 0)
                cleanup_error = errno;
        }
        record_syscall(&result, emit, context, "cleanup-objects", cleanup_error == 0 ? 0 : -1,
                       cleanup_error, 0, 0);
        if (cleanup_error != 0) result.error = VFS_PATH_CLEANUP_FAILED;
        int close_result = close(rootfd);
        int close_error = close_result < 0 ? errno : 0;
        record_syscall(&result, emit, context, "cleanup-root-fd", close_result, close_error, 0, 0);
        if (close_result != 0) result.error = VFS_PATH_CLEANUP_FAILED;
    }
    if (made != NULL) {
        int remove_result = rmdir(made);
        saved = remove_result < 0 ? errno : 0;
        record_syscall(&result, emit, context, "cleanup-scratch", remove_result, saved, 0, 0);
        if (remove_result != 0 && result.error == VFS_PATH_OK) result.error = VFS_PATH_CLEANUP_FAILED;
    }
    return result;
}
