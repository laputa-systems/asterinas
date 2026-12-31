// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <arpa/inet.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/capability.h>
#include <linux/falloc.h>
#include <linux/fiemap.h>
#include <linux/netfilter.h>
#include <linux/netfilter/nf_tables.h>
#include <linux/netfilter/nfnetlink.h>
#include <linux/netlink.h>
#include <linux/sched.h>
#include <net/if.h>
#include <poll.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <sys/mman.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/syscall.h>
#include <sys/un.h>
#include <sys/xattr.h>
#include <sys/sysmacros.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

#include "apps.h"
#include "lifecycle.h"
#include "sync.h"
#include "clocks.h"
#include "diag.h"
#include "identity.h"
#include "tty.h"
#include "inet.h"
#include "reclaim.h"
#include "dirty-writeback.h"
#include "unix.h"
#include "locks-notify.h"
#include "memory.h"
#include "vfs-path.h"

#define SELFCHECK_CASE_ID "core.selfcheck"
#define ADAPTER_CASE_ID "core.adapter"
#define EXT2_CREATE_CASE_ID "ext2.create-read-write"
#define EXT2_SPARSE_CASE_ID "ext2.sparse-truncate"
#define EXT2_LINKS_CASE_ID "ext2.links-rename"
#define EXT2_PERMISSIONS_CASE_ID "ext2.permissions"
#define EXT2_REMOUNT_CASE_ID "ext2.sync-remount"
#define EXT2_ENOSPC_CASE_ID "ext2.enospc-fill"
#define EXT4_READ_CASE_ID "ext4.read"
#define EXT4_READ_CSUM_CASE_ID "ext4.read-csum"
#define EXT4_BAD_ROOT_CASE_ID "ext4.bad-root"
#define EXT4_BAD_ROOT_CSUM_CASE_ID "ext4.bad-root-csum"
#define EXT4_RECOVERY_CASE_ID "ext4.recover-marker"
#define EXT4_MULTIGROUP_CASE_ID "ext4.multi-group"
#define EXT4_SPARSE_CASE_ID "ext4.sparse"
#define EXT4_WRITE_CASE_ID "ext4.write"
#define EXT4_WRITE_READBACK_CASE_ID "ext4.write-linux-readback"
#define EXT4_ALLOC_CASE_ID "ext4.alloc"
#define EXT4_DIR_CASE_ID "ext4.dir"
#define EXT4_ORPHAN_CASE_ID "ext4.orphan"
#define EXT4_XATTR_CASE_ID "ext4.xattr"
#define EXT4_DURABILITY_CASE_ID "ext4.durability"
#define EXT4_ERRORS_CASE_ID "ext4.errors"
#define EXT4_OVERSIZED_SPARSE_CASE_ID "ext4.oversized-sparse-write"
#define FD_EVENTFD_CASE_ID "fd.eventfd"
#define FD_EPOLL_CASE_ID "fd.epoll"
#define FD_PIPE_CASE_ID "fd.pipe"
#define FD_LIFETIME_CASE_ID "fd.lifetime"
#define ERRORS_FSYNC_CASE_ID "errors.fsync"
#define ERRORS_FDATASYNC_CASE_ID "errors.fdatasync"
#define ERRORS_SYNCFS_CASE_ID "errors.syncfs"
#define ERRORS_MSYNC_CASE_ID "errors.msync"
#define BLOCK_IO_CASE_ID "block.partial-and-large-io"
#define BLOCK_FLUSH_CASE_ID "block.flush-error"
#define BLOCK_STALLED_CASE_ID "block.stalled-write"
#define PERSISTENCE_SYNCED_CASE_ID "persistence.synced"
#define PERSISTENCE_OMITTED_CASE_ID "persistence.omitted-sync"
#define INPUT_PATH "/qual/input.txt"
#define MISSING_PATH "/qual/no-such-file"
#define SERIAL_PATH "/dev/ttyS1"
#define ADAPTER_SERIAL "qual-lc06-adapter"
#define ADAPTER_MOUNT_POINT "/mnt/qualification"
#define ADAPTER_MARKER_PATH "/mnt/qualification/marker.txt"
#define ADAPTER_ROUNDTRIP_PATH "/mnt/qualification/probe-roundtrip.bin"
#define ADAPTER_ROUNDTRIP_TEXT "qc06-write\n"
#define ADAPTER_NETWORK_INTERFACE "eth0"
#define ADAPTER_WRITE_CACHE "write back"
#define XFS_JOURNAL_CHMOD_CASE_ID "xfs.journal-chmod"
#define XFS_JOURNAL_CHMOD_CUT_CASE_ID "xfs.journal-chmod-cut"
#define XFS_JOURNAL_READBACK_CASE_ID "xfs.journal-chmod-linux-readback"
#define XFS_JOURNAL_REOPEN_CASE_ID "xfs.journal-chmod-linux-clean"
#define XFS_JOURNAL_REOPEN_READBACK_CASE_ID "xfs.journal-chmod-linux-clean-readback"
#define XFS_JOURNAL_REFUSAL_CASE_ID "xfs.journal-refuse-unsupported-writes"
#define XFS_JOURNAL_ATTRIBUTES_CASE_ID "xfs.journal-attributes"
#define XFS_JOURNAL_ATTRIBUTES_READBACK_CASE_ID "xfs.journal-attributes-linux-readback"
#define XFS_JOURNAL_FLUSH_ERROR_CASE_ID "xfs.journal-chmod-flush-error"
#define XFS_DIR_CREATE_CASE_ID "xfs.dir-create"
#define XFS_DIR_CREATE_READBACK_CASE_ID "xfs.dir-create-linux-readback"
#define XFS_DIR_CREATE_CUT_CASE_ID "xfs.dir-create-cut"
#define XFS_DIR_CREATE_UNCOMMITTED_CASE_ID "xfs.dir-create-uncommitted"
#define XFS_DIR_CREATE_COMMITTED_CASE_ID "xfs.dir-create-committed"
#define XFS_DIR_NODES_CASE_ID "xfs.dir-nodes"
#define XFS_DIR_NODES_READBACK_CASE_ID "xfs.dir-nodes-linux-readback"
#define XFS_DIR_NODES_CUT_CASE_ID "xfs.dir-nodes-cut"
#define XFS_DIR_NODES_COMMITTED_CASE_ID "xfs.dir-nodes-committed"
#define XFS_DIR_REMOVE_CASE_ID "xfs.dir-remove"
#define XFS_DIR_REMOVE_READBACK_CASE_ID "xfs.dir-remove-linux-readback"
#define XFS_DIR_REMOVE_CUT_CASE_ID "xfs.dir-remove-cut"
#define XFS_DIR_REMOVE_COMMITTED_CASE_ID "xfs.dir-remove-committed"
#define XFS_DIR_RENAME_CASE_ID "xfs.dir-rename"
#define XFS_DIR_RENAME_READBACK_CASE_ID "xfs.dir-rename-linux-readback"
#define XFS_DIR_RENAME_CUT_CASE_ID "xfs.dir-rename-cut"
#define XFS_DIR_RENAME_COMMITTED_CASE_ID "xfs.dir-rename-committed"
#define XFS_OPS_XATTR_CASE_ID "xfs.ops-xattr"
#define XFS_OPS_XATTR_CUT_CASE_ID "xfs.ops-xattr-cut"
#define XFS_OPS_XATTR_UNCOMMITTED_CASE_ID "xfs.ops-xattr-uncommitted"
#define XFS_OPS_XATTR_COMMITTED_CASE_ID "xfs.ops-xattr-committed"
#define XFS_OPS_ACL_CASE_ID "xfs.ops-acl"
#define XFS_OPS_CAPABILITY_CASE_ID "xfs.ops-capability"
#define XFS_RECOVER_UNLINKED_CASE_ID "xfs.recover-unlinked"
#define XFS_JOURNAL_RECOVER_CASE_ID "xfs.journal-chmod-recover"
#define XFS_JOURNAL_CHECKPOINT_CASE_ID "xfs.journal-chmod-checkpoint"
#define XFS_JOURNAL_UNMOUNT_TORN_CASE_ID "xfs.journal-chmod-unmount-torn"
#define XFS_JOURNAL_AFTER_TEAR_CASE_ID "xfs.journal-chmod-after-tear"
#define XFS_ALLOC_WRITE_CASE_ID "xfs.alloc-write"
#define XFS_ALLOC_READBACK_CASE_ID "xfs.alloc-write-linux-readback"
#define XFS_ALLOC_ENOSPC_CASE_ID "xfs.alloc-enospc"
#define XFS_ALLOC_FLUSH_ERROR_CASE_ID "xfs.alloc-overwrite-flush-error"
#define XFS_ALLOC_APPEND_CUT_CASE_ID "xfs.alloc-append-cut"
#define XFS_ALLOC_UNCOMMITTED_CASE_ID "xfs.alloc-append-uncommitted"
#define XFS_ALLOC_COMMITTED_CASE_ID "xfs.alloc-append-committed"
#define XFS_ALLOC_TRUNCATE_CASE_ID "xfs.alloc-truncate"
#define XFS_ALLOC_TRUNCATE_READBACK_CASE_ID "xfs.alloc-truncate-linux-readback"
#define XFS_ALLOC_TRUNCATE_CUT_CASE_ID "xfs.alloc-truncate-cut"
#define XFS_ALLOC_TRUNCATE_UNCOMMITTED_CASE_ID "xfs.alloc-truncate-uncommitted"
#define XFS_ALLOC_TRUNCATE_COMMITTED_CASE_ID "xfs.alloc-truncate-committed"
#define XFS_ALLOC_FALLOC_CASE_ID "xfs.alloc-falloc"
#define XFS_ALLOC_FALLOC_READBACK_CASE_ID "xfs.alloc-falloc-linux-readback"
#define XFS_ALLOC_FALLOC_CUT_CASE_ID "xfs.alloc-falloc-cut"
#define XFS_ALLOC_FALLOC_UNCOMMITTED_CASE_ID "xfs.alloc-falloc-uncommitted"
#define XFS_ALLOC_FALLOC_COMMITTED_CASE_ID "xfs.alloc-falloc-committed"
#define XFS_ALLOC_PUNCH_CASE_ID "xfs.alloc-punch"
#define XFS_ALLOC_PUNCH_READBACK_CASE_ID "xfs.alloc-punch-linux-readback"
#define XFS_ALLOC_PUNCH_CUT_CASE_ID "xfs.alloc-punch-cut"
#define XFS_ALLOC_PUNCH_UNCOMMITTED_CASE_ID "xfs.alloc-punch-uncommitted"
#define XFS_ALLOC_PUNCH_COMMITTED_CASE_ID "xfs.alloc-punch-committed"
#define XFS_ALLOC_EXTENTS_CASE_ID "xfs.alloc-extents"
#define XFS_ALLOC_EXTENTS_READBACK_CASE_ID "xfs.alloc-extents-linux-readback"
#define XFS_ALLOC_EXTENTS_CUT_CASE_ID "xfs.alloc-extents-cut"
#define XFS_ALLOC_EXTENTS_UNCOMMITTED_CASE_ID "xfs.alloc-extents-uncommitted"
#define XFS_ALLOC_EXTENTS_COMMITTED_CASE_ID "xfs.alloc-extents-committed"
#define XFS_ALLOC_SHARED_CASE_ID "xfs.alloc-shared"
#define XFS_ALLOC_SHARED_READBACK_CASE_ID "xfs.alloc-shared-linux-readback"
#define XFS_ALLOC_SHARED_CUT_CASE_ID "xfs.alloc-shared-cut"
#define XFS_ALLOC_SHARED_UNCOMMITTED_CASE_ID "xfs.alloc-shared-uncommitted"
#define XFS_ALLOC_SHARED_COMMITTED_CASE_ID "xfs.alloc-shared-committed"
#define XFS_REFLINK_CLONE_CASE_ID "xfs.reflink-clone"
#define XFS_REFLINK_CLONE_READBACK_CASE_ID "xfs.reflink-clone-linux-readback"
#define XFS_REFLINK_CLONE_CUT_CASE_ID "xfs.reflink-clone-cut"
#define XFS_REFLINK_CLONE_UNCOMMITTED_CASE_ID "xfs.reflink-clone-uncommitted"
#define XFS_REFLINK_CLONE_COMMITTED_CASE_ID "xfs.reflink-clone-committed"
#define XFS_REFLINK_EXTENTS_CASE_ID "xfs.reflink-extents"
#define XFS_ALLOC_TREES_CASE_ID "xfs.alloc-trees"
#define XFS_ALLOC_TREES_READBACK_CASE_ID "xfs.alloc-trees-linux-readback"
#define XFS_ALLOC_TREES_CUT_CASE_ID "xfs.alloc-trees-cut"
#define XFS_ALLOC_TREES_UNCOMMITTED_CASE_ID "xfs.alloc-trees-uncommitted"
#define XFS_ALLOC_TREES_COMMITTED_CASE_ID "xfs.alloc-trees-committed"
#define XFS_JOURNAL_TORN_FIRST_PREFIX "xfs.journal-torn-first-"
#define XFS_JOURNAL_MARKER_PATH "/mnt/qualification/marker"
#define XFS_JOURNAL_ORIGINAL_MODE 0644
#define XFS_JOURNAL_MODE 0640
#define XFS_JOURNAL_REOPEN_MODE 04755
#define XFS_FIXTURE_EPOCH 946684800
#define SETUP_SUBTESTS 5
#define SETUP_ASSERTIONS 5

static int serial_fd = -1;
static bool omit_final_sync = false;
static unsigned long sequence = 0;
static char active_case_id[128] = SELFCHECK_CASE_ID;

static void diagnostic(const char *format, ...) {
    va_list arguments;
    va_start(arguments, format);
    fputs("qual-probe: ", stdout);
    vfprintf(stdout, format, arguments);
    fputc('\n', stdout);
    fflush(stdout);
    va_end(arguments);
}

static bool write_all(int fd, const char *data, size_t length) {
    while (length > 0) {
        ssize_t written = write(fd, data, length);
        if (written < 0) {
            if (errno == EINTR) {
                continue;
            }
            return false;
        }
        data += written;
        length -= (size_t)written;
    }
    return true;
}

static void emit_record(const char *record) {
    if (serial_fd < 0) {
        return;
    }
    if (!write_all(serial_fd, record, strlen(record))) {
        diagnostic("failed to write result record: %s", strerror(errno));
    }
}

static void common_fields(char *buffer, size_t size, const char *run_id, const char *nonce,
                          const char *manifest_hash, const char *payload_hash) {
    sequence += 1;
    snprintf(buffer, size,
             "\"case_id\":\"%s\",\"sequence\":%lu,\"manifest_hash\":\"%s\",\"payload_hash\":\"%s\",\"emitted_at\":%ld",
             active_case_id, sequence, manifest_hash, payload_hash, (long)time(NULL));
    (void)run_id;
    (void)nonce;
}

static void emit_start(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    char fields[1024];
    char line[1400];
    common_fields(fields, sizeof(fields), run_id, nonce, manifest_hash, payload_hash);
    snprintf(line, sizeof(line), "QUAL %s %s {%s,\"kind\":\"start\"}\n", run_id, nonce, fields);
    emit_record(line);
}

static void emit_string_named(const char *run_id, const char *nonce, const char *manifest_hash,
                              const char *payload_hash, const char *subtest, const char *assertion_id,
                              const char *value, bool passed) {
    char fields[1024];
    char line[1800];
    common_fields(fields, sizeof(fields), run_id, nonce, manifest_hash, payload_hash);
    snprintf(line, sizeof(line),
             "QUAL %s %s {%s,\"kind\":\"subtest\",\"subtest\":\"%s\",\"status\":\"%s\",\"assertions\":[{\"id\":\"%s\",\"value\":\"%s\"}]}\n",
             run_id, nonce, fields, subtest, passed ? "pass" : "fail", assertion_id, value);
    emit_record(line);
}

static void emit_bytes_named(const char *run_id, const char *nonce, const char *manifest_hash,
                             const char *payload_hash, const char *subtest, const char *assertion_id,
                             const char *value, bool passed) {
    emit_string_named(run_id, nonce, manifest_hash, payload_hash, subtest, assertion_id, value, passed);
}

static void emit_text_named(const char *run_id, const char *nonce, const char *manifest_hash,
                            const char *payload_hash, const char *subtest, const char *assertion_id,
                            const char *value, bool passed) {
    emit_string_named(run_id, nonce, manifest_hash, payload_hash, subtest, assertion_id, value, passed);
}

static void emit_permission_named(const char *run_id, const char *nonce, const char *manifest_hash,
                                  const char *payload_hash, const char *subtest, const char *assertion_id,
                                  const char *value, bool passed) {
    emit_string_named(run_id, nonce, manifest_hash, payload_hash, subtest, assertion_id, value, passed);
}

static void emit_integer_named(const char *run_id, const char *nonce, const char *manifest_hash,
                                const char *payload_hash, const char *subtest, const char *assertion_id,
                                long value, bool passed) {
    char fields[1024];
    char line[1800];
    common_fields(fields, sizeof(fields), run_id, nonce, manifest_hash, payload_hash);
    snprintf(line, sizeof(line),
             "QUAL %s %s {%s,\"kind\":\"subtest\",\"subtest\":\"%s\",\"status\":\"%s\",\"assertions\":[{\"id\":\"%s\",\"value\":%ld}]}\n",
             run_id, nonce, fields, subtest, passed ? "pass" : "fail", assertion_id, value);
    emit_record(line);
}

static void emit_errno_named(const char *run_id, const char *nonce, const char *manifest_hash,
                             const char *payload_hash, const char *subtest, const char *assertion_id,
                             long value, bool passed) {
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, subtest, assertion_id, value, passed);
}

static void emit_errno_subtest(const char *run_id, const char *nonce, const char *manifest_hash,
                               const char *payload_hash, int value, bool passed) {
    char fields[1024];
    char line[1600];
    common_fields(fields, sizeof(fields), run_id, nonce, manifest_hash, payload_hash);
    snprintf(line, sizeof(line),
             "QUAL %s %s {%s,\"kind\":\"subtest\",\"subtest\":\"errno-on-failure\",\"status\":\"%s\",\"assertions\":[{\"id\":\"errno\",\"value\":%d}]}\n",
             run_id, nonce, fields, passed ? "pass" : "fail", value);
    emit_record(line);
}

static void emit_bytes_subtest(const char *run_id, const char *nonce, const char *manifest_hash,
                               const char *payload_hash, const char *value, bool passed) {
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "read-fixed-input", "bytes", value, passed);
}

static void emit_permission_subtest(const char *run_id, const char *nonce, const char *manifest_hash,
                                    const char *payload_hash, const char *value, bool passed) {
    char fields[1024];
    char line[1600];
    common_fields(fields, sizeof(fields), run_id, nonce, manifest_hash, payload_hash);
    snprintf(line, sizeof(line),
             "QUAL %s %s {%s,\"kind\":\"subtest\",\"subtest\":\"dev-null-write\",\"status\":\"%s\",\"assertions\":[{\"id\":\"permission\",\"value\":\"%s\"}]}\n",
             run_id, nonce, fields, passed ? "pass" : "fail", value);
    emit_record(line);
}

static void emit_final(const char *run_id, const char *nonce, const char *manifest_hash,
                       const char *payload_hash, bool passed, int subtests_completed, int assertions_completed) {
    char fields[1024];
    char line[1800];
    common_fields(fields, sizeof(fields), run_id, nonce, manifest_hash, payload_hash);
    snprintf(line, sizeof(line),
             "QUAL %s %s {%s,\"kind\":\"final\",\"status\":\"%s\",\"subtests_completed\":%d,\"assertions_completed\":%d,\"artifacts\":[]}\n",
             run_id, nonce, fields, passed ? "pass" : "fail", subtests_completed, assertions_completed);
    emit_record(line);
    if (serial_fd >= 0) {
        tcdrain(serial_fd);
    }
}

static void copy_value(const char *start, size_t length, char *output, size_t output_size) {
    size_t copied = length < output_size - 1 ? length : output_size - 1;
    memcpy(output, start, copied);
    output[copied] = '\0';
}

static void parse_cmdline(char *cmdline, char *run_id, size_t run_id_size,
                          char *nonce, size_t nonce_size,
                          char *manifest_hash, size_t manifest_hash_size,
                          char *payload_hash, size_t payload_hash_size,
                          char *control, size_t control_size,
                          char *case_id, size_t case_id_size) {
    run_id[0] = '\0';
    nonce[0] = '\0';
    manifest_hash[0] = '\0';
    payload_hash[0] = '\0';
    strcpy(control, "none");
    strcpy(case_id, SELFCHECK_CASE_ID);
    char *save = NULL;
    for (char *token = strtok_r(cmdline, " \t\r\n", &save); token != NULL; token = strtok_r(NULL, " \t\r\n", &save)) {
        struct parameter {
            const char *name;
            char *output;
            size_t size;
        } parameters[] = {
            {"qual.run_id=", run_id, run_id_size},
            {"qual.nonce=", nonce, nonce_size},
            {"qual.manifest_hash=", manifest_hash, manifest_hash_size},
            {"qual.payload_hash=", payload_hash, payload_hash_size},
            {"qual.control=", control, control_size},
            {"qual.case_id=", case_id, case_id_size},
        };
        for (size_t index = 0; index < sizeof(parameters) / sizeof(parameters[0]); index += 1) {
            size_t prefix = strlen(parameters[index].name);
            if (strncmp(token, parameters[index].name, prefix) == 0) {
                copy_value(token + prefix, strlen(token + prefix), parameters[index].output, parameters[index].size);
            }
        }
    }
}

static bool read_cmdline(char *buffer, size_t size) {
    mkdir("/proc", 0555);
    if (mount("proc", "/proc", "proc", 0, NULL) != 0 && errno != EBUSY) {
        diagnostic("proc mount failed: %s", strerror(errno));
    }
    int fd = open("/proc/cmdline", O_RDONLY);
    if (fd < 0) {
        diagnostic("open /proc/cmdline failed: %s", strerror(errno));
        return false;
    }
    ssize_t amount = read(fd, buffer, size - 1);
    close(fd);
    if (amount < 0) {
        diagnostic("read /proc/cmdline failed: %s", strerror(errno));
        return false;
    }
    buffer[amount] = '\0';
    return true;
}

static int open_result_serial(void) {
    int fd = open(SERIAL_PATH, O_WRONLY | O_NOCTTY | O_NONBLOCK);
    if (fd < 0 && errno == ENOENT) {
        mknod(SERIAL_PATH, S_IFCHR | 0600, makedev(4, 65));
        fd = open(SERIAL_PATH, O_WRONLY | O_NOCTTY | O_NONBLOCK);
    }
    if (fd < 0) {
        diagnostic("open " SERIAL_PATH " failed: %s", strerror(errno));
        return -1;
    }
    int flags = fcntl(fd, F_GETFL);
    if (flags >= 0) {
        fcntl(fd, F_SETFL, flags & ~O_NONBLOCK);
    }
    struct termios settings;
    if (tcgetattr(fd, &settings) == 0) {
        settings.c_oflag &= (tcflag_t)~OPOST;
        tcsetattr(fd, TCSANOW, &settings);
    }
    return fd;
}

static void base64_encode(const unsigned char *input, size_t length, char *output, size_t output_size) {
    static const char alphabet[] = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    size_t out = 0;
    for (size_t index = 0; index < length && out + 4 < output_size; index += 3) {
        unsigned int first = input[index];
        unsigned int second = index + 1 < length ? input[index + 1] : 0;
        unsigned int third = index + 2 < length ? input[index + 2] : 0;
        output[out++] = alphabet[first >> 2];
        output[out++] = alphabet[((first & 3) << 4) | (second >> 4)];
        output[out++] = index + 1 < length ? alphabet[((second & 15) << 2) | (third >> 6)] : '=';
        output[out++] = index + 2 < length ? alphabet[third & 63] : '=';
    }
    output[out] = '\0';
}

static int probe_missing_errno(void) {
    errno = 0;
    int fd = open(MISSING_PATH, O_RDONLY);
    if (fd >= 0) {
        close(fd);
        return 0;
    }
    return errno;
}

static size_t probe_input_bytes(char *encoded, size_t encoded_size) {
    unsigned char data[128];
    int fd = open(INPUT_PATH, O_RDONLY);
    if (fd < 0) {
        diagnostic("open input failed: %s", strerror(errno));
        base64_encode((const unsigned char *)"", 0, encoded, encoded_size);
        return 0;
    }
    ssize_t amount = read(fd, data, sizeof(data));
    close(fd);
    if (amount < 0) {
        diagnostic("read input failed: %s", strerror(errno));
        amount = 0;
    }
    base64_encode(data, (size_t)amount, encoded, encoded_size);
    return (size_t)amount;
}

static bool probe_dev_null_write(void) {
    int fd = open("/dev/null", O_WRONLY);
    if (fd < 0) {
        diagnostic("open /dev/null failed: %s", strerror(errno));
        return false;
    }
    ssize_t written = write(fd, "q", 1);
    int saved_errno = errno;
    close(fd);
    if (written != 1) {
        diagnostic("write /dev/null failed: %s", strerror(saved_errno));
        return false;
    }
    return true;
}

static size_t read_file_bytes(const char *path, unsigned char *data, size_t capacity) {
    int fd = open(path, O_RDONLY);
    if (fd < 0) {
        return 0;
    }
    ssize_t amount = read(fd, data, capacity);
    close(fd);
    return amount < 0 ? 0 : (size_t)amount;
}

static bool read_first_line(const char *path, char *output, size_t output_size) {
    unsigned char data[256];
    size_t amount = read_file_bytes(path, data, sizeof(data) - 1);
    if (amount == 0) {
        output[0] = '\0';
        return false;
    }
    data[amount] = '\0';
    size_t length = strcspn((const char *)data, "\r\n");
    copy_value((const char *)data, length, output, output_size);
    return true;
}

static bool write_file_bytes(const char *path, const char *data, size_t length) {
    int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd < 0) {
        return false;
    }
    bool written = write_all(fd, data, length);
    bool synced = fsync(fd) == 0;
    if (close(fd) != 0) {
        synced = false;
    }
    return written && synced;
}

static void mount_sysfs(void) {
    mkdir("/sys", 0555);
    if (mount("sysfs", "/sys", "sysfs", 0, NULL) != 0 && errno != EBUSY) {
        diagnostic("sysfs mount failed: %s", strerror(errno));
    }
}


static const char *block_sysfs_root(void) {
    struct stat status;
    if (stat("/sys/block", &status) == 0) {
        return "/sys/block";
    }
    return "/sys/class/block";
}

static bool read_serial_candidate(const char *path, const char *expected, char *serial, size_t serial_size) {
    char value[128];
    if (!read_first_line(path, value, sizeof(value))) {
        return false;
    }
    if (serial[0] == '\0') {
        copy_value(value, strlen(value), serial, serial_size);
    }
    return strcmp(value, expected) == 0;
}

static bool find_adapter_disk(char *device_name, size_t device_name_size, char *serial, size_t serial_size) {
    DIR *directory = opendir(block_sysfs_root());
    if (directory == NULL) {
        diagnostic("open block sysfs failed: %s", strerror(errno));
        return false;
    }
    bool found = false;
    serial[0] = '\0';
    struct dirent *entry;
    while ((entry = readdir(directory)) != NULL && !found) {
        if (entry->d_name[0] == '.') {
            continue;
        }
        char path[256];
        snprintf(path, sizeof(path), "%s/%s/serial", block_sysfs_root(), entry->d_name);
        bool matches = read_serial_candidate(path, ADAPTER_SERIAL, serial, serial_size);
        if (!matches) {
            snprintf(path, sizeof(path), "%s/%s/device/serial", block_sysfs_root(), entry->d_name);
            matches = read_serial_candidate(path, ADAPTER_SERIAL, serial, serial_size);
        }
        if (matches) {
            copy_value(entry->d_name, strlen(entry->d_name), device_name, device_name_size);
            copy_value(ADAPTER_SERIAL, strlen(ADAPTER_SERIAL), serial, serial_size);
            found = true;
        }
    }
    closedir(directory);
    return found;
}

static bool ensure_device_node(const char *device_name, char *device_path, size_t device_path_size) {
    char sysdev[256];
    char major_minor[64];
    unsigned int major_number = 0;
    unsigned int minor_number = 0;
    snprintf(sysdev, sizeof(sysdev), "%s/%s/dev", block_sysfs_root(), device_name);
    if (!read_first_line(sysdev, major_minor, sizeof(major_minor)) || sscanf(major_minor, "%u:%u", &major_number, &minor_number) != 2) {
        diagnostic("could not resolve device number for %s", device_name);
        return false;
    }
    snprintf(device_path, device_path_size, "/dev/%s", device_name);
    struct stat status;
    if (stat(device_path, &status) != 0) {
        if (mknod(device_path, S_IFBLK | 0600, makedev(major_number, minor_number)) != 0) {
            diagnostic("mknod %s failed: %s", device_path, strerror(errno));
            return false;
        }
    }
    return true;
}

static void drop_sys_admin_capability(void) {
    struct __user_cap_header_struct header;
    struct __user_cap_data_struct data[2];
    memset(&header, 0, sizeof(header));
    memset(data, 0, sizeof(data));
    header.version = _LINUX_CAPABILITY_VERSION_3;
    if (syscall(SYS_capget, &header, data) != 0) {
        diagnostic("capget failed: %s", strerror(errno));
        return;
    }
    unsigned int index = CAP_SYS_ADMIN / 32;
    unsigned int mask = 1U << (CAP_SYS_ADMIN % 32);
    data[index].effective &= ~mask;
    data[index].permitted &= ~mask;
    data[index].inheritable &= ~mask;
    if (syscall(SYS_capset, &header, data) != 0) {
        diagnostic("capset failed: %s", strerror(errno));
    } else {
        diagnostic("dropped CAP_SYS_ADMIN");
    }
}



struct storage_setup {
    char device_name[64];
    char serial[128];
    char write_cache[128];
    char filesystem[64];
    char device_path[128];
    int mount_errno;
    int uid;
    bool disk_found;
    bool cache_ok;
    bool privilege_ok;
    bool mounted;
};

static bool have_sys_admin(void) {
    struct __user_cap_header_struct header;
    struct __user_cap_data_struct data[2];
    memset(&header, 0, sizeof(header));
    memset(data, 0, sizeof(data));
    header.version = _LINUX_CAPABILITY_VERSION_3;
    if (syscall(SYS_capget, &header, data) != 0) {
        diagnostic("capget failed: %s", strerror(errno));
        return false;
    }
    unsigned int index = CAP_SYS_ADMIN / 32;
    unsigned int mask = 1U << (CAP_SYS_ADMIN % 32);
    return (data[index].effective & mask) != 0;
}

static void read_mount_filesystem(char *output, size_t output_size) {
    output[0] = '\0';
    int fd = open("/proc/mounts", O_RDONLY);
    if (fd < 0) {
        diagnostic("open /proc/mounts failed: %s", strerror(errno));
        return;
    }
    char buffer[8192];
    ssize_t amount = read(fd, buffer, sizeof(buffer) - 1);
    close(fd);
    if (amount < 0) {
        return;
    }
    buffer[amount] = '\0';
    for (char *line = strtok(buffer, "\n"); line != NULL; line = strtok(NULL, "\n")) {
        char source[256];
        char mount_point[256];
        char filesystem[64];
        if (sscanf(line, "%255s %255s %63s", source, mount_point, filesystem) == 3 &&
            strcmp(mount_point, ADAPTER_MOUNT_POINT) == 0) {
            copy_value(filesystem, strlen(filesystem), output, output_size);
            return;
        }
    }
}

static bool is_ext4_alloc_matrix_case(void) {
    return strcmp(active_case_id, "ext4.alloc-truncate") == 0 ||
           strcmp(active_case_id, "ext4.alloc-extend") == 0 ||
           strcmp(active_case_id, "ext4.alloc-boundary") == 0 ||
           strcmp(active_case_id, "ext4.alloc-depth") == 0 ||
           strcmp(active_case_id, "ext4.alloc-unwritten") == 0 ||
           strcmp(active_case_id, "ext4.alloc-enospc") == 0;
}

static bool is_xfs_journal_writer_case(void) {
    return strcmp(active_case_id, XFS_JOURNAL_CHMOD_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_JOURNAL_CHMOD_CUT_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_JOURNAL_REOPEN_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_JOURNAL_AFTER_TEAR_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_JOURNAL_REFUSAL_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_JOURNAL_ATTRIBUTES_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_JOURNAL_FLUSH_ERROR_CASE_ID) == 0;
}

static bool is_xfs_alloc_writer_case(void) {
    return strcmp(active_case_id, XFS_ALLOC_WRITE_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_ALLOC_ENOSPC_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_ALLOC_FLUSH_ERROR_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_ALLOC_APPEND_CUT_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_ALLOC_TRUNCATE_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_ALLOC_TRUNCATE_CUT_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_ALLOC_FALLOC_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_ALLOC_FALLOC_CUT_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_ALLOC_PUNCH_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_ALLOC_PUNCH_CUT_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_ALLOC_EXTENTS_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_ALLOC_EXTENTS_CUT_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_ALLOC_SHARED_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_ALLOC_SHARED_CUT_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_ALLOC_TREES_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_ALLOC_TREES_CUT_CASE_ID) == 0;
}

static bool is_xfs_dir_writer_case(void) {
    return strcmp(active_case_id, XFS_DIR_CREATE_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_DIR_CREATE_CUT_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_DIR_NODES_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_DIR_NODES_CUT_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_DIR_REMOVE_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_DIR_REMOVE_CUT_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_DIR_RENAME_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_DIR_RENAME_CUT_CASE_ID) == 0;
}

static bool is_xfs_ops_writer_case(void) {
    return strcmp(active_case_id, XFS_OPS_XATTR_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_OPS_XATTR_CUT_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_OPS_ACL_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_OPS_CAPABILITY_CASE_ID) == 0;
}

static bool is_xfs_reflink_writer_case(void) {
    return strcmp(active_case_id, XFS_REFLINK_CLONE_CASE_ID) == 0 || strcmp(active_case_id, XFS_REFLINK_CLONE_CUT_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_REFLINK_EXTENTS_CASE_ID) == 0;
}

static bool is_xfs_journal_torn_first_case(void) {
    return strncmp(active_case_id, XFS_JOURNAL_TORN_FIRST_PREFIX, sizeof(XFS_JOURNAL_TORN_FIRST_PREFIX) - 1) == 0;
}

static bool is_xfs_journal_reader_case(void) {
    return strcmp(active_case_id, XFS_JOURNAL_READBACK_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_JOURNAL_REOPEN_READBACK_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_JOURNAL_RECOVER_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_JOURNAL_CHECKPOINT_CASE_ID) == 0 ||
           strcmp(active_case_id, XFS_JOURNAL_UNMOUNT_TORN_CASE_ID) == 0 ||
           is_xfs_journal_torn_first_case();
}

static bool is_ext4_dir_matrix_case(void) {
    return strncmp(active_case_id, "ext4.dir-", 9) == 0;
}

static bool is_ext4_ops_case(void) {
    return strncmp(active_case_id, "ext4.ops-", 9) == 0;
}

static bool is_ext4_ops_readback_case(void) {
    return strncmp(active_case_id, "ext4.ops-readback-", 18) == 0;
}

static bool is_xfs_ops_readback_case(void) {
    return strncmp(active_case_id, "xfs.ops-readback-", 17) == 0;
}

static bool is_ext4_case(void) {
    return is_ext4_ops_case() || is_ext4_dir_matrix_case() || is_ext4_alloc_matrix_case() ||
           strcmp(active_case_id, EXT4_READ_CASE_ID) == 0 ||
           strcmp(active_case_id, EXT4_READ_CSUM_CASE_ID) == 0 ||
           strcmp(active_case_id, EXT4_BAD_ROOT_CASE_ID) == 0 ||
           strcmp(active_case_id, EXT4_BAD_ROOT_CSUM_CASE_ID) == 0 ||
           strcmp(active_case_id, EXT4_RECOVERY_CASE_ID) == 0 ||
           strcmp(active_case_id, EXT4_MULTIGROUP_CASE_ID) == 0 ||
           strcmp(active_case_id, EXT4_SPARSE_CASE_ID) == 0 ||
           strcmp(active_case_id, EXT4_WRITE_CASE_ID) == 0 ||
           strcmp(active_case_id, EXT4_WRITE_READBACK_CASE_ID) == 0 ||
           strcmp(active_case_id, "ext4.readback-dir") == 0 ||
           strcmp(active_case_id, "ext4.readback-xattr") == 0 ||
           strcmp(active_case_id, EXT4_ALLOC_CASE_ID) == 0 ||
           strcmp(active_case_id, EXT4_DIR_CASE_ID) == 0 ||
           strcmp(active_case_id, EXT4_ORPHAN_CASE_ID) == 0 ||
           strcmp(active_case_id, EXT4_XATTR_CASE_ID) == 0 ||
           strcmp(active_case_id, EXT4_DURABILITY_CASE_ID) == 0 ||
           strcmp(active_case_id, EXT4_ERRORS_CASE_ID) == 0 ||
           strcmp(active_case_id, EXT4_OVERSIZED_SPARSE_CASE_ID) == 0;
}

static const char *expected_mount_filesystem(void) {
    if (strncmp(active_case_id, "xfs.", 4) == 0) return "xfs";
    return is_ext4_case() ? "ext4" : "ext2";
}

static bool setup_storage_device(struct storage_setup *setup) {
    memset(setup, 0, sizeof(*setup));
    setup->mount_errno = ENODEV;
    setup->uid = (int)getuid();
    mount_sysfs();
    setup->disk_found = find_adapter_disk(setup->device_name, sizeof(setup->device_name),
                                          setup->serial, sizeof(setup->serial));
    if (!setup->disk_found) {
        diagnostic("scratch disk with the manifest serial was not found");
        return false;
    }
    char cache_path[256];
    snprintf(cache_path, sizeof(cache_path), "%s/%s/queue/write_cache", block_sysfs_root(), setup->device_name);
    read_first_line(cache_path, setup->write_cache, sizeof(setup->write_cache));
    setup->cache_ok = strcmp(setup->write_cache, ADAPTER_WRITE_CACHE) == 0;
    if (!setup->cache_ok) {
        diagnostic("scratch disk write cache is %s, expected %s", setup->write_cache, ADAPTER_WRITE_CACHE);
    }
    setup->privilege_ok = setup->uid == 0 && have_sys_admin();
    if (!setup->privilege_ok) {
        diagnostic("required guest privilege is unavailable: uid=%d", setup->uid);
    }
    return ensure_device_node(setup->device_name, setup->device_path, sizeof(setup->device_path));
}

static void mount_storage_volume(struct storage_setup *setup, int mount_flags) {
    if (!setup_storage_device(setup)) {
        return;
    }
    mkdir("/mnt", 0555);
    mkdir(ADAPTER_MOUNT_POINT, 0555);
    if (mount(setup->device_path, ADAPTER_MOUNT_POINT, expected_mount_filesystem(), mount_flags, NULL) != 0) {
        setup->mount_errno = errno;
        diagnostic("filesystem mount failed: errno=%d (%s)", setup->mount_errno, strerror(setup->mount_errno));
        return;
    }
    setup->mounted = true;
    read_mount_filesystem(setup->filesystem, sizeof(setup->filesystem));
}

static void setup_storage_volume(struct storage_setup *setup) {
    int mount_flags =
        ((strncmp(active_case_id, "xfs.", 4) == 0 && strcmp(active_case_id, "xfs.bad-agf") != 0 && strcmp(active_case_id, "xfs.read-write") != 0 && !is_xfs_journal_writer_case() && !is_xfs_alloc_writer_case() && !is_xfs_dir_writer_case() && !is_xfs_ops_writer_case() && !is_xfs_reflink_writer_case()) || (is_ext4_case() && (!is_ext4_ops_case() || is_ext4_ops_readback_case()) && !is_ext4_dir_matrix_case() && !is_ext4_alloc_matrix_case() && strcmp(active_case_id, EXT4_WRITE_CASE_ID) != 0 &&
         strcmp(active_case_id, EXT4_ALLOC_CASE_ID) != 0 &&
         strcmp(active_case_id, EXT4_DIR_CASE_ID) != 0 &&
         strcmp(active_case_id, EXT4_ORPHAN_CASE_ID) != 0 &&
         strcmp(active_case_id, EXT4_XATTR_CASE_ID) != 0 &&
         strcmp(active_case_id, EXT4_DURABILITY_CASE_ID) != 0 &&
         strcmp(active_case_id, EXT4_ERRORS_CASE_ID) != 0 &&
         strcmp(active_case_id, EXT4_OVERSIZED_SPARSE_CASE_ID) != 0)) ? MS_RDONLY : 0;
    mount_storage_volume(setup, mount_flags);
}

static bool storage_setup_ok(const struct storage_setup *setup) {
    return setup->disk_found && strcmp(setup->serial, ADAPTER_SERIAL) == 0 && setup->cache_ok &&
           setup->privilege_ok && setup->mounted &&
           strcmp(setup->filesystem, expected_mount_filesystem()) == 0;
}

static void emit_setup_observations(const char *run_id, const char *nonce, const char *manifest_hash,
                                    const char *payload_hash, const struct storage_setup *setup) {
    bool serial_ok = strcmp(setup->serial, ADAPTER_SERIAL) == 0;
    bool cache_ok = strcmp(setup->write_cache, ADAPTER_WRITE_CACHE) == 0;
    bool filesystem_ok = strcmp(setup->filesystem, expected_mount_filesystem()) == 0;
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "setup-disk-identity", "serial", setup->serial, serial_ok);
    emit_text_named(run_id, nonce, manifest_hash, payload_hash, "setup-write-cache", "mode", setup->write_cache, cache_ok);
    emit_text_named(run_id, nonce, manifest_hash, payload_hash, "setup-filesystem", "filesystem", setup->filesystem, filesystem_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "setup-mount", "result", setup->mounted ? 0 : -1, setup->mounted);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "setup-privilege", "uid", setup->uid, setup->privilege_ok);
}

static bool begin_storage_case(const char *run_id, const char *nonce, const char *manifest_hash,
                               const char *payload_hash, struct storage_setup *setup) {
    setup_storage_volume(setup);
    emit_setup_observations(run_id, nonce, manifest_hash, payload_hash, setup);
    bool ok = storage_setup_ok(setup);
    if (!ok) {
        diagnostic("storage setup failed; operation assertions are not exercised");
    }
    return ok;
}

static void unmount_adapter_volume(void) {
    if (!omit_final_sync) {
        sync();
    }
    if (umount(ADAPTER_MOUNT_POINT) != 0) {
        diagnostic("ext2 umount failed: %s", strerror(errno));
    }
}

static bool read_all(int fd, char *data, size_t length) {
    while (length > 0) {
        ssize_t amount = read(fd, data, length);
        if (amount < 0) {
            if (errno == EINTR) {
                continue;
            }
            return false;
        }
        if (amount == 0) {
            return false;
        }
        data += amount;
        length -= (size_t)amount;
    }
    return true;
}

static size_t read_file_base64(const char *path, char *encoded, size_t encoded_size) {
    unsigned char data[256];
    size_t amount = read_file_bytes(path, data, sizeof(data));
    base64_encode(data, amount, encoded, encoded_size);
    return amount;
}

static size_t read_at_base64(int fd, off_t offset, size_t length, char *encoded, size_t encoded_size) {
    unsigned char data[64];
    if (length > sizeof(data)) {
        encoded[0] = '\0';
        return 0;
    }
    ssize_t amount = pread(fd, data, length, offset);
    if (amount < 0) {
        amount = 0;
    }
    base64_encode(data, (size_t)amount, encoded, encoded_size);
    return (size_t)amount;
}

static void make_case_directory(const char *path) {
    if (mkdir(path, 0755) != 0) {
        diagnostic("mkdir %s failed: %s", path, strerror(errno));
    }
}

static void run_ext4_file_case(const char *run_id, const char *nonce, const char *manifest_hash,
                               const char *payload_hash, const char *name, const char *expected_b64,
                               long expected_size, bool check_sparse_tail) {
    char path[256];
    snprintf(path, sizeof(path), "%s/%s", ADAPTER_MOUNT_POINT, name);
    struct storage_setup setup;
    char marker_b64[256] = "";
    char tail_b64[64] = "";
    long size = -1;
    bool mounted = begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup);
    if (mounted) {
        read_file_base64(path, marker_b64, sizeof(marker_b64));
        struct stat status;
        if (stat(path, &status) == 0) {
            size = (long)status.st_size;
        }
        if (check_sparse_tail) {
            char sparse_path[256];
            snprintf(sparse_path, sizeof(sparse_path), "%s/sparse.bin", ADAPTER_MOUNT_POINT);
            int fd = open(sparse_path, O_RDONLY);
            if (fd >= 0) {
                read_at_base64(fd, 12 * 1024 * 1024, 5, tail_b64, sizeof(tail_b64));
                close(fd);
            }
        }
        unmount_adapter_volume();
    }
    bool bytes_passed = strcmp(marker_b64, expected_b64) == 0;
    bool size_passed = size == expected_size;
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "marker-read", "bytes", marker_b64, bytes_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "file-size", "bytes", size, size_passed);
    int extra = 2;
    bool tail_passed = true;
    if (check_sparse_tail) {
        tail_passed = strcmp(tail_b64, "dGFpbAo=") == 0;
        emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "sparse-tail", "bytes", tail_b64, tail_passed);
        extra += 1;
    }
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               mounted && bytes_passed && size_passed && tail_passed,
               SETUP_SUBTESTS + extra, SETUP_ASSERTIONS + extra);
}

static void run_ext4_retained_readback(const char *run_id, const char *nonce,
                                        const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool directory = strcmp(active_case_id, "ext4.readback-dir") == 0;
    bool checks[5] = {false};
    const char *names[5];
    if (directory) {
        struct stat dir = {0}, original = {0}, alias = {0};
        bool dir_ok = stat(ADAPTER_MOUNT_POINT "/subdir", &dir) == 0;
        bool original_ok = stat(ADAPTER_MOUNT_POINT "/subdir/data.txt", &original) == 0;
        bool alias_ok = stat(ADAPTER_MOUNT_POINT "/renamed.txt", &alias) == 0;
        char original_bytes[256] = "", alias_bytes[256] = "";
        read_file_base64(ADAPTER_MOUNT_POINT "/subdir/data.txt", original_bytes, sizeof(original_bytes));
        read_file_base64(ADAPTER_MOUNT_POINT "/renamed.txt", alias_bytes, sizeof(alias_bytes));
        names[0] = "directory-mode"; checks[0] = dir_ok && S_ISDIR(dir.st_mode) && (dir.st_mode & 07777) == 0750;
        names[1] = "file-mode"; checks[1] = original_ok && S_ISREG(original.st_mode) && (original.st_mode & 07777) == 0640;
        names[2] = "same-inode"; checks[2] = original_ok && alias_ok && original.st_dev == alias.st_dev && original.st_ino == alias.st_ino;
        names[3] = "link-count"; checks[3] = original_ok && alias_ok && original.st_nlink == 2 && alias.st_nlink == 2;
        names[4] = "both-contents"; checks[4] = !strcmp(original_bytes, "bGMyMS1kaXIK") && !strcmp(alias_bytes, "bGMyMS1kaXIK");
    } else {
        char value[64] = {0}, bytes[256] = "";
        struct stat file = {0};
        ssize_t size = getxattr(ADAPTER_MOUNT_POINT "/xattr.txt", "user.test", value, sizeof(value));
        bool file_ok = stat(ADAPTER_MOUNT_POINT "/xattr.txt", &file) == 0;
        read_file_base64(ADAPTER_MOUNT_POINT "/xattr.txt", bytes, sizeof(bytes));
        names[0] = "xattr-value"; checks[0] = size == 8 && !memcmp(value, "retained", 8);
        names[1] = "file-mode"; checks[1] = file_ok && S_ISREG(file.st_mode) && (file.st_mode & 07777) == 0640;
        names[2] = "file-contents"; checks[2] = !strcmp(bytes, "bGMyMy14YXR0cgo=");
    }
    int unmount_result = umount(ADAPTER_MOUNT_POINT);
    size_t count = directory ? 5 : 3;
    bool passed = unmount_result == 0;
    for (size_t i = 0; i < count; i++) {
        emit_integer_named(run_id, nonce, manifest_hash, payload_hash, names[i], "value", checks[i], checks[i]);
        passed = passed && checks[i];
    }
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmount_result, unmount_result == 0);
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed, SETUP_SUBTESTS + count + 1, SETUP_ASSERTIONS + count + 1);
}

static void run_ext4_errors_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    const char *path = ADAPTER_MOUNT_POINT "/errors.txt";
    const char *content = "lc23-error\n";
    struct storage_setup setup;
    char roundtrip[256] = "";
    long rejected = 0;
    long written = -1;
    long fsync_result = -1;
    long size = -1;
    if (begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        int fd = open(path, O_WRONLY | O_CREAT | O_EXCL, 0640);
        if (fd >= 0) {
            int directory = open(ADAPTER_MOUNT_POINT, O_RDONLY | O_DIRECTORY);
            if (directory >= 0) {
                if (write(directory, content, strlen(content)) < 0) {
                    rejected = 1;
                }
                close(directory);
            }
            written = write(fd, content, strlen(content));
            fsync_result = fsync(fd);
            close(fd);
            read_file_base64(path, roundtrip, sizeof(roundtrip));
            struct stat status;
            if (stat(path, &status) == 0) {
                size = (long)status.st_size;
            }
        } else {
            diagnostic("ext4 errors create failed: %s", strerror(errno));
        }
        unmount_adapter_volume();
    } else {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool rejected_passed = rejected == 1;
    bool write_passed = written == 11;
    bool fsync_passed = fsync_result == 0;
    bool bytes_passed = strcmp(roundtrip, "bGMyMy1lcnJvcgo=") == 0;
    bool size_passed = size == 11;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "directory-fd-write-rejected", "rejected", rejected, rejected_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "post-error-write", "bytes_written", written, write_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "post-error-fsync", "result", fsync_result, fsync_passed);
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "post-error-read", "bytes", roundtrip, bytes_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "post-error-size", "bytes", size, size_passed);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               rejected_passed && write_passed && fsync_passed && bytes_passed && size_passed,
               SETUP_SUBTESTS + 5, SETUP_ASSERTIONS + 5);
}

static void run_ext4_oversized_sparse_case(const char *run_id, const char *nonce,
                                           const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    const off_t offset = 128 * 1024 * 1024;
    int fd = open(ADAPTER_MOUNT_POINT "/oversized-sparse.txt", O_RDWR | O_CREAT | O_EXCL, 0640);
    long written = -1;
    long size = -1;
    char hole[8] = "";
    char tail[8] = "";
    if (fd >= 0) {
        written = pwrite(fd, "S", 1, offset);
        struct stat status;
        if (fstat(fd, &status) == 0) {
            size = (long)status.st_size;
        }
        read_at_base64(fd, 0, 1, hole, sizeof(hole));
        read_at_base64(fd, offset, 1, tail, sizeof(tail));
        close(fd);
    }
    unmount_adapter_volume();
    bool written_ok = written == 1;
    bool size_ok = size == offset + 1;
    bool hole_ok = strcmp(hole, "AA==") == 0;
    bool tail_ok = strcmp(tail, "Uw==") == 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "sparse-write", "result", written, written_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "sparse-size", "bytes", size, size_ok);
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "sparse-hole", "bytes", hole, hole_ok);
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "sparse-tail", "bytes", tail, tail_ok);
    emit_final(run_id, nonce, manifest_hash, payload_hash, written_ok && size_ok && hole_ok && tail_ok,
               SETUP_SUBTESTS + 4, SETUP_ASSERTIONS + 4);
}

static void run_ext4_durability_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    const char *directory_path = ADAPTER_MOUNT_POINT "/durable";
    const char *path = ADAPTER_MOUNT_POINT "/durable/data.txt";
    const char *content = "lc25-durable\n";
    struct storage_setup setup;
    char roundtrip[256] = "";
    long made_dir = 0;
    long written = -1;
    long file_fsync = -1;
    long directory_fsync = -1;
    long clean_umount = -1;
    long remount_result = -1;
    long size = -1;
    long final_umount = -1;
    if (begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        made_dir = mkdir(directory_path, 0750) == 0 ? 1 : 0;
        int fd = open(path, O_WRONLY | O_CREAT | O_EXCL, 0640);
        if (fd >= 0) {
            written = write_all(fd, content, strlen(content));
            file_fsync = fsync(fd);
            close(fd);
        }
        int directory = open(directory_path, O_RDONLY | O_DIRECTORY);
        if (directory >= 0) {
            directory_fsync = fsync(directory);
            close(directory);
        }
        sync();
        clean_umount = umount(ADAPTER_MOUNT_POINT);
        if (clean_umount == 0) {
            if (mount(setup.device_path, ADAPTER_MOUNT_POINT, "ext4", 0, NULL) == 0) {
                remount_result = 0;
                read_file_base64(path, roundtrip, sizeof(roundtrip));
                struct stat status;
                if (stat(path, &status) == 0) {
                    size = (long)status.st_size;
                }
                sync();
                final_umount = umount(ADAPTER_MOUNT_POINT);
            } else {
                diagnostic("ext4 durability remount failed: %s", strerror(errno));
            }
        } else {
            diagnostic("ext4 durability umount failed: %s", strerror(errno));
            unmount_adapter_volume();
        }
    } else {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool dir_passed = made_dir == 1;
    bool write_passed = written == 1;
    bool file_passed = file_fsync == 0;
    bool dirsync_passed = directory_fsync == 0;
    bool umount_passed = clean_umount == 0;
    bool remount_passed = remount_result == 0;
    bool bytes_passed = strcmp(roundtrip, "bGMyNS1kdXJhYmxlCg==") == 0;
    bool size_passed = size == 13;
    bool final_passed = final_umount == 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "mkdir", "result", made_dir, dir_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "create-write", "bytes_written", written, write_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "file-fsync", "result", file_fsync, file_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "directory-fsync", "result", directory_fsync, dirsync_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "clean-umount", "result", clean_umount, umount_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "remount", "result", remount_result, remount_passed);
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "persistent-data", "bytes", roundtrip, bytes_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "persistent-size", "bytes", size, size_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "final-umount", "result", final_umount, final_passed);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               dir_passed && write_passed && file_passed && dirsync_passed && umount_passed && remount_passed &&
               bytes_passed && size_passed && final_passed,
               SETUP_SUBTESTS + 9, SETUP_ASSERTIONS + 9);
}

static void run_ext4_xattr_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    const char *path = ADAPTER_MOUNT_POINT "/xattr.txt";
    const char *expected = "lc23-xattr\n";
    struct storage_setup setup;
    char value[64] = "";
    char listing[256] = "";
    long written = -1;
    long set_result = -1;
    long get_size = -1;
    long list_size = -1;
    long remove_result = -1;
    long after_remove_errno = 0;
    long retained_result = -1;
    long unmount_result = -1;
    if (begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        int fd = open(path, O_WRONLY | O_CREAT | O_EXCL, 0640);
        if (fd >= 0) {
            written = write(fd, expected, strlen(expected));
            close(fd);
            set_result = setxattr(path, "user.test", "value", 5, 0);
            get_size = getxattr(path, "user.test", value, sizeof(value));
            list_size = listxattr(path, listing, sizeof(listing));
            remove_result = removexattr(path, "user.test");
            char probe[64];
            after_remove_errno = getxattr(path, "user.test", probe, sizeof(probe)) < 0 ? errno : 0;
            retained_result = setxattr(path, "user.test", "retained", 8, XATTR_CREATE);
        } else {
            diagnostic("ext4 xattr create failed: %s", strerror(errno));
        }
        unmount_result = umount(ADAPTER_MOUNT_POINT);
    } else {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool write_passed = written == 11;
    bool set_passed = set_result == 0;
    bool get_passed = get_size == 5 && strcmp(value, "value") == 0;
    bool list_passed = list_size == 10 && strcmp(listing, "user.test") == 0;
    bool remove_passed = remove_result == 0;
    bool gone_passed = after_remove_errno == ENODATA;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "create-write", "bytes_written", written, write_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "setxattr", "result", set_result, set_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "getxattr-size", "bytes", get_size, get_size == 5);
    emit_text_named(run_id, nonce, manifest_hash, payload_hash, "getxattr-value", "value", value, strcmp(value, "value") == 0);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "listxattr-size", "bytes", list_size, list_size == 10);
    emit_text_named(run_id, nonce, manifest_hash, payload_hash, "listxattr-names", "names", listing, strcmp(listing, "user.test") == 0);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "removexattr", "result", remove_result, remove_passed);
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "after-remove", "errno", after_remove_errno, gone_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "retain-xattr", "result", retained_result, retained_result == 0);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmount_result, unmount_result == 0);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               write_passed && set_passed && get_passed && list_passed && remove_passed && gone_passed &&
               retained_result == 0 && unmount_result == 0,
               SETUP_SUBTESTS + 10, SETUP_ASSERTIONS + 10);
}

static void run_ext4_orphan_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    const char *path = ADAPTER_MOUNT_POINT "/orphan.txt";
    const char *first = "lc22-orphan\n";
    const char *second = "lc22-after\n";
    struct storage_setup setup;
    long written = -1;
    long fsync_result = -1;
    long unlink_result = -1;
    long gone = 0;
    long after_unlink_write = -1;
    long close_result = -1;
    if (begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        int fd = open(path, O_WRONLY | O_CREAT | O_EXCL, 0640);
        if (fd >= 0) {
            written = write(fd, first, strlen(first));
            fsync_result = fsync(fd);
            unlink_result = unlink(path);
            struct stat status;
            gone = (stat(path, &status) == 0) ? 0 : 1;
            after_unlink_write = write(fd, second, strlen(second));
            close_result = close(fd);
        } else {
            diagnostic("ext4 orphan create failed: %s", strerror(errno));
        }
        unmount_adapter_volume();
    } else {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool write_passed = written == 12;
    bool fsync_passed = fsync_result == 0;
    bool unlink_passed = unlink_result == 0;
    bool gone_passed = gone == 1;
    bool after_passed = after_unlink_write == 11;
    bool close_passed = close_result == 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "create-write", "bytes_written", written, write_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "file-fsync", "result", fsync_result, fsync_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "open-unlink", "result", unlink_result, unlink_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "after-unlink", "gone", gone, gone_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "write-after-unlink", "bytes_written", after_unlink_write, after_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "close", "result", close_result, close_passed);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               write_passed && fsync_passed && unlink_passed && gone_passed && after_passed && close_passed,
               SETUP_SUBTESTS + 6, SETUP_ASSERTIONS + 6);
}

static void run_ext4_dir_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    const char *dir = ADAPTER_MOUNT_POINT "/subdir";
    const char *file = ADAPTER_MOUNT_POINT "/subdir/data.txt";
    const char *hardlink = ADAPTER_MOUNT_POINT "/hardlink.txt";
    const char *renamed = ADAPTER_MOUNT_POINT "/renamed.txt";
    const char *expected = "lc21-dir\n";
    struct storage_setup setup;
    char roundtrip[256] = "";
    long mkdir_result = -1;
    long is_dir = 0;
    long written = -1;
    long fsync_result = -1;
    long link_result = -1;
    long rename_result = -1;
    long link_count = -1;
    long rmdir_result = 0;
    if (begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        mkdir_result = mkdir(dir, 0750);
        struct stat dirstat;
        if (stat(dir, &dirstat) == 0 && S_ISDIR(dirstat.st_mode)) {
            is_dir = 1;
        }
        int fd = open(file, O_WRONLY | O_CREAT | O_EXCL, 0640);
        if (fd >= 0) {
            written = write(fd, expected, strlen(expected));
            fsync_result = fsync(fd);
            close(fd);
        } else {
            diagnostic("ext4 dir create failed: %s", strerror(errno));
        }
        link_result = link(file, hardlink);
        rename_result = rename(hardlink, renamed);
        read_file_base64(renamed, roundtrip, sizeof(roundtrip));
        struct stat linkstat;
        if (stat(renamed, &linkstat) == 0) {
            link_count = (long)linkstat.st_nlink;
        }
        rmdir_result = rmdir(dir) == 0 ? 1 : 0;
        unmount_adapter_volume();
    } else {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool mkdir_passed = mkdir_result == 0;
    bool dir_passed = is_dir == 1;
    bool write_passed = written == 9;
    bool fsync_passed = fsync_result == 0;
    bool link_passed = link_result == 0;
    bool rename_passed = rename_result == 0;
    bool bytes_passed = strcmp(roundtrip, "bGMyMS1kaXIK") == 0;
    bool links_passed = link_count == 2;
    bool rmdir_passed = rmdir_result == 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "mkdir", "result", mkdir_result, mkdir_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "dir-type", "is_dir", is_dir, dir_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "create-write", "bytes_written", written, write_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "file-fsync", "result", fsync_result, fsync_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "link", "result", link_result, link_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "rename", "result", rename_result, rename_passed);
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "read-renamed", "bytes", roundtrip, bytes_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "link-count", "nlink", link_count, links_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "rmdir-nonempty", "rejected", rmdir_result, rmdir_passed);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               mkdir_passed && dir_passed && write_passed && fsync_passed && link_passed &&
               rename_passed && bytes_passed && links_passed && rmdir_passed,
               SETUP_SUBTESTS + 9, SETUP_ASSERTIONS + 9);
}

static bool dir_matrix_file(const char *path, char value) {
    int fd = open(path, O_CREAT | O_EXCL | O_WRONLY, 0600);
    if (fd < 0) return false;
    bool ok = write(fd, &value, 1) == 1;
    return close(fd) == 0 && ok;
}

static bool dir_matrix_byte(const char *path, char expected) {
    char value = 0;
    int fd = open(path, O_RDONLY);
    if (fd < 0) return false;
    bool ok = read(fd, &value, 1) == 1 && value == expected;
    return close(fd) == 0 && ok;
}

static void dir_matrix_name(char *name, size_t size, int index) {
    int prefix = snprintf(name, size, "item-%03d-", index);
    memset(name + prefix, 'a' + index % 26, 180);
    name[prefix + 180] = '\0';
}

#define DIR_CHECK(expr) do { if (!(expr)) { diagnostic("directory check failed: %s (errno %d)", #expr, errno); ok = false; } } while (0)

enum { DIR_NOREPLACE = 1, DIR_EXCHANGE = 2, DIR_WHITEOUT = 4 };

static void run_ext4_dir_matrix_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool ok = true;
    struct stat a = {0}, b = {0}, c = {0};
    DIR_CHECK(chdir(ADAPTER_MOUNT_POINT) == 0);
    if (strcmp(active_case_id, "ext4.dir-growth") == 0) {
        DIR_CHECK(mkdir("growth", 0755) == 0);
        DIR_CHECK(chdir("growth") == 0);
        for (int i = 0; i < 48; i++) {
            char name[256]; dir_matrix_name(name, sizeof(name), i);
            DIR_CHECK(dir_matrix_file(name, (char)('a' + i % 26)));
        }
        DIR_CHECK(dir_matrix_file("collision-034414", 'P') && dir_matrix_file("collision-062183", 'Q'));
        DIR_CHECK(stat(".", &a) == 0 && a.st_size > 4096);
        int dirfd = open(".", O_RDONLY | O_DIRECTORY);
        char small_buffer[256];
        DIR_CHECK(dirfd >= 0 && syscall(SYS_getdents64, dirfd, small_buffer, sizeof(small_buffer)) > 0);
        if (dirfd >= 0) DIR_CHECK(close(dirfd) == 0);
        bool seen[48] = {false}; bool collisions[2] = {false}; int count = 0;
        DIR *dir = opendir(".");
        DIR_CHECK(dir != NULL);
        if (dir) {
            struct dirent *entry;
            while ((entry = readdir(dir)) != NULL) {
                if (!strcmp(entry->d_name, ".") || !strcmp(entry->d_name, "..")) continue;
                if (!strcmp(entry->d_name, "collision-034414")) { DIR_CHECK(!collisions[0]); collisions[0] = true; continue; }
                if (!strcmp(entry->d_name, "collision-062183")) { DIR_CHECK(!collisions[1]); collisions[1] = true; continue; }
                int found = -1;
                for (int i = 0; i < 48; i++) {
                    char name[256]; dir_matrix_name(name, sizeof(name), i);
                    if (!strcmp(entry->d_name, name)) { found = i; break; }
                }
                if (found < 0 || seen[found]) ok = false;
                else { seen[found] = true; count++; }
            }
            DIR_CHECK(closedir(dir) == 0);
        }
        DIR_CHECK(count == 48);
        DIR_CHECK(collisions[0] && collisions[1] && dir_matrix_byte("collision-034414", 'P') && dir_matrix_byte("collision-062183", 'Q'));
        for (int i = 0; i < 48; i++) {
            char name[256]; dir_matrix_name(name, sizeof(name), i);
            DIR_CHECK(seen[i]);
            DIR_CHECK(dir_matrix_byte(name, (char)('a' + i % 26)));
        }
        DIR_CHECK(chdir("..") == 0);
    } else if (!strcmp(active_case_id, "ext4.dir-rmdir")) {
        DIR_CHECK(stat(".", &a) == 0);
        DIR_CHECK(mkdir("one", 0755) == 0 && mkdir("one/two", 0755) == 0);
        DIR_CHECK(stat(".", &b) == 0 && b.st_nlink == a.st_nlink + 1);
        DIR_CHECK(stat("one", &c) == 0 && c.st_nlink == 3);
        DIR_CHECK(rmdir("one/two") == 0 && stat("one", &c) == 0 && c.st_nlink == 2);
        DIR_CHECK(rmdir("one") == 0 && stat(".", &b) == 0 && b.st_nlink == a.st_nlink);
    } else if (!strcmp(active_case_id, "ext4.dir-links")) {
        DIR_CHECK(mkdir("a", 0755) == 0 && mkdir("b", 0755) == 0);
        DIR_CHECK(dir_matrix_file("a/source", 'L') && link("a/source", "b/alias") == 0);
        DIR_CHECK(stat("a/source", &a) == 0 && stat("b/alias", &b) == 0 && a.st_ino == b.st_ino && a.st_nlink == 2);
        DIR_CHECK(unlink("a/source") == 0 && stat("b/alias", &b) == 0 && b.st_nlink == 1 && dir_matrix_byte("b/alias", 'L'));
    } else if (!strcmp(active_case_id, "ext4.dir-rename-file")) {
        DIR_CHECK(mkdir("a", 0755) == 0 && mkdir("b", 0755) == 0 && dir_matrix_file("a/one", 'F'));
        DIR_CHECK(rename("a/one", "a/two") == 0 && rename("a/two", "b/three") == 0);
        DIR_CHECK(access("a/one", F_OK) == -1 && errno == ENOENT);
        DIR_CHECK(access("a/two", F_OK) == -1 && errno == ENOENT && dir_matrix_byte("b/three", 'F'));
    } else if (!strcmp(active_case_id, "ext4.dir-rename-directory")) {
        DIR_CHECK(mkdir("a", 0755) == 0 && mkdir("b", 0755) == 0 && mkdir("a/child", 0755) == 0);
        DIR_CHECK(stat("a", &a) == 0 && stat("b", &b) == 0);
        DIR_CHECK(rename("a/child", "b/child") == 0);
        DIR_CHECK(stat("a", &c) == 0 && c.st_nlink + 1 == a.st_nlink);
        DIR_CHECK(stat("b", &c) == 0 && c.st_nlink == b.st_nlink + 1);
        DIR_CHECK(stat("b/child/..", &a) == 0 && stat("b", &b) == 0 && a.st_ino == b.st_ino);
        DIR_CHECK(mkdir("a/empty", 0755) == 0 && stat("a", &a) == 0 && stat("b", &b) == 0);
        DIR_CHECK(rename("b/child", "a/empty") == 0);
        DIR_CHECK(stat("a", &c) == 0 && c.st_nlink == a.st_nlink);
        DIR_CHECK(stat("b", &c) == 0 && c.st_nlink + 1 == b.st_nlink);
        DIR_CHECK(stat("a/empty/..", &a) == 0 && stat("a", &b) == 0 && a.st_ino == b.st_ino);
    } else if (!strcmp(active_case_id, "ext4.dir-replace")) {
        DIR_CHECK(dir_matrix_file("source", 'S') && dir_matrix_file("target", 'T'));
        int fd = open("target", O_RDONLY);
        DIR_CHECK(fd >= 0 && stat("target", &a) == 0 && rename("source", "target") == 0);
        DIR_CHECK(dir_matrix_byte("target", 'S') && stat("target", &b) == 0 && a.st_ino != b.st_ino);
        char value = 0;
        DIR_CHECK(fd >= 0 && read(fd, &value, 1) == 1 && value == 'T' && fstat(fd, &c) == 0 && c.st_nlink == 0);
        if (fd >= 0) DIR_CHECK(close(fd) == 0);
    } else if (!strcmp(active_case_id, "ext4.dir-self")) {
        DIR_CHECK(dir_matrix_file("same", 'X') && stat("same", &a) == 0);
        DIR_CHECK(rename("same", "same") == 0 && stat("same", &b) == 0 && a.st_ino == b.st_ino);
        DIR_CHECK(mkdir("tree", 0755) == 0 && mkdir("tree/sub", 0755) == 0);
        DIR_CHECK(rename("tree", "tree/sub/nested") == -1 && errno == EINVAL);
        DIR_CHECK(stat("tree/sub", &a) == 0 && S_ISDIR(a.st_mode));
    } else if (!strcmp(active_case_id, "ext4.dir-noreplace")) {
        DIR_CHECK(dir_matrix_file("source", 'S') && dir_matrix_file("target", 'T'));
        DIR_CHECK(syscall(SYS_renameat2, AT_FDCWD, "source", AT_FDCWD, "target", DIR_NOREPLACE) == -1 && errno == EEXIST);
        DIR_CHECK(dir_matrix_byte("source", 'S') && dir_matrix_byte("target", 'T'));
    } else if (!strcmp(active_case_id, "ext4.dir-exchange")) {
        DIR_CHECK(dir_matrix_file("first", 'A') && dir_matrix_file("second", 'B'));
        DIR_CHECK(syscall(SYS_renameat2, AT_FDCWD, "first", AT_FDCWD, "second", DIR_EXCHANGE) == 0);
        DIR_CHECK(dir_matrix_byte("first", 'B') && dir_matrix_byte("second", 'A'));
    } else if (!strcmp(active_case_id, "ext4.dir-exchange-mixed")) {
        DIR_CHECK(mkdir("a", 0755) == 0 && mkdir("b", 0755) == 0 && mkdir("a/child", 0755) == 0 && dir_matrix_file("b/file", 'X'));
        DIR_CHECK(stat("a", &a) == 0 && stat("b", &b) == 0);
        DIR_CHECK(syscall(SYS_renameat2, AT_FDCWD, "a/child", AT_FDCWD, "b/file", DIR_EXCHANGE) == 0);
        DIR_CHECK(dir_matrix_byte("a/child", 'X') && stat("b/file", &c) == 0 && S_ISDIR(c.st_mode));
        DIR_CHECK(stat("a", &c) == 0 && c.st_nlink + 1 == a.st_nlink);
        DIR_CHECK(stat("b", &c) == 0 && c.st_nlink == b.st_nlink + 1);
        DIR_CHECK(stat("b/file/..", &a) == 0 && stat("b", &b) == 0 && a.st_ino == b.st_ino);
    } else if (!strcmp(active_case_id, "ext4.dir-whiteout")) {
        DIR_CHECK(dir_matrix_file("source", 'W'));
        DIR_CHECK(syscall(SYS_renameat2, AT_FDCWD, "source", AT_FDCWD, "target", DIR_WHITEOUT) == 0);
        DIR_CHECK(lstat("source", &a) == 0 && S_ISCHR(a.st_mode) && a.st_rdev == 0 && (a.st_mode & 07777) == 0);
        DIR_CHECK(dir_matrix_byte("target", 'W'));
        DIR_CHECK(dir_matrix_file("no-replace", 'N'));
        DIR_CHECK(syscall(SYS_renameat2, AT_FDCWD, "no-replace", AT_FDCWD, "target", DIR_WHITEOUT | DIR_NOREPLACE) == -1 && errno == EEXIST);
        DIR_CHECK(dir_matrix_byte("no-replace", 'N') && dir_matrix_byte("target", 'W'));
        DIR_CHECK(dir_matrix_file("no-capability", 'C'));
        pid_t child = fork();
        DIR_CHECK(child >= 0);
        if (child == 0) {
            struct __user_cap_header_struct header = { .version = _LINUX_CAPABILITY_VERSION_3 };
            struct __user_cap_data_struct caps[2] = {{0}};
            if (syscall(SYS_capget, &header, caps) != 0) _exit(2);
            caps[CAP_MKNOD / 32].effective &= ~(1U << (CAP_MKNOD % 32));
            if (syscall(SYS_capset, &header, caps) != 0) _exit(3);
            long ret = syscall(SYS_renameat2, AT_FDCWD, "no-capability", AT_FDCWD, "cap-target", DIR_WHITEOUT);
            _exit(ret == 0 ? 0 : 4);
        }
        if (child > 0) {
            int status = 0;
            DIR_CHECK(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0);
            DIR_CHECK(lstat("no-capability", &a) == 0 && S_ISCHR(a.st_mode) && a.st_rdev == 0);
            DIR_CHECK(dir_matrix_byte("cap-target", 'C'));
        }
        DIR *dir = opendir(".");
        bool source_seen = false, unprivileged_seen = false;
        DIR_CHECK(dir != NULL);
        if (dir) {
            struct dirent *entry;
            while ((entry = readdir(dir)) != NULL) {
                if (!strcmp(entry->d_name, "source")) {
                    DIR_CHECK(!source_seen && entry->d_type == DT_CHR);
                    source_seen = true;
                } else if (!strcmp(entry->d_name, "no-capability")) {
                    DIR_CHECK(!unprivileged_seen && entry->d_type == DT_CHR);
                    unprivileged_seen = true;
                }
            }
            DIR_CHECK(closedir(dir) == 0);
        }
        DIR_CHECK(source_seen && unprivileged_seen);
    } else {
        ok = false;
    }
    DIR_CHECK(chdir("/") == 0);
    unmount_adapter_volume();
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "directory-matrix", "passed", ok ? 1 : 0, ok);
    emit_final(run_id, nonce, manifest_hash, payload_hash, ok, SETUP_SUBTESTS + 1, SETUP_ASSERTIONS + 1);
}

#undef DIR_CHECK

static void run_ops_readback_case(const char *run_id, const char *nonce,
                                       const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    const char *suffix = active_case_id + strlen(is_xfs_ops_readback_case() ? "xfs.ops-readback-" : "ext4.ops-readback-");
    bool intact = false;
    if (strcmp(suffix, "acl") == 0) {
        struct acl_entry { uint16_t tag, perm; uint32_t id; };
        struct acl_value { uint32_t version; struct acl_entry entry[5]; };
        const struct acl_value expected = {2, {{1, 6, UINT32_MAX}, {2, 4, 65534},
                                              {4, 0, UINT32_MAX}, {16, 4, UINT32_MAX},
                                              {32, 0, UINT32_MAX}}};
        struct acl_value data;
        intact = getxattr(ADAPTER_MOUNT_POINT "/lc23-acl/inherited", "system.posix_acl_access", &data, sizeof(data)) == sizeof(data)
                 && memcmp(&data, &expected, sizeof(data)) == 0;
    } else if (strcmp(suffix, "capability") == 0) {
        char value = 0;
        int fd = open(ADAPTER_MOUNT_POINT "/lc23-capability", O_RDONLY);
        bool content = fd >= 0 && read(fd, &value, 1) == 1 && value == 'x';
        if (fd >= 0) close(fd);
        bool cleared = getxattr(ADAPTER_MOUNT_POINT "/lc23-capability", "security.capability", &value, 1) < 0 && errno == ENODATA;
        bool user = getxattr(ADAPTER_MOUNT_POINT "/lc23-capability", "user.lc23", &value, 1) == 1 && value == 'v';
        bool trusted = getxattr(ADAPTER_MOUNT_POINT "/lc23-capability", "trusted.lc23", &value, 1) == 1 && value == 't';
        intact = content && cleared && user && trusted;
    } else if (strcmp(suffix, "mmap") == 0) {
        char data[8];
        int fd = open(ADAPTER_MOUNT_POINT "/lc23-mmap", O_RDONLY);
        intact = fd >= 0 && read(fd, data, sizeof(data)) == sizeof(data) && memcmp(data, "map\0sys", 8) == 0;
        if (fd >= 0) close(fd);
    } else if (strcmp(suffix, "direct") == 0 || strcmp(suffix, "copy-fault") == 0) {
        const bool direct = strcmp(suffix, "direct") == 0;
        const char *path = direct ? ADAPTER_MOUNT_POINT "/lc23-direct" : ADAPTER_MOUNT_POINT "/lc23-copy-fault";
        char data[4096];
        int fd = open(path, O_RDONLY);
        intact = fd >= 0 && read(fd, data, sizeof(data)) == sizeof(data);
        if (intact) for (size_t i = 0; i < sizeof(data); i++) if (data[i] != (direct ? 'b' : 'q')) intact = false;
        if (fd >= 0) close(fd);
    } else {
        struct stat st;
        intact = stat(ADAPTER_MOUNT_POINT "/lc23-enospc/target", &st) == 0 && S_ISREG(st.st_mode);
    }
    bool unmounted = umount(ADAPTER_MOUNT_POINT) == 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "readback", "value", intact, intact);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "value", unmounted, unmounted);
    emit_final(run_id, nonce, manifest_hash, payload_hash, intact && unmounted, SETUP_SUBTESTS + 2, SETUP_ASSERTIONS + 2);
}

static bool fill_ext4_volume(void) {
    int fd = open(ADAPTER_MOUNT_POINT "/lc23-filler", O_CREAT | O_EXCL | O_WRONLY, 0600);
    if (fd < 0) return false;
    size_t size = 1024 * 1024;
    char *data = malloc(size);
    bool full = false;
    if (data != NULL) {
        memset(data, 'f', size);
        for (int i = 0; i < 64; i++) {
            ssize_t count = write(fd, data, size);
            if (count < 0) {
                full = errno == ENOSPC;
                break;
            }
            if (count == 0) break;
        }
        free(data);
    }
    bool synced = fsync(fd) == 0;
    close(fd);
    return full && synced;
}

static void run_ext4_metadata_enospc_case(const char *run_id, const char *nonce,
                                          const char *manifest_hash, const char *payload_hash) {
    const char *dir = ADAPTER_MOUNT_POINT "/lc23-enospc";
    const char *target = ADAPTER_MOUNT_POINT "/lc23-enospc/target";
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool setup_ok = mkdir(dir, 0755) == 0;
    int fd = setup_ok ? open(target, O_CREAT | O_EXCL | O_RDWR, 0600) : -1;
    if (fd >= 0) close(fd);
    setup_ok = setup_ok && fd >= 0;
    bool boundary = false;
    bool preserved = false;
    if (strcmp(active_case_id, "ext4.ops-inode-enospc") == 0) {
        int created = 0;
        int error = 0;
        for (int i = 0; i < 10000 && setup_ok; i++) {
            char path[128];
            snprintf(path, sizeof(path), "%s/i%05d", dir, i);
            fd = open(path, O_CREAT | O_EXCL | O_WRONLY, 0600);
            if (fd < 0) { error = errno; break; }
            close(fd);
            created++;
        }
        boundary = created > 0 && error == ENOSPC;
        struct stat st;
        preserved = stat(target, &st) == 0 && S_ISREG(st.st_mode);
    } else {
        bool full = setup_ok && fill_ext4_volume();
        if (strcmp(active_case_id, "ext4.ops-xattr-enospc") == 0) {
            char value[3000];
            memset(value, 'x', sizeof(value));
            boundary = full && setxattr(target, "user.large", value, sizeof(value), 0) < 0 && errno == ENOSPC;
            preserved = getxattr(target, "user.large", value, sizeof(value)) < 0 && errno == ENODATA;
        } else {
            int created = 0;
            int error = 0;
            for (int i = 0; i < 1000 && full; i++) {
                char path[128];
                snprintf(path, sizeof(path), "%s/d%05d", dir, i);
                fd = open(path, O_CREAT | O_EXCL | O_WRONLY, 0600);
                if (fd < 0) { error = errno; break; }
                close(fd);
                created++;
            }
            boundary = full && created > 0 && error == ENOSPC;
            struct stat st;
            preserved = stat(target, &st) == 0 && S_ISREG(st.st_mode);
        }
    }
    if (!omit_final_sync) sync();
    bool unmounted = umount(ADAPTER_MOUNT_POINT) == 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "setup", "value", setup_ok, setup_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "enospc", "value", boundary, boundary);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "preserved", "value", preserved, preserved);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "value", unmounted, unmounted);
    emit_final(run_id, nonce, manifest_hash, payload_hash, setup_ok && boundary && preserved && unmounted,
               SETUP_SUBTESTS + 4, SETUP_ASSERTIONS + 4);
}

static bool probe_sigbus(volatile char *address) {
    pid_t child = fork();
    if (child == 0) {
        *address = 1;
        _exit(1);
    }
    int status;
    return child > 0 && waitpid(child, &status, 0) == child && WIFSIGNALED(status) && WTERMSIG(status) == SIGBUS;
}

static void run_ext4_mmap_case(const char *run_id, const char *nonce,
                               const char *manifest_hash, const char *payload_hash) {
    const char *path = ADAPTER_MOUNT_POINT "/lc23-mmap";
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    int fd = open(path, O_CREAT | O_EXCL | O_RDWR, 0600);
    bool sized = fd >= 0 && ftruncate(fd, 8192) == 0;
    char *shared = sized ? mmap(NULL, 8192, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0) : MAP_FAILED;
    char *private_map = sized ? mmap(NULL, 8192, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0) : MAP_FAILED;
    bool mapped = shared != MAP_FAILED && private_map != MAP_FAILED;
    char buffer[8] = {0};
    bool map_to_read = false, write_to_map = false, sync_ok = false;
    bool shared_bus = false, private_bus = false;
    if (mapped) {
        memcpy(shared, "map", 4);
        map_to_read = pread(fd, buffer, 4, 0) == 4 && memcmp(buffer, "map", 4) == 0;
        write_to_map = pwrite(fd, "sys", 4, 4) == 4 && memcmp(shared + 4, "sys", 4) == 0;
        sync_ok = msync(shared, 4096, MS_SYNC) == 0 && fsync(fd) == 0;
        if (ftruncate(fd, 4096) == 0) {
            shared_bus = probe_sigbus(shared + 4096);
            private_bus = probe_sigbus(private_map + 4096);
        }
    }
    if (shared != MAP_FAILED) munmap(shared, 8192);
    if (private_map != MAP_FAILED) munmap(private_map, 8192);
    if (fd >= 0) close(fd);
    if (!omit_final_sync) sync();
    bool remount = umount(ADAPTER_MOUNT_POINT) == 0 &&
                   mount(setup.device_path, ADAPTER_MOUNT_POINT, "ext4", 0, NULL) == 0;
    fd = remount ? open(path, O_RDONLY) : -1;
    memset(buffer, 0, sizeof(buffer));
    bool persisted = fd >= 0 && read(fd, buffer, sizeof(buffer)) == sizeof(buffer) && memcmp(buffer, "map\0sys", 8) == 0;
    if (fd >= 0) close(fd);
    bool unmounted = remount && umount(ADAPTER_MOUNT_POINT) == 0;
    struct { const char *name; long value; } observations[] = {
        {"mapped", mapped}, {"mapping-to-read", map_to_read}, {"write-to-mapping", write_to_map},
        {"msync", sync_ok}, {"shared-sigbus", shared_bus}, {"private-sigbus", private_bus},
        {"remount-read", persisted}, {"unmount", unmounted},
    };
    bool passed = true;
    for (size_t i = 0; i < sizeof(observations) / sizeof(observations[0]); i++) {
        bool ok = observations[i].value == 1;
        emit_integer_named(run_id, nonce, manifest_hash, payload_hash, observations[i].name, "value", observations[i].value, ok);
        passed = passed && ok;
    }
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed, SETUP_SUBTESTS + 8, SETUP_ASSERTIONS + 8);
}

static void run_ext4_direct_case(const char *run_id, const char *nonce,
                                 const char *manifest_hash, const char *payload_hash) {
    const char *path = ADAPTER_MOUNT_POINT "/lc23-direct";
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    _Alignas(4096) char buffer[8192];
    memset(buffer, 'd', sizeof(buffer));
    int direct = open(path, O_CREAT | O_EXCL | O_RDWR | O_DIRECT, 0600);
    int buffered = open(path, O_RDWR);
    bool direct_write = direct >= 0 && pwrite(direct, buffer, 4096, 0) == 4096;
    char check[4096];
    bool buffered_read = buffered >= 0 && pread(buffered, check, 4096, 0) == 4096 && memcmp(buffer, check, 4096) == 0;
    memset(check, 'b', sizeof(check));
    bool buffered_write = buffered >= 0 && pwrite(buffered, check, 4096, 0) == 4096;
    memset(buffer, 0, 4096);
    bool direct_read = direct >= 0 && pread(direct, buffer, 4096, 0) == 4096 && memcmp(buffer, check, 4096) == 0;
    bool misaligned_buffer = direct >= 0 && pread(direct, buffer + 1, 4096, 0) < 0 && errno == EINVAL;
    bool misaligned_offset = direct >= 0 && pwrite(direct, buffer, 4096, 1) < 0 && errno == EINVAL;
    bool synced = direct >= 0 && fsync(direct) == 0;
    if (direct >= 0) close(direct);
    if (buffered >= 0) close(buffered);
    if (!omit_final_sync) sync();
    bool unmounted = umount(ADAPTER_MOUNT_POINT) == 0;
    struct { const char *name; long value; } observations[] = {
        {"direct-write", direct_write}, {"buffered-read", buffered_read},
        {"buffered-write", buffered_write}, {"direct-read", direct_read},
        {"unaligned-buffer", misaligned_buffer}, {"unaligned-offset", misaligned_offset},
        {"sync", synced}, {"unmount", unmounted},
    };
    bool passed = true;
    for (size_t i = 0; i < sizeof(observations) / sizeof(observations[0]); i++) {
        bool ok = observations[i].value == 1;
        emit_integer_named(run_id, nonce, manifest_hash, payload_hash, observations[i].name, "value", observations[i].value, ok);
        passed = passed && ok;
    }
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed, SETUP_SUBTESTS + 8, SETUP_ASSERTIONS + 8);
}

static void run_capability_case(const char *run_id, const char *nonce,
                                const char *manifest_hash, const char *payload_hash) {
    const char *path = ADAPTER_MOUNT_POINT "/lc23-capability";
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    mode_t previous_umask = umask(0);
    int fd = open(path, O_CREAT | O_EXCL | O_RDWR, 0666);
    umask(previous_umask);
    if (fd >= 0) close(fd);
    struct vfs_cap_data capability = { .magic_etc = VFS_CAP_REVISION_2 | VFS_CAP_FLAGS_EFFECTIVE,
                                       .data = {{.permitted = 1, .inheritable = 0}, {0, 0}} };
    struct vfs_cap_data result;
    bool cap_set = fd >= 0 && setxattr(path, "security.capability", &capability, sizeof(capability), 0) == 0;
    bool cap_get = getxattr(path, "security.capability", &result, sizeof(result)) == sizeof(result)
                   && memcmp(&capability, &result, sizeof(result)) == 0;
    bool trusted_set = setxattr(path, "trusted.lc23", "t", 1, 0) == 0;
    char value = 0;
    bool trusted_get = getxattr(path, "trusted.lc23", &value, 1) == 1 && value == 't';
    bool user_set = setxattr(path, "user.lc23", "u", 1, 0) == 0;
    value = 0;
    bool user_get = getxattr(path, "user.lc23", &value, 1) == 1 && value == 'u';
    pid_t child = fork();
    if (child == 0) {
        if (setgid(65534) != 0 || setuid(65534) != 0) _exit(1);
        bool user_ok = setxattr(path, "user.lc23", "v", 1, 0) == 0;
        bool trusted_denied = setxattr(path, "trusted.lc23", "x", 1, 0) < 0 && errno == EPERM;
        bool trusted_hidden = getxattr(path, "trusted.lc23", &value, 1) < 0 && errno == ENODATA;
        bool security_denied = setxattr(path, "security.capability", &capability, sizeof(capability), 0) < 0 && errno == EPERM;
        int writer = open(path, O_WRONLY);
        bool wrote = writer >= 0 && write(writer, "x", 1) == 1;
        if (writer >= 0) close(writer);
        _exit(user_ok && trusted_denied && trusted_hidden && security_denied && wrote ? 0 : 1);
    }
    int status;
    bool unprivileged = child > 0 && waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0;
    bool cap_cleared = getxattr(path, "security.capability", &result, sizeof(result)) < 0 && errno == ENODATA;
    if (!omit_final_sync) sync();
    bool unmounted = umount(ADAPTER_MOUNT_POINT) == 0;
    struct { const char *name; long value; } observations[] = {
        {"capability-set", cap_set}, {"capability-get", cap_get},
        {"trusted-set", trusted_set}, {"trusted-get", trusted_get},
        {"user-set", user_set}, {"user-get", user_get},
        {"unprivileged-rules-and-write", unprivileged}, {"capability-cleared", cap_cleared},
        {"unmount", unmounted},
    };
    bool passed = true;
    for (size_t i = 0; i < sizeof(observations) / sizeof(observations[0]); i++) {
        bool ok = observations[i].value == 1;
        emit_integer_named(run_id, nonce, manifest_hash, payload_hash, observations[i].name, "value", observations[i].value, ok);
        passed = passed && ok;
    }
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed, SETUP_SUBTESTS + 9, SETUP_ASSERTIONS + 9);
}

static void run_acl_case(const char *run_id, const char *nonce,
                         const char *manifest_hash, const char *payload_hash) {
    struct acl_entry { uint16_t tag, perm; uint32_t id; };
    struct acl_value { uint32_t version; struct acl_entry entry[5]; };
    const struct acl_value acl = {2, {{1, 6, UINT32_MAX}, {2, 4, 65534},
                                      {4, 0, UINT32_MAX}, {16, 4, UINT32_MAX},
                                      {32, 0, UINT32_MAX}}};
    const char *dir = ADAPTER_MOUNT_POINT "/lc23-acl";
    const char *file = ADAPTER_MOUNT_POINT "/lc23-acl/file";
    const char *inherited = ADAPTER_MOUNT_POINT "/lc23-acl/inherited";
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool made_dir = mkdir(dir, 0755) == 0;
    int fd = made_dir ? open(file, O_CREAT | O_EXCL | O_RDWR, 0660) : -1;
    if (fd >= 0) close(fd);
    bool set_access = fd >= 0 && setxattr(file, "system.posix_acl_access", &acl, sizeof(acl), 0) == 0;
    struct acl_value result;
    bool get_access = getxattr(file, "system.posix_acl_access", &result, sizeof(result)) == sizeof(result)
                      && memcmp(&acl, &result, sizeof(acl)) == 0;
    bool enforced = false;
    pid_t child = fork();
    if (child == 0) {
        if (setgid(65534) != 0 || setuid(65534) != 0) _exit(1);
        int readable = open(file, O_RDONLY);
        int writable = open(file, O_WRONLY);
        int saved_errno = errno;
        if (readable >= 0) close(readable);
        if (writable >= 0) close(writable);
        _exit(readable >= 0 && writable < 0 && saved_errno == EACCES ? 0 : 1);
    }
    int status;
    if (child > 0 && waitpid(child, &status, 0) == child)
        enforced = WIFEXITED(status) && WEXITSTATUS(status) == 0;
    bool set_default = made_dir && setxattr(dir, "system.posix_acl_default", &acl, sizeof(acl), 0) == 0;
    bool get_default = getxattr(dir, "system.posix_acl_default", &result, sizeof(result)) == sizeof(result)
                       && memcmp(&acl, &result, sizeof(acl)) == 0;
    fd = open(inherited, O_CREAT | O_EXCL | O_RDWR, 0666);
    if (fd >= 0) close(fd);
    bool inherited_acl = fd >= 0 && getxattr(inherited, "system.posix_acl_access", &result, sizeof(result)) == sizeof(result)
                         && memcmp(&acl, &result, sizeof(acl)) == 0;
    bool remove_access = removexattr(file, "system.posix_acl_access") == 0;
    bool remove_default = removexattr(dir, "system.posix_acl_default") == 0;
    bool access_gone = getxattr(file, "system.posix_acl_access", &result, sizeof(result)) < 0 && errno == ENODATA;
    bool default_gone = getxattr(dir, "system.posix_acl_default", &result, sizeof(result)) < 0 && errno == ENODATA;
    if (!omit_final_sync) sync();
    bool unmounted = umount(ADAPTER_MOUNT_POINT) == 0;
    struct { const char *name; long value; long expected; } observations[] = {
        {"access-set", set_access, 1}, {"access-get", get_access, 1},
        {"access-enforced", enforced, 1}, {"default-set", set_default, 1},
        {"default-get", get_default, 1}, {"default-inherited", inherited_acl, 1},
        {"access-remove", remove_access && access_gone, 1},
        {"default-remove", remove_default && default_gone, 1}, {"unmount", unmounted, 1},
    };
    bool passed = true;
    for (size_t i = 0; i < sizeof(observations) / sizeof(observations[0]); i++) {
        bool ok = observations[i].value == observations[i].expected;
        emit_integer_named(run_id, nonce, manifest_hash, payload_hash, observations[i].name, "value", observations[i].value, ok);
        passed = passed && ok;
    }
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed, SETUP_SUBTESTS + 9, SETUP_ASSERTIONS + 9);
}

static void run_ext4_copy_fault_case(const char *run_id, const char *nonce,
                                     const char *manifest_hash, const char *payload_hash) {
    const char *path = ADAPTER_MOUNT_POINT "/lc23-copy-fault";
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    int fd = open(path, O_RDWR | O_CREAT | O_EXCL, 0600);
    char *buffer = mmap(NULL, 8192, PROT_READ | PROT_WRITE,
                        MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    long written = -1, fault_errno = 0, read_count = -1, data_ok = 0;
    if (fd >= 0 && buffer != MAP_FAILED && munmap(buffer + 4096, 4096) == 0) {
        memset(buffer, 'q', 4096);
        written = write(fd, buffer, 8192);
        errno = 0;
        if (write(fd, buffer + 4096, 4096) < 0) fault_errno = errno;
        if (pwrite(fd, buffer, 4096, 4096) == 4096) {
            memset(buffer, 0, 4096);
            read_count = pread(fd, buffer, 8192, 0);
            data_ok = 1;
            for (size_t i = 0; i < 4096; i++) {
                if (buffer[i] != 'q') data_ok = 0;
            }
        }
        munmap(buffer, 4096);
    }
    bool sync_ok = fd >= 0 && fsync(fd) == 0;
    if (fd >= 0) close(fd);
    if (!omit_final_sync) sync();
    bool unmounted = umount(ADAPTER_MOUNT_POINT) == 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "partial-write", "value", written, written == 4096);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "write-fault", "value", fault_errno, fault_errno == EFAULT);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "partial-read", "value", read_count, read_count == 4096);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "read-data", "value", data_ok, data_ok == 1);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "sync-unmount", "value", sync_ok && unmounted, sync_ok && unmounted);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               written == 4096 && fault_errno == EFAULT && read_count == 4096 && data_ok && sync_ok && unmounted,
               SETUP_SUBTESTS + 5, SETUP_ASSERTIONS + 5);
}

static void run_ext4_alloc_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    const char *path = ADAPTER_MOUNT_POINT "/alloc.txt";
    const char *expected = "lc20-alloc\n";
    struct storage_setup setup;
    char roundtrip[256] = "";
    long written = -1;
    long fsync_result = -1;
    long size = -1;
    long unlink_result = -1;
    long after_unlink = 0;
    if (begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        int fd = open(path, O_WRONLY | O_CREAT | O_EXCL, 0640);
        if (fd >= 0) {
            written = write(fd, expected, strlen(expected));
            fsync_result = fsync(fd);
            close(fd);
        } else {
            diagnostic("ext4 alloc create failed: %s", strerror(errno));
        }
        read_file_base64(path, roundtrip, sizeof(roundtrip));
        struct stat status;
        if (stat(path, &status) == 0) {
            size = (long)status.st_size;
        }
        unlink_result = unlink(path);
        struct stat gone;
        after_unlink = (stat(path, &gone) == 0) ? 0 : 1;
        unmount_adapter_volume();
    } else {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool write_passed = written == 11;
    bool fsync_passed = fsync_result == 0;
    bool bytes_passed = strcmp(roundtrip, "bGMyMC1hbGxvYwo=") == 0;
    bool size_passed = size == 11;
    bool unlink_passed = unlink_result == 0;
    bool gone_passed = after_unlink == 1;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "create-write", "bytes_written", written, write_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "file-fsync", "result", fsync_result, fsync_passed);
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "reopen-read", "bytes", roundtrip, bytes_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "file-size", "bytes", size, size_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unlink", "result", unlink_result, unlink_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "after-unlink", "gone", after_unlink, gone_passed);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               write_passed && fsync_passed && bytes_passed && size_passed && unlink_passed && gone_passed,
               SETUP_SUBTESTS + 6, SETUP_ASSERTIONS + 6);
}

struct alloc_observation {
    const char *name;
    long value;
    long expected;
};

static bool alloc_zero_range(int fd, off_t offset, size_t length) {
    char buffer[4096];
    while (length != 0) {
        size_t count = length < sizeof(buffer) ? length : sizeof(buffer);
        if (pread(fd, buffer, count, offset) != (ssize_t)count) return false;
        for (size_t i = 0; i < count; i++) if (buffer[i] != 0) return false;
        offset += (off_t)count;
        length -= count;
    }
    return true;
}

static void run_ext4_alloc_matrix_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    const char *path = ADAPTER_MOUNT_POINT "/lc20-matrix";
    const char *blocker = ADAPTER_MOUNT_POINT "/lc20-blocker";
    struct alloc_observation observations[16];
    size_t count = 0;
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    int fd = open(path, O_RDWR | O_CREAT | O_EXCL, 0600);
    bool ok = fd >= 0;
    char block[4096];
    memset(block, 'a', sizeof(block));
    struct stat st;
#define OBS(name, actual, expected_value) do { \
        long value = (long)(actual); \
        observations[count++] = (struct alloc_observation){name, value, expected_value}; \
    } while (0)
    if (strcmp(active_case_id, "ext4.alloc-truncate") == 0) {
        for (int i = 0; i < 3 && ok; i++) ok = write(fd, block, sizeof(block)) == sizeof(block);
        ok = ok && fsync(fd) == 0 && fstat(fd, &st) == 0;
        OBS("initial-blocks", ok ? st.st_blocks : -1, 24);
        ok = ok && ftruncate(fd, 5000) == 0 && fstat(fd, &st) == 0;
        OBS("cross-size", ok ? st.st_size : -1, 5000);
        OBS("cross-blocks", ok ? st.st_blocks : -1, 16);
        ok = ok && ftruncate(fd, 100) == 0 && fstat(fd, &st) == 0;
        OBS("inside-size", ok ? st.st_size : -1, 100);
        OBS("inside-blocks", ok ? st.st_blocks : -1, 8);
        ok = ok && ftruncate(fd, 8192) == 0;
        OBS("tail-zero", ok && alloc_zero_range(fd, 100, 8092), 1);
    } else if (strcmp(active_case_id, "ext4.alloc-extend") == 0) {
        ok = ok && write(fd, "abc", 3) == 3 && ftruncate(fd, 8192) == 0;
        OBS("truncate-hole", ok && alloc_zero_range(fd, 3, 8189), 1);
        ok = ok && pwrite(fd, "z", 1, 12293) == 1 && fstat(fd, &st) == 0;
        OBS("write-size", ok ? st.st_size : -1, 12294);
        OBS("write-hole", ok && alloc_zero_range(fd, 8192, 4101), 1);
        char byte = 0;
        OBS("write-tail", ok && pread(fd, &byte, 1, 12293) == 1 && byte == 'z', 1);
    } else if (strcmp(active_case_id, "ext4.alloc-boundary") == 0) {
        ok = ok && pwrite(fd, block, sizeof(block), 0) == sizeof(block) && fsync(fd) == 0;
        int other = open(blocker, O_RDWR | O_CREAT | O_EXCL, 0600);
        ok = ok && other >= 0 && write(other, block, sizeof(block)) == sizeof(block) && fsync(other) == 0;
        if (other >= 0) close(other);
        ok = ok && pwrite(fd, block, sizeof(block), 4096) == sizeof(block) && fsync(fd) == 0;
        ok = ok && pwrite(fd, "WXYZ", 4, 4094) == 4;
        char bytes[6] = {0};
        OBS("boundary-bytes", ok && pread(fd, bytes, sizeof(bytes), 4093) == sizeof(bytes) && memcmp(bytes, "aWXYZa", 6) == 0, 1);
        OBS("boundary-size", ok && fstat(fd, &st) == 0 ? st.st_size : -1, 8192);
    } else if (strcmp(active_case_id, "ext4.alloc-depth") == 0) {
        for (int i = 0; i < 6 && ok; i++) ok = pwrite(fd, "x", 1, i * 8192) == 1 && fsync(fd) == 0;
        ok = ok && fstat(fd, &st) == 0;
        OBS("depth-size", ok ? st.st_size : -1, 40961);
        OBS("depth-blocks", ok ? st.st_blocks : -1, 56);
        ok = ok && ftruncate(fd, 16384) == 0 && fstat(fd, &st) == 0;
        OBS("collapse-size", ok ? st.st_size : -1, 16384);
        OBS("collapse-blocks", ok ? st.st_blocks : -1, 24);
        char byte = 0;
        OBS("collapse-data", ok && pread(fd, &byte, 1, 8192) == 1 && byte == 'x', 1);
        ok = ok && ftruncate(fd, 0) == 0 && fstat(fd, &st) == 0;
        OBS("empty-blocks", ok ? st.st_blocks : -1, 0);
        ok = ok && pwrite(fd, "x", 1, 0) == 1 && pwrite(fd, "x", 1, 8192) == 1 && fsync(fd) == 0 && fstat(fd, &st) == 0;
        OBS("inline-blocks", ok ? st.st_blocks : -1, 16);
        int retained = open(ADAPTER_MOUNT_POINT "/lc20-tree", O_RDWR | O_CREAT | O_EXCL, 0600);
        ok = ok && retained >= 0;
        for (int i = 0; i < 5 && ok; i++) ok = pwrite(retained, "x", 1, i * 8192) == 1 && fsync(retained) == 0;
        ok = ok && fstat(retained, &st) == 0;
        OBS("retained-size", ok ? st.st_size : -1, 32769);
        OBS("retained-blocks", ok ? st.st_blocks : -1, 48);
        if (retained >= 0 && close(retained) != 0) ok = false;
    } else if (strcmp(active_case_id, "ext4.alloc-unwritten") == 0) {
        ok = ok && syscall(SYS_fallocate, fd, 0, 0, 12288) == 0 && fstat(fd, &st) == 0;
        OBS("allocate-size", ok ? st.st_size : -1, 12288);
        OBS("allocate-blocks", ok ? st.st_blocks : -1, 24);
        OBS("unwritten-zero", ok && alloc_zero_range(fd, 0, 12288), 1);
        ok = ok && pwrite(fd, "z", 1, 4097) == 1;
        OBS("conversion-zero", ok && alloc_zero_range(fd, 0, 4097) && alloc_zero_range(fd, 4098, 8190), 1);
        char byte = 0;
        OBS("conversion-data", ok && pread(fd, &byte, 1, 4097) == 1 && byte == 'z', 1);
        ok = ok && syscall(SYS_fallocate, fd, FALLOC_FL_KEEP_SIZE, 16384, 8192) == 0 && fstat(fd, &st) == 0;
        OBS("keep-size", ok ? st.st_size : -1, 12288);
        OBS("keep-blocks", ok ? st.st_blocks : -1, 40);
        ok = ok && ftruncate(fd, 24576) == 0;
        OBS("keep-zero", ok && alloc_zero_range(fd, 12288, 12288), 1);
    } else {
        size_t chunk_size = 1024 * 1024;
        char *chunk = malloc(chunk_size);
        ok = ok && chunk != NULL;
        if (chunk != NULL) memset(chunk, 'q', chunk_size);
        bool short_write = false;
        bool full = false;
        long short_bytes = 0;
        int failure_errno = 0;
        size_t total = 0;
        for (int i = 0; i < 64 && ok; i++) {
            ssize_t n = write(fd, chunk, chunk_size);
            if (n > 0) { total += (size_t)n; if ((size_t)n < chunk_size) { short_write = true; short_bytes = (long)n; } }
            else { failure_errno = errno; full = n == -1 && errno == ENOSPC; break; }
        }
        OBS("short-write", short_write, 1);
        OBS("short-bytes", short_bytes, 16384);
        OBS("total-bytes", total, 11550720);
        OBS("enospc", full, 1);
        OBS("failure-errno", failure_errno, ENOSPC);
        OBS("full-fsync", ok ? fsync(fd) : -1, 0);
        char *readback = malloc(65536);
        bool data_ok = ok && total > 0 && readback != NULL;
        for (size_t offset = 0; offset < total && data_ok; offset += 65536) {
            size_t length = total - offset < 65536 ? total - offset : 65536;
            data_ok = pread(fd, readback, length, (off_t)offset) == (ssize_t)length && memcmp(readback, chunk, length) == 0;
        }
        OBS("full-data", data_ok, 1);
        free(readback);
        if (fd >= 0) { close(fd); fd = -1; }
        ok = ok && unlink(path) == 0;
        int replacement = open(path, O_RDWR | O_CREAT | O_EXCL, 0600);
        OBS("reclaimed", ok && replacement >= 0 && write(replacement, block, sizeof(block)) == sizeof(block), 1);
        if (replacement >= 0) close(replacement);
        free(chunk);
    }
#undef OBS
    if (fd >= 0 && close(fd) != 0) ok = false;
    unmount_adapter_volume();
    bool passed = ok;
    for (size_t i = 0; i < count; i++) {
        bool matched = observations[i].value == observations[i].expected;
        emit_integer_named(run_id, nonce, manifest_hash, payload_hash, observations[i].name, "value", observations[i].value, matched);
        passed = passed && matched;
    }
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed, SETUP_SUBTESTS + count, SETUP_ASSERTIONS + count);
}

static void run_ext4_write_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    const char *path = ADAPTER_MOUNT_POINT "/marker.txt";
    const char *expected = "lc19-journal\n";
    struct storage_setup setup;
    char roundtrip[256] = "";
    long written = -1;
    long fsync_result = -1;
    long size = -1;
    if (begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        int fd = open(path, O_WRONLY);
        if (fd >= 0) {
            written = write(fd, expected, strlen(expected));
            fsync_result = fsync(fd);
            close(fd);
        } else {
            diagnostic("ext4 write open failed: %s", strerror(errno));
        }
        read_file_base64(path, roundtrip, sizeof(roundtrip));
        struct stat status;
        if (stat(path, &status) == 0) {
            size = (long)status.st_size;
        }
        unmount_adapter_volume();
    } else {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool write_passed = written == 13;
    bool fsync_passed = fsync_result == 0;
    bool bytes_passed = strcmp(roundtrip, "bGMxOS1qb3VybmFsCg==") == 0;
    bool size_passed = size == 13;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "create-write", "bytes_written", written, write_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "file-fsync", "result", fsync_result, fsync_passed);
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "reopen-read", "bytes", roundtrip, bytes_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "file-size", "bytes", size, size_passed);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               write_passed && fsync_passed && bytes_passed && size_passed,
               SETUP_SUBTESTS + 4, SETUP_ASSERTIONS + 4);
}

static void run_ext4_read_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    run_ext4_file_case(run_id, nonce, manifest_hash, payload_hash,
                       "marker.txt", "bGMxNC1iYXNpYwo=", 11, false);
}

static void run_block_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    enum { DISK_SIZE = 16 * 1024 * 1024, TRANSFER_SIZE = 1024 * 1024, TAIL_SIZE = 4096 };
    const bool inject_error = strcmp(active_case_id, BLOCK_FLUSH_CASE_ID) == 0;
    struct storage_setup setup;
    const bool device_ready = setup_storage_device(&setup);
    long written = -1;
    long read_count = -1;
    long tail_count = -1;
    int flush_error = -1;
    bool data_ok = false;
    int fd = device_ready ? open(setup.device_path, O_RDWR) : -1;
    if (fd >= 0) {
        unsigned char *buffer = malloc(TRANSFER_SIZE);
        if (buffer != NULL) {
            unsigned char *expected = malloc(TRANSFER_SIZE);
            if (expected != NULL) {
                for (size_t i = 0; i < TRANSFER_SIZE; i++) {
                    expected[i] = (unsigned char)(i + i / 4096);
                }
                const off_t offset = DISK_SIZE - TRANSFER_SIZE;
                written = pwrite(fd, expected, TRANSFER_SIZE, offset);
                flush_error = fsync(fd) == 0 ? 0 : errno;
                read_count = pread(fd, buffer, TRANSFER_SIZE, offset);
                data_ok = read_count == TRANSFER_SIZE && memcmp(buffer, expected, TRANSFER_SIZE) == 0;
                tail_count = pread(fd, buffer, TAIL_SIZE * 2, DISK_SIZE - TAIL_SIZE);
                data_ok = data_ok && tail_count == TAIL_SIZE &&
                          memcmp(buffer, expected + TRANSFER_SIZE - TAIL_SIZE, TAIL_SIZE) == 0;
                free(expected);
            }
            free(buffer);
        }
        close(fd);
    }
    const bool serial_ok = setup.disk_found && strcmp(setup.serial, ADAPTER_SERIAL) == 0;
    const bool flush_ok = flush_error == (inject_error ? EIO : 0);
    const bool write_ok = written == TRANSFER_SIZE;
    const bool size_ok = read_count == TRANSFER_SIZE && tail_count == TAIL_SIZE;
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "setup-disk-identity", "serial", setup.serial, serial_ok);
    emit_text_named(run_id, nonce, manifest_hash, payload_hash, "setup-write-cache", "mode", setup.write_cache, setup.cache_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "setup-privilege", "uid", setup.uid, setup.privilege_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "block-write", "size", written, write_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "block-flush", "errno", flush_error, flush_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "large-read", "size", read_count, read_count == TRANSFER_SIZE);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "short-read", "size", tail_count, tail_count == TAIL_SIZE);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "data-readback", "match", data_ok, data_ok);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               serial_ok && setup.cache_ok && setup.privilege_ok && write_ok &&
               flush_ok && size_ok && data_ok, 8, 8);
}

static void run_block_stalled_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    enum { BLOCK_SIZE = 4096, TEST_OFFSET = 15 * 1024 * 1024 };
    struct storage_setup setup;
    bool device_ready = setup_storage_device(&setup);
    bool initial_read = false, write_failed = false, retry_consistent = false;
    int fd = device_ready ? open(setup.device_path, O_RDWR | O_DIRECT) : -1;
    if (fd >= 0) {
        _Alignas(BLOCK_SIZE) unsigned char original[BLOCK_SIZE], replacement[BLOCK_SIZE];
        initial_read = pread(fd, original, BLOCK_SIZE, TEST_OFFSET) == BLOCK_SIZE;
        if (initial_read) {
            for (size_t i = 0; i < sizeof(replacement); ++i) replacement[i] = original[i] ^ 0xff;
            ssize_t written = pwrite(fd, replacement, BLOCK_SIZE, TEST_OFFSET);
            int write_error = written < 0 ? errno : 0;
            write_failed = written == -1 && write_error == EIO;
            int flush_error = fsync(fd) == 0 ? 0 : errno;
            ssize_t reread = pread(fd, replacement, BLOCK_SIZE, TEST_OFFSET);
            int read_error = reread < 0 ? errno : 0;
            retry_consistent = (flush_error == EIO && reread == -1 && read_error == EIO) ||
                               (flush_error == 0 && reread == BLOCK_SIZE && memcmp(original, replacement, BLOCK_SIZE) == 0);
            diagnostic("stalled write=%zd errno=%d later flush errno=%d read=%zd errno=%d",
                       written, write_error, flush_error, reread, read_error);
        }
        close(fd);
    }
    bool serial_ok = setup.disk_found && strcmp(setup.serial, ADAPTER_SERIAL) == 0;
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "setup-disk-identity", "serial", setup.serial, serial_ok);
    emit_text_named(run_id, nonce, manifest_hash, payload_hash, "setup-write-cache", "mode", setup.write_cache, setup.cache_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "setup-privilege", "uid", setup.uid, setup.privilege_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "initial-read", "ok", initial_read, initial_read);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "stalled-write", "eio", write_failed, write_failed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "retry-state", "ok", retry_consistent, retry_consistent);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               serial_ok && setup.cache_ok && setup.privilege_ok && initial_read && write_failed && retry_consistent, 6, 6);
}

struct xfs_observation {
    unsigned long long entries, metadata, content, links, xattrs, holes;
    bool ok;
};

static unsigned long long xfs_hash(unsigned long long hash, const void *data, size_t size) {
    const unsigned char *bytes = data;
    for (size_t i = 0; i < size; i++) hash = (hash ^ bytes[i]) * 1099511628211ULL;
    return hash;
}

static unsigned long long xfs_hash_number(unsigned long long hash, unsigned long long number) {
    unsigned char bytes[8];
    for (unsigned int i = 0; i < 8; i++) bytes[i] = (unsigned char)(number >> (i * 8));
    return xfs_hash(hash, bytes, sizeof(bytes));
}

static int xfs_name_compare(const void *left, const void *right) {
    const char *const *a = left, *const *b = right;
    return strcmp(*a, *b);
}

static bool xfs_walk(const char *path, const char *relative, unsigned int depth, struct xfs_observation *obs) {
    if (depth > 16) return false;
    struct stat st;
    if (lstat(path, &st) != 0) return false;
    obs->metadata = xfs_hash(obs->metadata, relative, strlen(relative) + 1);
    unsigned long long fields[] = {st.st_mode, st.st_uid, st.st_gid, st.st_nlink, st.st_size, st.st_blocks,
        st.st_atim.tv_sec, st.st_atim.tv_nsec, st.st_mtim.tv_sec, st.st_mtim.tv_nsec, st.st_ctim.tv_sec, st.st_ctim.tv_nsec, st.st_rdev};
    for (size_t i = 0; i < sizeof(fields) / sizeof(fields[0]); i++) obs->metadata = xfs_hash_number(obs->metadata, fields[i]);
    struct statx extended;
    if (statx(AT_FDCWD, path, AT_SYMLINK_NOFOLLOW, STATX_BTIME, &extended) != 0 || !(extended.stx_mask & STATX_BTIME)) return false;
    obs->metadata = xfs_hash_number(obs->metadata, extended.stx_btime.tv_sec);
    obs->metadata = xfs_hash_number(obs->metadata, extended.stx_btime.tv_nsec);
    ssize_t names_len = llistxattr(path, NULL, 0);
    if (names_len < 0 || names_len > 65536) return false;
    char *names = malloc((size_t)names_len + 1);
    if (!names) return false;
    if (names_len && llistxattr(path, names, (size_t)names_len) != names_len) { free(names); return false; }
    char *sorted[1024]; size_t count = 0;
    for (size_t pos = 0; pos < (size_t)names_len;) {
        size_t length = strnlen(names + pos, (size_t)names_len - pos);
        if (length == (size_t)names_len - pos || count == 1024) { free(names); return false; }
        sorted[count++] = names + pos;
        pos += length + 1;
    }
    qsort(sorted, count, sizeof(sorted[0]), xfs_name_compare);
    obs->xattrs = xfs_hash(obs->xattrs, relative, strlen(relative) + 1);
    for (size_t i = 0; i < count; i++) {
        ssize_t length = lgetxattr(path, sorted[i], NULL, 0);
        if (length < 0 || length > 65536) { free(names); return false; }
        unsigned char *value = malloc((size_t)length + 1);
        if (!value) { free(names); return false; }
        ssize_t actual = lgetxattr(path, sorted[i], value, (size_t)length);
        if (actual != length) { free(value); free(names); return false; }
        obs->xattrs = xfs_hash(obs->xattrs, sorted[i], strlen(sorted[i]) + 1);
        obs->xattrs = xfs_hash_number(obs->xattrs, (unsigned long long)length);
        obs->xattrs = xfs_hash(obs->xattrs, value, (size_t)length);
        free(value);
    }
    free(names);
    if (S_ISLNK(st.st_mode)) {
        char target[1025];
        ssize_t length = readlink(path, target, sizeof(target));
        if (length < 0 || length == (ssize_t)sizeof(target)) return false;
        obs->links = xfs_hash(obs->links, relative, strlen(relative) + 1);
        obs->links = xfs_hash(obs->links, target, (size_t)length);
    } else if (S_ISREG(st.st_mode)) {
        int fd = open(path, O_RDONLY);
        if (fd < 0) return false;
        obs->holes = xfs_hash(obs->holes, relative, strlen(relative) + 1);
        off_t pos = 0;
        while (pos < st.st_size) {
            errno = 0;
            off_t data = lseek(fd, pos, SEEK_DATA);
            if (data < 0) { if (errno != ENXIO) { diagnostic("xfs SEEK_DATA %s: %s", path, strerror(errno)); close(fd); return false; } break; }
            off_t hole = lseek(fd, data, SEEK_HOLE);
            if (hole <= data || hole > st.st_size) { diagnostic("xfs SEEK_HOLE %s: data=%lld hole=%lld size=%lld errno=%d", path, (long long)data, (long long)hole, (long long)st.st_size, errno); close(fd); return false; }
            obs->holes = xfs_hash_number(xfs_hash_number(obs->holes, data), hole);
            pos = hole;
        }
        if (lseek(fd, 0, SEEK_SET) != 0) { close(fd); return false; }
        unsigned char buffer[65536];
        obs->content = xfs_hash(obs->content, relative, strlen(relative) + 1);
        ssize_t got;
        while ((got = read(fd, buffer, sizeof(buffer))) > 0) obs->content = xfs_hash(obs->content, buffer, (size_t)got);
        if (got < 0) { close(fd); return false; }
        close(fd);
    } else if (S_ISDIR(st.st_mode)) {
        struct dirent **entries = NULL;
        int count_dir = scandir(path, &entries, NULL, alphasort);
        if (count_dir < 0) return false;
        bool ok = true;
        obs->entries = xfs_hash(obs->entries, relative, strlen(relative) + 1);
        for (int i = 0; i < count_dir; i++) {
            struct dirent *item = entries[i];
            obs->entries = xfs_hash(obs->entries, item->d_name, strlen(item->d_name) + 1);
            obs->entries = xfs_hash_number(obs->entries, item->d_type);
            if (strcmp(item->d_name, ".") && strcmp(item->d_name, "..")) {
                char child[4096], rel[4096];
                int a = snprintf(child, sizeof(child), "%s/%s", path, item->d_name);
                int b = snprintf(rel, sizeof(rel), "%s/%s", relative, item->d_name);
                if (a < 0 || (size_t)a >= sizeof(child) || b < 0 || (size_t)b >= sizeof(rel) || !xfs_walk(child, rel, depth + 1, obs)) { diagnostic("xfs traversal failed at %s: %s", child, strerror(errno)); ok = false; }
            }
            free(item);
        }
        free(entries);
        if (!ok) return false;
    }
    return true;
}

static bool check_xfs_cached_seeks(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    const off_t page = 4096;
    const off_t unwritten = 32 * 1024 * 1024;
    const off_t hole = unwritten - page + 7;
    int fd = open(ADAPTER_MOUNT_POINT "/extents", O_RDONLY);
    unsigned char value = 1;
    bool ready = fd >= 0 && pread(fd, &value, 1, hole) == 1 && value == 0
        && pread(fd, &value, 1, unwritten + 7) == 1 && value == 0;
    off_t cached_hole = ready ? lseek(fd, hole, SEEK_HOLE) : -1;
    off_t cached_data = ready ? lseek(fd, hole, SEEK_DATA) : -1;
    off_t next_hole = ready ? lseek(fd, unwritten + 7, SEEK_HOLE) : -1;
    if (fd >= 0) close(fd);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "cached-hole", "offset", cached_hole, cached_hole == hole);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "cached-unwritten-data", "offset", cached_data, cached_data == unwritten);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "cached-unwritten-hole", "offset", next_hole, next_hole == unwritten + page);
    return cached_hole == hole && cached_data == unwritten && next_hole == unwritten + page;
}

static void run_xfs_read_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    struct xfs_observation obs = {14695981039346656037ULL, 14695981039346656037ULL, 14695981039346656037ULL,
        14695981039346656037ULL, 14695981039346656037ULL, 14695981039346656037ULL, true};
    obs.ok = xfs_walk(ADAPTER_MOUNT_POINT, "", 0, &obs);
    const char *names[] = {"entries", "metadata", "content", "links", "xattrs", "holes"};
    unsigned long long values[] = {obs.entries, obs.metadata, obs.content, obs.links, obs.xattrs, obs.holes};
    for (size_t i = 0; i < 6; i++) {
        unsigned char bytes[8]; char encoded[16];
        for (size_t j = 0; j < 8; j++) bytes[j] = (unsigned char)(values[i] >> (8 * j));
        base64_encode(bytes, sizeof(bytes), encoded, sizeof(encoded));
        emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, names[i], "digest", encoded, obs.ok);
    }
    bool sparse = strcmp(active_case_id, "xfs.read-sparse") == 0;
    bool seeks_ok = !sparse || check_xfs_cached_seeks(run_id, nonce, manifest_hash, payload_hash);
    unsigned extra = sparse ? 3 : 0;
    unmount_adapter_volume();
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               obs.ok && seeks_ok, SETUP_SUBTESTS + 6 + extra, SETUP_ASSERTIONS + 6 + extra);
}

static void run_xfs_recovery_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    char encoded[32];
    size_t count = read_file_base64(ADAPTER_MOUNT_POINT "/dirty-marker", encoded, sizeof(encoded));
    bool marker_ok = count == 10 && strcmp(encoded, "ZGlydHkteGZzCg==") == 0;
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "replayed-marker", "bytes", encoded, marker_ok);
    sync();
    int unmounted = umount(ADAPTER_MOUNT_POINT);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmounted, unmounted == 0);
    emit_final(run_id, nonce, manifest_hash, payload_hash, marker_ok && unmounted == 0, SETUP_SUBTESTS + 2, SETUP_ASSERTIONS + 2);
}

static bool timespec_after(struct timespec later, struct timespec earlier) {
    return later.tv_sec > earlier.tv_sec || (later.tv_sec == earlier.tv_sec && later.tv_nsec > earlier.tv_nsec);
}

static void run_xfs_journal_refusal_case(const char *run_id, const char *nonce, const char *manifest_hash,
                                        const char *payload_hash, const char *control) {
    struct storage_setup setup;
    mount_storage_volume(&setup, strcmp(control, "xfs-read-only-reference") == 0 ? MS_RDONLY : 0);
    emit_setup_observations(run_id, nonce, manifest_hash, payload_hash, &setup);
    if (!storage_setup_ok(&setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }

    int unnamed = open(ADAPTER_MOUNT_POINT, O_TMPFILE | O_RDWR | O_CLOEXEC, 0600);
    long unnamed_file = unnamed >= 0 ? 0 : errno;
    if (unnamed >= 0) close(unnamed);
    int readable = open(XFS_JOURNAL_MARKER_PATH, O_RDONLY | O_CLOEXEC);
    long shared_write = -1;
    if (readable >= 0) {
        void *mapping = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, readable, 0);
        shared_write = mapping == MAP_FAILED ? errno : 0;
        if (mapping != MAP_FAILED) {
            munmap(mapping, 4096);
        }
        close(readable);
    }
    long unmounted = umount(ADAPTER_MOUNT_POINT) == 0 ? 0 : errno;
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "unnamed-file", "errno", unnamed_file, unnamed_file == EROFS);
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "shared-writable-mmap", "errno", shared_write, shared_write == EACCES);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmounted, unmounted == 0);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               unnamed_file == EROFS && shared_write == EACCES && unmounted == 0,
               SETUP_SUBTESTS + 3, SETUP_ASSERTIONS + 3);
}

#define XFS_ATTRIBUTES_UID 1234
#define XFS_ATTRIBUTES_GID 4321
/* The mode that the seed image's 04755 marker has once chown has cleared the set-user-ID bit. */
#define XFS_ATTRIBUTES_MODE 0755
#define XFS_ATTRIBUTES_SUBTESTS 7

/* Before 1970 and after 2038, so that both ends of the timestamp format are used. */
static const struct timespec xfs_attributes_atime = {2209075200, 123456789};
static const struct timespec xfs_attributes_mtime = {-5, 500000001};

/* Requires the attributes that the writer case leaves, and emits one subtest for each. */
static bool check_xfs_attributes(const char *run_id, const char *nonce, const char *manifest_hash,
                                 const char *payload_hash, struct timespec earlier) {
    struct stat status;
    bool known = stat(XFS_JOURNAL_MARKER_PATH, &status) == 0;
    long uid = known ? (long)status.st_uid : -1;
    long gid = known ? (long)status.st_gid : -1;
    long mode = known ? (long)status.st_mode : -1;
    long atime = known ? (long)status.st_atim.tv_sec : 0;
    long mtime = known ? (long)status.st_mtim.tv_sec : 0;
    bool nanoseconds = known && status.st_atim.tv_nsec == xfs_attributes_atime.tv_nsec
        && status.st_mtim.tv_nsec == xfs_attributes_mtime.tv_nsec;
    bool advanced = known && timespec_after(status.st_ctim, earlier);
    bool uid_ok = uid == XFS_ATTRIBUTES_UID;
    bool gid_ok = gid == XFS_ATTRIBUTES_GID;
    bool mode_ok = mode == (S_IFREG | XFS_ATTRIBUTES_MODE);
    bool atime_ok = known && atime == xfs_attributes_atime.tv_sec;
    bool mtime_ok = known && mtime == xfs_attributes_mtime.tv_sec;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "uid", "value", uid, uid_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "gid", "value", gid, gid_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "mode", "value", mode, mode_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "atime", "seconds", atime, atime_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "mtime", "seconds", mtime, mtime_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "nanoseconds", "result", nanoseconds, nanoseconds);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "ctime-advanced", "result", advanced, advanced);
    return uid_ok && gid_ok && mode_ok && atime_ok && mtime_ok && nanoseconds && advanced;
}

static void run_xfs_journal_attributes_case(const char *run_id, const char *nonce, const char *manifest_hash,
                                            const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    struct stat before;
    bool seeded = stat(XFS_JOURNAL_MARKER_PATH, &before) == 0
        && before.st_mode == (S_IFREG | XFS_JOURNAL_REOPEN_MODE) && before.st_uid == 0 && before.st_gid == 0;
    long owned = chown(XFS_JOURNAL_MARKER_PATH, XFS_ATTRIBUTES_UID, XFS_ATTRIBUTES_GID) == 0 ? 0 : errno;
    struct timespec both[2] = {{1, 2}, xfs_attributes_mtime};
    struct timespec access_only[2] = {xfs_attributes_atime, {0, UTIME_OMIT}};
    long timed = utimensat(AT_FDCWD, XFS_JOURNAL_MARKER_PATH, both, 0) == 0
        && utimensat(AT_FDCWD, XFS_JOURNAL_MARKER_PATH, access_only, 0) == 0 ? 0 : errno;
    long synced = -1;
    int fd = open(XFS_JOURNAL_MARKER_PATH, O_RDONLY | O_CLOEXEC);
    if (fd >= 0) {
        synced = fsync(fd) == 0 ? 0 : errno;
        close(fd);
    }
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "seed", "result", seeded, seeded);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "chown", "result", owned, owned == 0);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "utimensat", "result", timed, timed == 0);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "fsync", "result", synced, synced == 0);
    bool kept = check_xfs_attributes(run_id, nonce, manifest_hash, payload_hash, before.st_ctim);
    long unmounted = umount(ADAPTER_MOUNT_POINT) == 0 ? 0 : errno;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmounted, unmounted == 0);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               seeded && owned == 0 && timed == 0 && synced == 0 && kept && unmounted == 0,
               SETUP_SUBTESTS + 5 + XFS_ATTRIBUTES_SUBTESTS, SETUP_ASSERTIONS + 5 + XFS_ATTRIBUTES_SUBTESTS);
}

static void run_xfs_journal_attributes_readback_case(const char *run_id, const char *nonce, const char *manifest_hash,
                                                     const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    struct timespec epoch = {XFS_FIXTURE_EPOCH, 0};
    bool kept = check_xfs_attributes(run_id, nonce, manifest_hash, payload_hash, epoch);
    char encoded[32];
    size_t count = read_file_base64(XFS_JOURNAL_MARKER_PATH, encoded, sizeof(encoded));
    bool marker_ok = count == 10 && strcmp(encoded, "eGZzLWNsZWFuCg==") == 0;
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "marker-read", "bytes", encoded, marker_ok);
    long unmounted = umount(ADAPTER_MOUNT_POINT) == 0 ? 0 : errno;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmounted, unmounted == 0);
    emit_final(run_id, nonce, manifest_hash, payload_hash, kept && marker_ok && unmounted == 0,
               SETUP_SUBTESTS + 2 + XFS_ATTRIBUTES_SUBTESTS, SETUP_ASSERTIONS + 2 + XFS_ATTRIBUTES_SUBTESTS);
}

static void run_xfs_journal_flush_error_case(const char *run_id, const char *nonce, const char *manifest_hash,
                                            const char *payload_hash, const char *control) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }

    int expected = strcmp(control, "xfs-healthy-flush-reference") == 0 ? 0 : EIO;
    int first = chmod(XFS_JOURNAL_MARKER_PATH, XFS_JOURNAL_MODE) == 0 ? 0 : errno;
    int fd = open(XFS_JOURNAL_MARKER_PATH, O_RDONLY | O_CLOEXEC);
    int flushed = -1;
    if (fd >= 0) {
        flushed = fsync(fd) == 0 ? 0 : errno;
        close(fd);
    }
    int second = chmod(XFS_JOURNAL_MARKER_PATH, XFS_JOURNAL_REOPEN_MODE) == 0 ? 0 : errno;
    diagnostic("journal flush results: first chmod=%d, fsync=%d, second chmod=%d", first, flushed, second);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "first-chmod", "expected-result", first == expected, first == expected);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "fsync-after-chmod", "expected-result", flushed == expected, flushed == expected);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "second-chmod", "expected-result", second == expected, second == expected);
    bool passed = first == expected && flushed == expected && second == expected;
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed, SETUP_SUBTESTS + 3, SETUP_ASSERTIONS + 3);
    if (passed) {
        for (;;) {
            pause();
        }
    }
}

struct xfs_stat_observer {
    pthread_barrier_t ready;
    atomic_bool done;
    mode_t modes[2];
    struct timespec ctimes[2];
    bool seen[2];
    bool coherent;
};

static bool same_timestamp(struct timespec lhs, struct timespec rhs) {
    return lhs.tv_sec == rhs.tv_sec && lhs.tv_nsec == rhs.tv_nsec;
}

static void observe_xfs_marker(struct xfs_stat_observer *observer) {
    struct stat status;
    if (stat(XFS_JOURNAL_MARKER_PATH, &status) != 0) {
        observer->coherent = false;
        return;
    }
    for (size_t i = 0; i < 2; i++) {
        if (status.st_mode == observer->modes[i]) {
            if (observer->seen[i] && !same_timestamp(observer->ctimes[i], status.st_ctim)) {
                observer->coherent = false;
            }
            observer->ctimes[i] = status.st_ctim;
            observer->seen[i] = true;
            return;
        }
    }
    observer->coherent = false;
}

static void *observe_xfs_chmod(void *arg) {
    struct xfs_stat_observer *observer = arg;
    observe_xfs_marker(observer);
    pthread_barrier_wait(&observer->ready);
    while (!atomic_load(&observer->done)) {
        observe_xfs_marker(observer);
    }
    observe_xfs_marker(observer);
    return NULL;
}

static void run_xfs_journal_chmod_case(const char *run_id, const char *nonce, const char *manifest_hash,
                                       const char *payload_hash, const char *control) {
    bool power_cut = strcmp(active_case_id, XFS_JOURNAL_CHMOD_CUT_CASE_ID) == 0;
    mode_t permissions = strcmp(active_case_id, XFS_JOURNAL_REOPEN_CASE_ID) == 0
                         ? XFS_JOURNAL_REOPEN_MODE : XFS_JOURNAL_MODE;
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    struct stat before;
    struct stat after;
    bool have_before = stat(XFS_JOURNAL_MARKER_PATH, &before) == 0;
    bool check_snapshot = strcmp(active_case_id, XFS_JOURNAL_CHMOD_CASE_ID) == 0;
    bool sequential_reference = strcmp(control, "xfs-stat-sequential-reference") == 0;
    struct xfs_stat_observer observer = {
        .done = false,
        .modes = {S_IFREG | XFS_JOURNAL_ORIGINAL_MODE, S_IFREG | XFS_JOURNAL_MODE},
        .coherent = true,
    };
    pthread_t reader;
    bool barrier_ready = check_snapshot && !sequential_reference
        && pthread_barrier_init(&observer.ready, NULL, 2) == 0;
    bool observing = barrier_ready && pthread_create(&reader, NULL, observe_xfs_chmod, &observer) == 0;
    if (observing) {
        pthread_barrier_wait(&observer.ready);
    }
    long chmod_result = chmod(XFS_JOURNAL_MARKER_PATH, permissions) == 0 ? 0 : errno;
    long fsync_result = -1;
    int fd = open(XFS_JOURNAL_MARKER_PATH, O_RDONLY | O_CLOEXEC);
    if (fd >= 0) {
        fsync_result = fsync(fd) == 0 ? 0 : errno;
        close(fd);
    } else {
        diagnostic("journal marker open failed: %s", strerror(errno));
    }
    bool have_after = stat(XFS_JOURNAL_MARKER_PATH, &after) == 0;
    bool snapshot_ok = sequential_reference && have_before && have_after
        && before.st_mode == observer.modes[0] && after.st_mode == observer.modes[1]
        && timespec_after(after.st_ctim, before.st_ctim);
    if (observing) {
        atomic_store(&observer.done, true);
        pthread_join(reader, NULL);
        snapshot_ok = have_before && have_after && observer.coherent && observer.seen[0] && observer.seen[1]
            && same_timestamp(observer.ctimes[0], before.st_ctim)
            && same_timestamp(observer.ctimes[1], after.st_ctim);
    }
    if (barrier_ready) {
        pthread_barrier_destroy(&observer.ready);
    }
    long mode = have_after ? (long)after.st_mode : -1;
    bool advanced = have_before && have_after && timespec_after(after.st_ctim, before.st_ctim);
    bool chmod_ok = chmod_result == 0;
    bool fsync_ok = fsync_result == 0;
    bool mode_ok = mode == (S_IFREG | permissions);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "chmod", "result", chmod_result, chmod_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "fsync", "result", fsync_result, fsync_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "mode", "value", mode, mode_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "ctime-advanced", "result", advanced, advanced);
    bool passed = chmod_ok && fsync_ok && mode_ok && advanced;
    if (check_snapshot) {
        emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "stat-snapshot", "result", snapshot_ok, snapshot_ok);
        passed = passed && snapshot_ok;
    }
    if (power_cut) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, passed, SETUP_SUBTESTS + 4, SETUP_ASSERTIONS + 4);
        if (passed) {
            for (;;) {
                pause();
            }
        }
        return;
    }
    sync();
    long unmounted = umount(ADAPTER_MOUNT_POINT) == 0 ? 0 : errno;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmounted, unmounted == 0);
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed && unmounted == 0,
               SETUP_SUBTESTS + 5 + check_snapshot, SETUP_ASSERTIONS + 5 + check_snapshot);
}

static void run_xfs_journal_readback_case(const char *run_id, const char *nonce, const char *manifest_hash,
                                          const char *payload_hash) {
    bool torn = is_xfs_journal_torn_first_case();
    mode_t permissions = XFS_JOURNAL_MODE;
    if (torn) {
        permissions = XFS_JOURNAL_ORIGINAL_MODE;
    } else if (strcmp(active_case_id, XFS_JOURNAL_REOPEN_READBACK_CASE_ID) == 0) {
        permissions = XFS_JOURNAL_REOPEN_MODE;
    }
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    struct stat status;
    bool have_status = stat(XFS_JOURNAL_MARKER_PATH, &status) == 0;
    long mode = have_status ? (long)status.st_mode : -1;
    struct timespec epoch = {XFS_FIXTURE_EPOCH, 0};
    bool advanced = have_status && timespec_after(status.st_ctim, epoch);
    bool ctime_ok = torn ? have_status && status.st_ctim.tv_sec == epoch.tv_sec && status.st_ctim.tv_nsec == epoch.tv_nsec
                        : advanced;
    char encoded[32];
    size_t count = read_file_base64(XFS_JOURNAL_MARKER_PATH, encoded, sizeof(encoded));
    bool marker_ok = count == 10 && strcmp(encoded, "eGZzLWNsZWFuCg==") == 0;
    bool mode_ok = mode == (S_IFREG | permissions);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "mode", "value", mode, mode_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, torn ? "ctime-unchanged" : "ctime-advanced", "result", ctime_ok, ctime_ok);
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "marker-read", "bytes", encoded, marker_ok);
    sync();
    long unmounted = umount(ADAPTER_MOUNT_POINT) == 0 ? 0 : errno;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmounted, unmounted == 0);
    emit_final(run_id, nonce, manifest_hash, payload_hash, mode_ok && ctime_ok && marker_ok && unmounted == 0,
               SETUP_SUBTESTS + 4, SETUP_ASSERTIONS + 4);
}

#define XFS_ALLOC_APPEND_BYTES 200003
#define XFS_ALLOC_OVERWRITE_OFFSET 5
#define XFS_ALLOC_SPARSE_OFFSET 1000000
#define XFS_ALLOC_SPARSE_BYTES 9000
#define XFS_ALLOC_FILL_OFFSET 700001
#define XFS_ALLOC_FILL_BYTES 5000
#define XFS_ALLOC_SIZE (XFS_ALLOC_SPARSE_OFFSET + XFS_ALLOC_SPARSE_BYTES)
/* The blocks that the append, the sparse write and the fill add. */
#define XFS_ALLOC_NEW_BLOCKS (48 + 3 + 3)
#define XFS_ALLOC_CUT_OFFSET 4096
#define XFS_ALLOC_CUT_BYTES 8192
#define XFS_ALLOC_CHUNK (1 << 20)
#define ADAPTER_XFS_DISK_BYTES 335544320LL
#define XFS_MARKER "xfs-clean\n"
#define XFS_MARKER_BYTES (sizeof(XFS_MARKER) - 1)

static unsigned char xfs_model[XFS_ALLOC_CHUNK];
static unsigned char xfs_actual[XFS_ALLOC_CHUNK];

static void fill_xfs_pattern(size_t offset, size_t length) {
    for (size_t i = offset; i < offset + length; i++) xfs_model[i] = (unsigned char)(i * 31 % 251 + 1);
}

static size_t build_xfs_alloc_model(void) {
    memset(xfs_model, 0, sizeof(xfs_model));
    memcpy(xfs_model, XFS_MARKER, XFS_MARKER_BYTES);
    fill_xfs_pattern(XFS_MARKER_BYTES, XFS_ALLOC_APPEND_BYTES);
    fill_xfs_pattern(XFS_ALLOC_OVERWRITE_OFFSET, 9);
    fill_xfs_pattern(XFS_ALLOC_SPARSE_OFFSET, XFS_ALLOC_SPARSE_BYTES);
    fill_xfs_pattern(XFS_ALLOC_FILL_OFFSET, XFS_ALLOC_FILL_BYTES);
    return XFS_ALLOC_SIZE;
}

static bool write_xfs_model(int fd, size_t offset, size_t length) {
    return pwrite(fd, xfs_model + offset, length, (off_t)offset) == (ssize_t)length;
}

static bool xfs_marker_matches(size_t size) {
    struct stat status;
    int fd = open(XFS_JOURNAL_MARKER_PATH, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return false;
    size_t count = 0;
    ssize_t part;
    while (count < sizeof(xfs_actual) && (part = pread(fd, xfs_actual + count, sizeof(xfs_actual) - count, (off_t)count)) > 0) {
        count += (size_t)part;
    }
    bool matches = fstat(fd, &status) == 0 && status.st_size == (off_t)size && count == size
        && memcmp(xfs_actual, xfs_model, size) == 0;
    close(fd);
    return matches;
}

static bool xfs_marker_has_hole(void) {
    int fd = open(XFS_JOURNAL_MARKER_PATH, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return false;
    off_t hole = lseek(fd, 400000, SEEK_HOLE);
    off_t data = lseek(fd, 800000, SEEK_DATA);
    close(fd);
    return hole == 400000 && data > 800000 && data <= XFS_ALLOC_SPARSE_OFFSET;
}

/* A mapping may be refused, but a store through it must not get lost. A refusal must leave the old mapping. */
static bool xfs_mapped_store_is_kept(int fd) {
    unsigned char *old = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (old == MAP_FAILED) return false;
    old[0] = 0x5a;
    unsigned char *mapping = mmap(old, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_FIXED, fd, 0);
    if (mapping == MAP_FAILED) {
        return errno == ENODEV && msync(old, 4096, MS_ASYNC) == 0 && old[0] == 0x5a && munmap(old, 4096) == 0;
    }
    unsigned char byte = 0;
    unsigned char stored = (unsigned char)~xfs_model[0];
    mapping[0] = stored;
    bool kept = msync(mapping, 4096, MS_SYNC) == 0 && pread(fd, &byte, 1, 0) == 1 && byte == stored;
    munmap(mapping, 4096);
    return kept && write_xfs_model(fd, 0, 1);
}

struct xfs_mapper {
    int fd;
    atomic_bool done;
    bool mapped;
};

static void *map_xfs_marker(void *arg) {
    struct xfs_mapper *mapper = arg;
    mapper->mapped = true;
    do {
        void *mapping = mmap(NULL, 4096, PROT_READ, MAP_SHARED, mapper->fd, 0);
        if (mapping == MAP_FAILED || munmap(mapping, 4096) != 0) mapper->mapped = false;
    } while (!atomic_load(&mapper->done));
    return NULL;
}

/* Each write faults its buffer in while another thread changes the same address space. */
static bool xfs_write_races_with_mmap(int fd) {
    struct xfs_mapper mapper = {.fd = fd, .done = false};
    pthread_t thread;
    if (pthread_create(&thread, NULL, map_xfs_marker, &mapper) != 0) return false;
    bool written = true;
    for (int i = 0; written && i < 64; i++) {
        void *cold = mmap(NULL, 4096, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        written = cold != MAP_FAILED && pwrite(fd, cold, 4096, 0) == 4096 && munmap(cold, 4096) == 0;
    }
    atomic_store(&mapper.done, true);
    pthread_join(thread, NULL);
    return written && mapper.mapped && write_xfs_model(fd, 0, 4096);
}

static void run_xfs_alloc_write_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    size_t size = build_xfs_alloc_model();
    struct statfs before, after;
    struct stat status;
    bool have_before = statfs(ADAPTER_MOUNT_POINT, &before) == 0;
    int fd = open(XFS_JOURNAL_MARKER_PATH, O_RDWR | O_CLOEXEC);
    int appender = open(XFS_JOURNAL_MARKER_PATH, O_WRONLY | O_APPEND | O_CLOEXEC);
    const unsigned char *mapping = mmap(NULL, 4096, PROT_READ, MAP_SHARED, fd, 0);
    bool mapped = mapping != MAP_FAILED && mapping[0] == XFS_MARKER[0];
    bool appended = write(appender, xfs_model + XFS_MARKER_BYTES, XFS_ALLOC_APPEND_BYTES) == XFS_ALLOC_APPEND_BYTES;
    bool overwritten = write_xfs_model(fd, XFS_ALLOC_OVERWRITE_OFFSET, 9);
    bool coherent = mapped && memcmp(mapping, xfs_model, 4096) == 0;
    bool sparse = write_xfs_model(fd, XFS_ALLOC_SPARSE_OFFSET, XFS_ALLOC_SPARSE_BYTES);
    bool filled = write_xfs_model(fd, XFS_ALLOC_FILL_OFFSET, XFS_ALLOC_FILL_BYTES);
    bool kept = xfs_mapped_store_is_kept(fd);
    bool raced = xfs_write_races_with_mmap(fd);
    bool synced = fsync(fd) == 0;
    bool counted = have_before && statfs(ADAPTER_MOUNT_POINT, &after) == 0
        && before.f_bfree >= after.f_bfree + XFS_ALLOC_NEW_BLOCKS;
    bool advanced = fstat(fd, &status) == 0 && status.st_mtim.tv_sec > XFS_FIXTURE_EPOCH
        && status.st_blocks >= XFS_ALLOC_NEW_BLOCKS * 8;
    bool matches = xfs_marker_matches(size);
    bool hole = xfs_marker_has_hole();
    if (mapping != MAP_FAILED) munmap((void *)mapping, 4096);
    close(appender);
    close(fd);
    sync();
    long unmounted = umount(ADAPTER_MOUNT_POINT) == 0 ? 0 : errno;
    const struct { const char *name; bool ok; } checks[] = {
        {"append", appended}, {"overwrite", overwritten}, {"mapped-read", coherent}, {"sparse-write", sparse},
        {"hole-fill", filled}, {"mapped-store", kept}, {"write-during-mmap", raced}, {"fsync", synced}, {"free-blocks", counted},
        {"times-and-blocks", advanced}, {"content", matches}, {"seek-hole", hole}, {"unmount", unmounted == 0},
    };
    size_t count = sizeof(checks) / sizeof(checks[0]);
    bool passed = true;
    for (size_t i = 0; i < count; i++) {
        emit_integer_named(run_id, nonce, manifest_hash, payload_hash, checks[i].name, "ok", checks[i].ok, checks[i].ok);
        passed = passed && checks[i].ok;
    }
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed, SETUP_SUBTESTS + count, SETUP_ASSERTIONS + count);
}

/* A failed flush leaves the data on the device, so later reads must not return what the cache held before. */
static void run_xfs_alloc_flush_error_case(const char *run_id, const char *nonce, const char *manifest_hash,
                                           const char *payload_hash, const char *control) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    static const char replacement[] = "replaced!\n";
    int expected = strcmp(control, "xfs-healthy-flush-reference") == 0 ? 0 : EIO;
    char actual[sizeof(replacement)] = "";
    int fd = open(XFS_JOURNAL_MARKER_PATH, O_RDWR | O_CLOEXEC);
    bool warmed = pread(fd, actual, sizeof(actual), 0) == XFS_MARKER_BYTES && memcmp(actual, XFS_MARKER, XFS_MARKER_BYTES) == 0;
    int error = pwrite(fd, replacement, XFS_MARKER_BYTES, 0) == XFS_MARKER_BYTES ? 0 : errno;
    bool current = pread(fd, actual, sizeof(actual), 0) == XFS_MARKER_BYTES && memcmp(actual, replacement, XFS_MARKER_BYTES) == 0;
    close(fd);
    diagnostic("overwrite with a failing flush: error=%d, read back \"%.9s\"", error, actual);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "cached-read", "ok", warmed, warmed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "overwrite", "expected-result", error == expected, error == expected);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "read-back", "ok", current, current);
    bool passed = warmed && error == expected && current;
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed, SETUP_SUBTESTS + 3, SETUP_ASSERTIONS + 3);
    if (passed) {
        for (;;) {
            pause();
        }
    }
}

static void run_xfs_alloc_enospc_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    fill_xfs_pattern(0, sizeof(xfs_model));
    int fd = open(XFS_JOURNAL_MARKER_PATH, O_RDWR | O_CLOEXEC);
    off_t end = 0;
    long error = 0;
    while (fd >= 0 && end < (off_t)ADAPTER_XFS_DISK_BYTES) {
        size_t skipped = (size_t)end % sizeof(xfs_model);
        ssize_t written = pwrite(fd, xfs_model + skipped, sizeof(xfs_model) - skipped, end);
        if (written < 0) { error = errno; break; }
        end += written;
    }
    diagnostic("the volume was full after %lld bytes", (long long)end);
    bool overwritten = write_xfs_model(fd, 0, 4096) && fsync(fd) == 0;
    struct stat status;
    bool sized = fstat(fd, &status) == 0 && status.st_size == end && end > (off_t)ADAPTER_XFS_DISK_BYTES / 2;
    bool last = end >= 4096 && pread(fd, xfs_actual, 4096, end - 4096) == 4096;
    for (size_t i = 0; last && i < 4096; i++) {
        last = xfs_actual[i] == xfs_model[(size_t)(end - 4096 + (off_t)i) % sizeof(xfs_model)];
    }
    close(fd);
    sync();
    long unmounted = umount(ADAPTER_MOUNT_POINT) == 0 ? 0 : errno;
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "full-volume", "errno", error, error == ENOSPC);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "size", "ok", sized, sized);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "last-block", "ok", last, last);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "overwrite", "ok", overwritten, overwritten);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmounted, unmounted == 0);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               error == ENOSPC && sized && last && overwritten && unmounted == 0, SETUP_SUBTESTS + 5, SETUP_ASSERTIONS + 5);
}

static size_t build_xfs_cut_model(bool written) {
    memset(xfs_model, 0, sizeof(xfs_model));
    memcpy(xfs_model, XFS_MARKER, XFS_MARKER_BYTES);
    if (!written) return XFS_MARKER_BYTES;
    fill_xfs_pattern(XFS_ALLOC_CUT_OFFSET, XFS_ALLOC_CUT_BYTES);
    return XFS_ALLOC_CUT_OFFSET + XFS_ALLOC_CUT_BYTES;
}

static void run_xfs_alloc_append_cut_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    size_t size = build_xfs_cut_model(true);
    int fd = open(XFS_JOURNAL_MARKER_PATH, O_RDWR | O_CLOEXEC);
    bool written = write_xfs_model(fd, XFS_ALLOC_CUT_OFFSET, XFS_ALLOC_CUT_BYTES) && fsync(fd) == 0;
    bool matches = xfs_marker_matches(size);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "write", "ok", written, written);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "content", "ok", matches, matches);
    emit_final(run_id, nonce, manifest_hash, payload_hash, written && matches, SETUP_SUBTESTS + 2, SETUP_ASSERTIONS + 2);
    if (written && matches) {
        for (;;) {
            pause();
        }
    }
}

#define XFS_TRUNCATE_KEPT 150000
#define XFS_TRUNCATE_FILL_OFFSET 300000
#define XFS_TRUNCATE_FILL_BYTES 5000
#define XFS_TRUNCATE_SIZE 500000
#define XFS_TRUNCATE_CUT_SIZE 5
#define XFS_TRUNCATE_CUT_OFFSET 20480
#define XFS_TRUNCATE_CUT_BYTES 4096

static size_t build_xfs_truncate_cut_model(void) {
    build_xfs_cut_model(true);
    fill_xfs_pattern(XFS_TRUNCATE_CUT_OFFSET, XFS_TRUNCATE_CUT_BYTES);
    return XFS_TRUNCATE_CUT_OFFSET + XFS_TRUNCATE_CUT_BYTES;
}

static size_t build_xfs_truncate_model(void) {
    memset(xfs_model, 0, sizeof(xfs_model));
    fill_xfs_pattern(0, XFS_TRUNCATE_KEPT);
    fill_xfs_pattern(XFS_TRUNCATE_FILL_OFFSET, XFS_TRUNCATE_FILL_BYTES);
    return XFS_TRUNCATE_SIZE;
}

/* Reads a byte through a mapping in a child process, and returns the signal that ended it. */
static int xfs_mapped_read_signal(const unsigned char *address) {
    pid_t child = fork();
    if (child == 0) {
        _exit(*(volatile const unsigned char *)address == 0xff);
    }
    int status;
    if (child < 0 || waitpid(child, &status, 0) != child) return -1;
    return WIFSIGNALED(status) ? WTERMSIG(status) : 0;
}

static void run_xfs_alloc_truncate_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    struct statfs before, emptied;
    struct stat status;
    const size_t page = 4096, last_page = XFS_TRUNCATE_KEPT / page * page, tail = XFS_TRUNCATE_KEPT - last_page;
    bool have_before = statfs(ADAPTER_MOUNT_POINT, &before) == 0;
    int fd = open(XFS_JOURNAL_MARKER_PATH, O_RDWR | O_CLOEXEC);
    fill_xfs_pattern(0, sizeof(xfs_model));
    bool written = write_xfs_model(fd, 0, 200000) && write_xfs_model(fd, 400000, 200000) && write_xfs_model(fd, 700000, 5000)
        && fsync(fd) == 0;
    int truncating = open(XFS_JOURNAL_MARKER_PATH, O_WRONLY | O_TRUNC | O_CLOEXEC);
    bool empty = truncating >= 0 && close(truncating) == 0 && fstat(fd, &status) == 0 && status.st_size == 0 && status.st_blocks == 0;
    bool freed = have_before && statfs(ADAPTER_MOUNT_POINT, &emptied) == 0 && emptied.f_bfree >= before.f_bfree;

    bool rewritten = write_xfs_model(fd, 0, 200000) && write_xfs_model(fd, 400000, 200000);
    const unsigned char *mapping = mmap(NULL, 200000, PROT_READ, MAP_SHARED, fd, 0);
    bool mapped = mapping != MAP_FAILED && memcmp(mapping, xfs_model, 200000) == 0;
    bool shrunk = ftruncate(fd, XFS_TRUNCATE_KEPT) == 0 && fstat(fd, &status) == 0 && status.st_size == XFS_TRUNCATE_KEPT
        && status.st_blocks * 512 < XFS_TRUNCATE_KEPT + 65536;
    memset(xfs_model, 0, sizeof(xfs_model));
    bool cleared = mapped && memcmp(mapping + last_page + tail, xfs_model, page - tail) == 0;
    int after_end = mapped ? xfs_mapped_read_signal(mapping + last_page + page) : -1;
    size_t size = build_xfs_truncate_model();
    bool grown = ftruncate(fd, XFS_TRUNCATE_SIZE) == 0;
    bool readable = mapped && memcmp(mapping, xfs_model, 200000) == 0;
    bool filled = write_xfs_model(fd, XFS_TRUNCATE_FILL_OFFSET, XFS_TRUNCATE_FILL_BYTES);
    bool synced = fsync(fd) == 0;
    bool matches = xfs_marker_matches(size);
    bool sparse = fstat(fd, &status) == 0 && status.st_blocks * 512 < XFS_TRUNCATE_SIZE / 2;
    if (mapping != MAP_FAILED) munmap((void *)mapping, 200000);
    close(fd);
    sync();
    long unmounted = umount(ADAPTER_MOUNT_POINT) == 0 ? 0 : errno;
    diagnostic("a mapped read after the end ended with signal %d", after_end);
    const struct { const char *name; bool ok; } checks[] = {
        {"write", written}, {"open-truncate", empty}, {"free-blocks", freed}, {"rewrite", rewritten}, {"shrink", shrunk},
        {"mapped-tail", cleared}, {"mapped-after-end", after_end == SIGBUS}, {"grow", grown}, {"mapped-grown", readable},
        {"hole-fill", filled}, {"fsync", synced}, {"content", matches}, {"sparse", sparse}, {"unmount", unmounted == 0},
    };
    size_t count = sizeof(checks) / sizeof(checks[0]);
    bool passed = true;
    for (size_t i = 0; i < count; i++) {
        emit_integer_named(run_id, nonce, manifest_hash, payload_hash, checks[i].name, "ok", checks[i].ok, checks[i].ok);
        passed = passed && checks[i].ok;
    }
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed, SETUP_SUBTESTS + count, SETUP_ASSERTIONS + count);
}

/* Truncating to the middle of the first block frees two extents, each in its own transaction. */
static void run_xfs_alloc_truncate_cut_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    build_xfs_truncate_cut_model();
    int fd = open(XFS_JOURNAL_MARKER_PATH, O_RDWR | O_CLOEXEC);
    bool written = write_xfs_model(fd, XFS_ALLOC_CUT_OFFSET, XFS_ALLOC_CUT_BYTES)
        && write_xfs_model(fd, XFS_TRUNCATE_CUT_OFFSET, XFS_TRUNCATE_CUT_BYTES) && fsync(fd) == 0;
    bool shrunk = ftruncate(fd, XFS_TRUNCATE_CUT_SIZE) == 0 && fsync(fd) == 0;
    bool matches = xfs_marker_matches(XFS_TRUNCATE_CUT_SIZE);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "write", "ok", written, written);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "truncate", "ok", shrunk, shrunk);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "content", "ok", matches, matches);
    bool passed = written && shrunk && matches;
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed, SETUP_SUBTESTS + 3, SETUP_ASSERTIONS + 3);
    if (passed) {
        for (;;) {
            pause();
        }
    }
}

#define XFS_FALLOC_KEPT_OFFSET 100000
#define XFS_FALLOC_KEPT_BYTES 200000
#define XFS_FALLOC_SIZE 400000
#define XFS_FALLOC_FIRST_OFFSET 120000
#define XFS_FALLOC_FIRST_BYTES 5000
#define XFS_FALLOC_SECOND_OFFSET 310000
#define XFS_FALLOC_SECOND_BYTES 20000
#define XFS_FALLOC_CUT_BYTES 16384

static size_t build_xfs_falloc_model(void) {
    memset(xfs_model, 0, sizeof(xfs_model));
    memcpy(xfs_model, XFS_MARKER, XFS_MARKER_BYTES);
    fill_xfs_pattern(XFS_FALLOC_FIRST_OFFSET, XFS_FALLOC_FIRST_BYTES);
    fill_xfs_pattern(XFS_FALLOC_SECOND_OFFSET, XFS_FALLOC_SECOND_BYTES);
    return XFS_FALLOC_SIZE;
}

/* Preallocated blocks count as used, but read as zeros and as holes until something writes to them. */
static void run_xfs_alloc_falloc_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    struct statfs before, after;
    struct stat status, repeated;
    const off_t first_page = XFS_FALLOC_FIRST_OFFSET / 4096 * 4096;
    bool have_before = statfs(ADAPTER_MOUNT_POINT, &before) == 0;
    int fd = open(XFS_JOURNAL_MARKER_PATH, O_RDWR | O_CLOEXEC);
    size_t size = build_xfs_falloc_model();
    bool kept = fallocate(fd, FALLOC_FL_KEEP_SIZE, XFS_FALLOC_KEPT_OFFSET, XFS_FALLOC_KEPT_BYTES) == 0
        && fstat(fd, &status) == 0 && status.st_size == (off_t)XFS_MARKER_BYTES && status.st_blocks * 512 >= XFS_FALLOC_KEPT_BYTES;
    bool grown = ftruncate(fd, 200000) == 0 && fstat(fd, &repeated) == 0 && repeated.st_size == 200000
        && repeated.st_blocks == status.st_blocks;
    bool extended = fallocate(fd, 0, 300000, XFS_FALLOC_SIZE - 300000) == 0
        && fstat(fd, &status) == 0 && status.st_size == XFS_FALLOC_SIZE;
    bool same = fallocate(fd, 0, XFS_FALLOC_KEPT_OFFSET, XFS_FALLOC_KEPT_BYTES) == 0
        && fstat(fd, &repeated) == 0 && repeated.st_size == status.st_size && repeated.st_blocks == status.st_blocks;
    bool counted = have_before && fsync(fd) == 0 && statfs(ADAPTER_MOUNT_POINT, &after) == 0
        && before.f_bfree >= after.f_bfree + (XFS_FALLOC_SIZE - XFS_FALLOC_KEPT_OFFSET) / 4096;
    bool written = write_xfs_model(fd, XFS_FALLOC_FIRST_OFFSET, XFS_FALLOC_FIRST_BYTES) && fsync(fd) == 0;
    bool sought = lseek(fd, 102400, SEEK_DATA) == first_page && lseek(fd, 102400, SEEK_HOLE) == 102400;
    const unsigned char *mapping = mmap(NULL, XFS_FALLOC_SIZE, PROT_READ, MAP_SHARED, fd, 0);
    bool mapped = mapping != MAP_FAILED && mapping[XFS_FALLOC_SECOND_OFFSET] == 0;
    written = written && write_xfs_model(fd, XFS_FALLOC_SECOND_OFFSET, XFS_FALLOC_SECOND_BYTES) && fsync(fd) == 0;
    mapped = mapped && memcmp(mapping, xfs_model, size) == 0;
    bool reused = fstat(fd, &repeated) == 0 && repeated.st_blocks == status.st_blocks;
    bool matches = xfs_marker_matches(size);
    if (mapping != MAP_FAILED) munmap((void *)mapping, XFS_FALLOC_SIZE);
    close(fd);
    sync();
    long unmounted = umount(ADAPTER_MOUNT_POINT) == 0 ? 0 : errno;
    const struct { const char *name; bool ok; } checks[] = {
        {"keep-size", kept}, {"grow-inside", grown}, {"extend", extended}, {"repeat", same}, {"free-blocks", counted}, {"write", written},
        {"seek", sought}, {"mapped-read", mapped}, {"same-blocks", reused}, {"content", matches}, {"unmount", unmounted == 0},
    };
    size_t count = sizeof(checks) / sizeof(checks[0]);
    bool passed = true;
    for (size_t i = 0; i < count; i++) {
        emit_integer_named(run_id, nonce, manifest_hash, payload_hash, checks[i].name, "ok", checks[i].ok, checks[i].ok);
        passed = passed && checks[i].ok;
    }
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed, SETUP_SUBTESTS + count, SETUP_ASSERTIONS + count);
}

static size_t build_xfs_falloc_cut_model(bool written) {
    memset(xfs_model, 0, sizeof(xfs_model));
    memcpy(xfs_model, XFS_MARKER, XFS_MARKER_BYTES);
    if (written) fill_xfs_pattern(XFS_ALLOC_CUT_OFFSET + 4096, 4096);
    return XFS_ALLOC_CUT_OFFSET + XFS_FALLOC_CUT_BYTES;
}

/* A write to the second of four unwritten blocks splits their extent in three. */
static void run_xfs_alloc_falloc_cut_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    size_t size = build_xfs_falloc_cut_model(true);
    int fd = open(XFS_JOURNAL_MARKER_PATH, O_RDWR | O_CLOEXEC);
    bool allocated = fallocate(fd, 0, XFS_ALLOC_CUT_OFFSET, XFS_FALLOC_CUT_BYTES) == 0 && fsync(fd) == 0;
    bool written = write_xfs_model(fd, XFS_ALLOC_CUT_OFFSET + 4096, 4096) && fsync(fd) == 0;
    bool matches = xfs_marker_matches(size);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "allocate", "ok", allocated, allocated);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "write", "ok", written, written);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "content", "ok", matches, matches);
    bool passed = allocated && written && matches;
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed, SETUP_SUBTESTS + 3, SETUP_ASSERTIONS + 3);
    if (passed) {
        for (;;) {
            pause();
        }
    }
}

#define XFS_PUNCH_WRITTEN 400000
#define XFS_PUNCH_SIZE 420000
/* The punched range covers blocks 25 to 47 and parts of their neighbors. */
#define XFS_PUNCH_OFFSET 100100
#define XFS_PUNCH_BYTES 100000
#define XFS_PUNCH_BLOCKS 23
#define XFS_PUNCH_ZEROED_OFFSET 250000
#define XFS_PUNCH_ZEROED_BYTES 20000
#define XFS_PUNCH_TAIL_OFFSET 390000
#define XFS_PUNCH_FILL_OFFSET 150000
#define XFS_PUNCH_FILL_BYTES 5000
/* The cut case clears the ends of the first and the last written block and frees the two between them. */
#define XFS_PUNCH_CUT_OFFSET (XFS_ALLOC_CUT_OFFSET + 100)
#define XFS_PUNCH_CUT_BYTES (3 * 4096)
#define XFS_PUNCH_CUT_SIZE (XFS_ALLOC_CUT_OFFSET + 4 * 4096)

static size_t build_xfs_punch_model(void) {
    memset(xfs_model, 0, sizeof(xfs_model));
    fill_xfs_pattern(0, XFS_PUNCH_TAIL_OFFSET);
    memset(xfs_model + XFS_PUNCH_OFFSET, 0, XFS_PUNCH_BYTES);
    memset(xfs_model + XFS_PUNCH_ZEROED_OFFSET, 0, XFS_PUNCH_ZEROED_BYTES);
    fill_xfs_pattern(XFS_PUNCH_FILL_OFFSET, XFS_PUNCH_FILL_BYTES);
    return XFS_PUNCH_SIZE;
}

/* A punched range loses its blocks and a zeroed one gets unwritten ones. Mapped pages must show the zeros. */
static void run_xfs_alloc_punch_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    struct statfs full, freed;
    struct stat before, status;
    const off_t first_hole = (XFS_PUNCH_OFFSET / 4096 + 1) * 4096, next_data = (XFS_PUNCH_OFFSET + XFS_PUNCH_BYTES) / 4096 * 4096;
    int fd = open(XFS_JOURNAL_MARKER_PATH, O_RDWR | O_CLOEXEC);
    fill_xfs_pattern(0, XFS_PUNCH_WRITTEN);
    bool written = write_xfs_model(fd, 0, XFS_PUNCH_WRITTEN) && fsync(fd) == 0 && fstat(fd, &before) == 0
        && statfs(ADAPTER_MOUNT_POINT, &full) == 0;
    const unsigned char *mapping = mmap(NULL, XFS_PUNCH_WRITTEN, PROT_READ, MAP_SHARED, fd, 0);
    bool mapped = mapping != MAP_FAILED && memcmp(mapping, xfs_model, XFS_PUNCH_WRITTEN) == 0;

    bool punched = fallocate(fd, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, XFS_PUNCH_OFFSET, XFS_PUNCH_BYTES) == 0
        && fstat(fd, &status) == 0 && status.st_size == XFS_PUNCH_WRITTEN
        && status.st_blocks == before.st_blocks - XFS_PUNCH_BLOCKS * 8;
    memset(xfs_model + XFS_PUNCH_OFFSET, 0, XFS_PUNCH_BYTES);
    mapped = mapped && memcmp(mapping, xfs_model, XFS_PUNCH_WRITTEN) == 0;
    bool counted = fsync(fd) == 0 && statfs(ADAPTER_MOUNT_POINT, &freed) == 0 && freed.f_bfree >= full.f_bfree + XFS_PUNCH_BLOCKS;
    bool sought = lseek(fd, first_hole, SEEK_HOLE) == first_hole && lseek(fd, first_hole, SEEK_DATA) == next_data;
    bool outside = fallocate(fd, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, 2 * XFS_PUNCH_SIZE, 8192) == 0
        && fallocate(fd, FALLOC_FL_PUNCH_HOLE, 0, 4096) == -1 && errno == EOPNOTSUPP;

    bool zeroed = fallocate(fd, FALLOC_FL_ZERO_RANGE | FALLOC_FL_KEEP_SIZE, XFS_PUNCH_ZEROED_OFFSET, XFS_PUNCH_ZEROED_BYTES) == 0
        && fstat(fd, &before) == 0 && before.st_size == status.st_size && before.st_blocks == status.st_blocks;
    memset(xfs_model + XFS_PUNCH_ZEROED_OFFSET, 0, XFS_PUNCH_ZEROED_BYTES);
    mapped = mapped && memcmp(mapping, xfs_model, XFS_PUNCH_WRITTEN) == 0;
    bool extended = fallocate(fd, FALLOC_FL_ZERO_RANGE, XFS_PUNCH_TAIL_OFFSET, XFS_PUNCH_SIZE - XFS_PUNCH_TAIL_OFFSET) == 0
        && fstat(fd, &status) == 0 && status.st_size == XFS_PUNCH_SIZE;
    size_t size = build_xfs_punch_model();
    bool filled = write_xfs_model(fd, XFS_PUNCH_FILL_OFFSET, XFS_PUNCH_FILL_BYTES) && fsync(fd) == 0;
    mapped = mapped && memcmp(mapping, xfs_model, XFS_PUNCH_WRITTEN) == 0;
    bool matches = xfs_marker_matches(size);
    if (mapping != MAP_FAILED) munmap((void *)mapping, XFS_PUNCH_WRITTEN);
    close(fd);
    sync();
    long unmounted = umount(ADAPTER_MOUNT_POINT) == 0 ? 0 : errno;
    const struct { const char *name; bool ok; } checks[] = {
        {"write", written}, {"punch", punched}, {"free-blocks", counted}, {"seek", sought}, {"punch-outside", outside},
        {"zero-keep-size", zeroed}, {"zero-extend", extended}, {"hole-fill", filled}, {"mapped-read", mapped}, {"content", matches},
        {"unmount", unmounted == 0},
    };
    size_t count = sizeof(checks) / sizeof(checks[0]);
    bool passed = true;
    for (size_t i = 0; i < count; i++) {
        emit_integer_named(run_id, nonce, manifest_hash, payload_hash, checks[i].name, "ok", checks[i].ok, checks[i].ok);
        passed = passed && checks[i].ok;
    }
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed, SETUP_SUBTESTS + count, SETUP_ASSERTIONS + count);
}

static size_t build_xfs_punch_cut_model(bool punched) {
    memset(xfs_model, 0, sizeof(xfs_model));
    memcpy(xfs_model, XFS_MARKER, XFS_MARKER_BYTES);
    fill_xfs_pattern(XFS_ALLOC_CUT_OFFSET, XFS_PUNCH_CUT_SIZE - XFS_ALLOC_CUT_OFFSET);
    if (punched) memset(xfs_model + XFS_PUNCH_CUT_OFFSET, 0, XFS_PUNCH_CUT_BYTES);
    return XFS_PUNCH_CUT_SIZE;
}

/* Before the commit, only the sectors at the ends of the range can already have their zeros. */
static bool xfs_marker_is_partly_cleared(void) {
    static unsigned char old[XFS_PUNCH_CUT_SIZE];
    const size_t freed = XFS_ALLOC_CUT_OFFSET + 4096;
    build_xfs_punch_cut_model(false);
    memcpy(old, xfs_model, sizeof(old));
    if (xfs_marker_matches(build_xfs_punch_cut_model(true))) return true;
    struct stat status;
    if (stat(XFS_JOURNAL_MARKER_PATH, &status) != 0 || status.st_size != XFS_PUNCH_CUT_SIZE) return false;
    for (size_t sector = 0; sector < XFS_PUNCH_CUT_SIZE; sector += 512) {
        if (memcmp(xfs_actual + sector, old + sector, 512) != 0 && memcmp(xfs_actual + sector, xfs_model + sector, 512) != 0) return false;
    }
    return memcmp(xfs_actual + freed, old + freed, 8192) == 0;
}

static void run_xfs_alloc_punch_cut_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    build_xfs_punch_cut_model(false);
    int fd = open(XFS_JOURNAL_MARKER_PATH, O_RDWR | O_CLOEXEC);
    bool written = write_xfs_model(fd, XFS_ALLOC_CUT_OFFSET, XFS_PUNCH_CUT_SIZE - XFS_ALLOC_CUT_OFFSET) && fsync(fd) == 0;
    bool punched = fallocate(fd, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, XFS_PUNCH_CUT_OFFSET, XFS_PUNCH_CUT_BYTES) == 0
        && fsync(fd) == 0;
    bool matches = xfs_marker_matches(build_xfs_punch_cut_model(true));
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "write", "ok", written, written);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "punch", "ok", punched, punched);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "content", "ok", matches, matches);
    bool passed = written && punched && matches;
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed, SETUP_SUBTESTS + 3, SETUP_ASSERTIONS + 3);
    if (passed) {
        for (;;) {
            pause();
        }
    }
}

/* Written and unwritten blocks alternate, so each block is an extent. A tree leaf holds 251 of them. */
#define XFS_EXTENTS_BLOCKS 256
#define XFS_EXTENTS_LEAVES 2
#define XFS_EXTENTS_SHRUNK_BLOCKS 4
#define XFS_EXTENTS_SHRUNK_SIZE (3 * 4096 + 5)
/* The marker file's inode has room for 12 extents. Six written blocks among unwritten ones make 14. */
#define XFS_EXTENTS_CUT_BLOCKS 14

static size_t build_xfs_extents_model(int blocks, int last_written) {
    memset(xfs_model, 0, sizeof(xfs_model));
    memcpy(xfs_model, XFS_MARKER, XFS_MARKER_BYTES);
    for (int block = 2; block <= last_written; block += 2) fill_xfs_pattern((size_t)block * 4096, 4096);
    return (size_t)blocks * 4096;
}

static bool xfs_file_has_blocks(int fd, int blocks) {
    struct stat status;
    return fsync(fd) == 0 && fstat(fd, &status) == 0 && status.st_blocks == (blkcnt_t)blocks * 8;
}

static bool write_xfs_even_blocks(int fd, int first, int last) {
    for (int block = first; block <= last; block += 2) {
        if (!write_xfs_model(fd, (size_t)block * 4096, 4096)) {
            diagnostic("writing block %d: %s", block, strerror(errno));
            return false;
        }
    }
    return fsync(fd) == 0;
}

/* The extents move from the inode to a tree of two leaves, back into the inode, and to a tree again. */
static void run_xfs_alloc_extents_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    size_t size = build_xfs_extents_model(XFS_EXTENTS_BLOCKS, XFS_EXTENTS_BLOCKS - 2);
    int fd = open(XFS_JOURNAL_MARKER_PATH, O_RDWR | O_CLOEXEC);
    bool grown[2], shrunk = false;
    for (int round = 0; round < 2; round++) {
        grown[round] = fallocate(fd, 0, 4096, (off_t)size - 4096) == 0 && write_xfs_even_blocks(fd, 2, XFS_EXTENTS_BLOCKS - 2)
            && xfs_file_has_blocks(fd, XFS_EXTENTS_BLOCKS + XFS_EXTENTS_LEAVES) && xfs_marker_matches(size);
        if (round == 0) {
            shrunk = ftruncate(fd, XFS_EXTENTS_SHRUNK_SIZE) == 0 && xfs_file_has_blocks(fd, XFS_EXTENTS_SHRUNK_BLOCKS)
                && xfs_marker_matches(XFS_EXTENTS_SHRUNK_SIZE);
        }
    }
    close(fd);
    sync();
    long unmounted = umount(ADAPTER_MOUNT_POINT) == 0 ? 0 : errno;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "grow", "ok", grown[0], grown[0]);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "shrink", "ok", shrunk, shrunk);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "grow-again", "ok", grown[1], grown[1]);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmounted, unmounted == 0);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               grown[0] && shrunk && grown[1] && unmounted == 0, SETUP_SUBTESTS + 4, SETUP_ASSERTIONS + 4);
}

/* The last write is the one that moves the extents from the inode to a tree. */
static void run_xfs_alloc_extents_cut_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    const int last = XFS_EXTENTS_CUT_BLOCKS - 2;
    size_t size = build_xfs_extents_model(XFS_EXTENTS_CUT_BLOCKS, last);
    int fd = open(XFS_JOURNAL_MARKER_PATH, O_RDWR | O_CLOEXEC);
    bool inside = fallocate(fd, 0, 4096, (off_t)size - 4096) == 0 && write_xfs_even_blocks(fd, 2, last - 2)
        && xfs_file_has_blocks(fd, XFS_EXTENTS_CUT_BLOCKS);
    bool outside = write_xfs_even_blocks(fd, last, last) && xfs_file_has_blocks(fd, XFS_EXTENTS_CUT_BLOCKS + 1);
    bool matches = xfs_marker_matches(size);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "extents-in-inode", "ok", inside, inside);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "extents-in-tree", "ok", outside, outside);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "content", "ok", matches, matches);
    bool passed = inside && outside && matches;
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed, SETUP_SUBTESTS + 3, SETUP_ASSERTIONS + 3);
    if (passed) {
        for (;;) {
            pause();
        }
    }
}

#define XFS_TREES_FILES 256
#define XFS_TREES_PIECES 4
#define XFS_TREES_PIECE_BYTES 4096
#define XFS_TREES_REWRITTEN_BYTES 5000
#define XFS_TREES_MARKER "xfs-fragmented\n"
#define XFS_TREES_CUT_OFFSET 8192
#define XFS_TREES_CUT_BYTES 4096

static int open_xfs_tree_file(int file, int flags) {
    char path[256];
    int length = snprintf(path, sizeof(path), ADAPTER_MOUNT_POINT "/node/%05d", file);
    memset(path + length, 'a', 175);
    path[length + 175] = '\0';
    return open(path, flags | O_CLOEXEC);
}

/* The final contents: even files keep every other block, and a truncate and a new write changed the odd ones. */
static size_t build_xfs_tree_file(int file) {
    memset(xfs_model, 0, sizeof(xfs_model));
    if (file % 2) {
        memset(xfs_model, file % 251 + 1, XFS_TREES_REWRITTEN_BYTES);
        return XFS_TREES_REWRITTEN_BYTES;
    }
    for (int piece = 0; piece < XFS_TREES_PIECES; piece++) {
        memset(xfs_model + 2 * piece * XFS_TREES_PIECE_BYTES, (file + piece) % 251 + 1, XFS_TREES_PIECE_BYTES);
    }
    return (2 * XFS_TREES_PIECES - 1) * XFS_TREES_PIECE_BYTES;
}

static bool xfs_tree_files_match(void) {
    for (int file = 0; file < XFS_TREES_FILES; file++) {
        size_t size = build_xfs_tree_file(file);
        struct stat status;
        int fd = open_xfs_tree_file(file, O_RDONLY);
        bool matches = fd >= 0 && fstat(fd, &status) == 0 && status.st_size == (off_t)size
            && pread(fd, xfs_actual, size, 0) == (ssize_t)size && memcmp(xfs_actual, xfs_model, size) == 0;
        if (fd >= 0) close(fd);
        if (!matches) {
            diagnostic("tree file %d differs", file);
            return false;
        }
    }
    return true;
}

/* Each pass adds one block to every file, so that neighboring blocks belong to different files. */
static void run_xfs_alloc_trees_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool written = true, truncated = true, rewritten = true;
    for (int piece = 0; piece < XFS_TREES_PIECES; piece++) {
        for (int file = 0; written && file < XFS_TREES_FILES; file++) {
            int fd = open_xfs_tree_file(file, O_WRONLY);
            memset(xfs_actual, (file + piece) % 251 + 1, XFS_TREES_PIECE_BYTES);
            written = fd >= 0 && pwrite(fd, xfs_actual, XFS_TREES_PIECE_BYTES, 2 * piece * XFS_TREES_PIECE_BYTES) == XFS_TREES_PIECE_BYTES
                && fsync(fd) == 0;
            if (!written) diagnostic("piece %d of tree file %d: %s", piece, file, strerror(errno));
            if (fd >= 0) close(fd);
        }
    }
    for (int file = 1; written && truncated && file < XFS_TREES_FILES; file += 2) {
        int fd = open_xfs_tree_file(file, O_WRONLY | O_TRUNC);
        truncated = fd >= 0;
        if (!truncated) diagnostic("truncating tree file %d: %s", file, strerror(errno));
        if (fd >= 0) close(fd);
    }
    sync();
    for (int file = 1; written && truncated && rewritten && file < XFS_TREES_FILES; file += 2) {
        int fd = open_xfs_tree_file(file, O_WRONLY);
        size_t size = build_xfs_tree_file(file);
        rewritten = fd >= 0 && write_xfs_model(fd, 0, size) && fsync(fd) == 0;
        if (!rewritten) diagnostic("rewriting tree file %d: %s", file, strerror(errno));
        if (fd >= 0) close(fd);
    }
    bool matches = xfs_tree_files_match();
    sync();
    long unmounted = umount(ADAPTER_MOUNT_POINT) == 0 ? 0 : errno;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "write", "ok", written, written);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "truncate", "ok", truncated, truncated);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "rewrite", "ok", rewritten, rewritten);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "content", "ok", matches, matches);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmounted, unmounted == 0);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               written && truncated && rewritten && matches && unmounted == 0, SETUP_SUBTESTS + 5, SETUP_ASSERTIONS + 5);
}

static size_t build_xfs_trees_cut_model(bool written) {
    memset(xfs_model, 0, sizeof(xfs_model));
    memcpy(xfs_model, XFS_TREES_MARKER, sizeof(XFS_TREES_MARKER) - 1);
    if (!written) return sizeof(XFS_TREES_MARKER) - 1;
    fill_xfs_pattern(XFS_TREES_CUT_OFFSET, XFS_TREES_CUT_BYTES);
    return XFS_TREES_CUT_OFFSET + XFS_TREES_CUT_BYTES;
}

/* One new block joins half-full leaves of the fixture's trees, which takes two log records. */
static void run_xfs_alloc_trees_cut_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    size_t size = build_xfs_trees_cut_model(true);
    int fd = open(XFS_JOURNAL_MARKER_PATH, O_RDWR | O_CLOEXEC);
    bool written = write_xfs_model(fd, XFS_TREES_CUT_OFFSET, XFS_TREES_CUT_BYTES) && fsync(fd) == 0;
    bool matches = xfs_marker_matches(size);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "write", "ok", written, written);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "content", "ok", matches, matches);
    emit_final(run_id, nonce, manifest_hash, payload_hash, written && matches, SETUP_SUBTESTS + 2, SETUP_ASSERTIONS + 2);
    if (written && matches) {
        for (;;) {
            pause();
        }
    }
}

/* Linux made these files: `clone` shares all blocks of `source`, and `part` shares blocks 16 to 47. */
enum { XFS_SHARED_SOURCE, XFS_SHARED_CLONE, XFS_SHARED_PART, XFS_SHARED_FILES };
#define XFS_SHARED_BLOCK 4096
#define XFS_SHARED_SIZE (64 * XFS_SHARED_BLOCK)
#define XFS_SHARED_SOURCE_SIZE (XFS_SHARED_SIZE - 1000)
/* Every other block of `many-clone` is a shared extent, which takes a tree of several leaves to count owners. */
#define XFS_SHARED_MANY_BLOCKS 1600

struct xfs_shared_file {
    const char *path;
    size_t size;
    unsigned char contents[XFS_SHARED_SIZE + 3 * XFS_SHARED_BLOCK];
};

static struct xfs_shared_file xfs_shared_files[XFS_SHARED_FILES] = {
    {.path = ADAPTER_MOUNT_POINT "/source"}, {.path = ADAPTER_MOUNT_POINT "/clone"}, {.path = ADAPTER_MOUNT_POINT "/part"},
};

static unsigned char xfs_shared_source_byte(size_t offset) {
    return (unsigned char)(1 + offset / 512 % 251);
}

static void build_xfs_shared_files(void) {
    for (int file = 0; file < XFS_SHARED_FILES; file++) {
        struct xfs_shared_file *shared = &xfs_shared_files[file];
        memset(shared->contents, 0, sizeof(shared->contents));
        shared->size = file == XFS_SHARED_PART ? XFS_SHARED_SIZE : XFS_SHARED_SOURCE_SIZE;
        for (size_t i = 0; i < shared->size; i++) {
            bool own = file == XFS_SHARED_PART && (i < 16 * XFS_SHARED_BLOCK || i >= 48 * XFS_SHARED_BLOCK);
            shared->contents[i] = own ? 0xee : xfs_shared_source_byte(i);
        }
    }
}

static bool xfs_shared_files_match(void) {
    for (int file = 0; file < XFS_SHARED_FILES; file++) {
        const struct xfs_shared_file *shared = &xfs_shared_files[file];
        struct stat status;
        int fd = open(shared->path, O_RDONLY | O_CLOEXEC);
        bool matches = fd >= 0 && fstat(fd, &status) == 0 && status.st_size == (off_t)shared->size
            && pread(fd, xfs_actual, shared->size, 0) == (ssize_t)shared->size
            && memcmp(xfs_actual, shared->contents, shared->size) == 0;
        if (fd >= 0) close(fd);
        if (!matches) {
            diagnostic("%s differs", shared->path);
            return false;
        }
    }
    return true;
}

/* Each function below changes the expected contents, and with `on_disk` the file too. */
static bool write_xfs_shared_file(bool on_disk, int file, size_t offset, size_t length) {
    struct xfs_shared_file *shared = &xfs_shared_files[file];
    for (size_t i = offset; i < offset + length; i++) shared->contents[i] = (unsigned char)(i * 31 % 251 + 1);
    if (shared->size < offset + length) shared->size = offset + length;
    if (!on_disk) return true;
    int fd = open(shared->path, O_WRONLY | O_CLOEXEC);
    bool written = fd >= 0 && pwrite(fd, shared->contents + offset, length, (off_t)offset) == (ssize_t)length && fsync(fd) == 0;
    if (!written) diagnostic("writing %s at %zu: %s", shared->path, offset, strerror(errno));
    if (fd >= 0) close(fd);
    return written;
}

static bool resize_xfs_shared_file(bool on_disk, int file, size_t size) {
    struct xfs_shared_file *shared = &xfs_shared_files[file];
    if (size < shared->size) memset(shared->contents + size, 0, shared->size - size);
    shared->size = size;
    return !on_disk || truncate(shared->path, (off_t)size) == 0;
}

static bool clear_xfs_shared_file(bool on_disk, int file, int mode, size_t offset, size_t length) {
    struct xfs_shared_file *shared = &xfs_shared_files[file];
    memset(shared->contents + offset, 0, length);
    if (!on_disk) return true;
    int fd = open(shared->path, O_WRONLY | O_CLOEXEC);
    bool cleared = fd >= 0 && fallocate(fd, mode | FALLOC_FL_KEEP_SIZE, (off_t)offset, (off_t)length) == 0 && fsync(fd) == 0;
    if (!cleared) diagnostic("clearing %s at %zu: %s", shared->path, offset, strerror(errno));
    if (fd >= 0) close(fd);
    return cleared;
}

static bool change_xfs_shared_files(bool on_disk) {
    return write_xfs_shared_file(on_disk, XFS_SHARED_CLONE, 10 * XFS_SHARED_BLOCK + 700, 30)
        && write_xfs_shared_file(on_disk, XFS_SHARED_CLONE, 15 * XFS_SHARED_BLOCK + 1, 2 * XFS_SHARED_BLOCK)
        && write_xfs_shared_file(on_disk, XFS_SHARED_PART, 46 * XFS_SHARED_BLOCK, 4 * XFS_SHARED_BLOCK)
        && write_xfs_shared_file(on_disk, XFS_SHARED_SOURCE, XFS_SHARED_SOURCE_SIZE + 10, 3000)
        && clear_xfs_shared_file(on_disk, XFS_SHARED_SOURCE, FALLOC_FL_PUNCH_HOLE, 30 * XFS_SHARED_BLOCK + 50, 5 * XFS_SHARED_BLOCK)
        && clear_xfs_shared_file(on_disk, XFS_SHARED_PART, FALLOC_FL_ZERO_RANGE, 40 * XFS_SHARED_BLOCK + 9, 2 * XFS_SHARED_BLOCK)
        && resize_xfs_shared_file(on_disk, XFS_SHARED_CLONE, 20 * XFS_SHARED_BLOCK + 100)
        && resize_xfs_shared_file(on_disk, XFS_SHARED_CLONE, 24 * XFS_SHARED_BLOCK);
}

/* One transaction changes the block with two owners at the start, and a second one the two blocks with three owners. */
static bool change_xfs_shared_cut_file(bool on_disk, bool whole) {
    return write_xfs_shared_file(on_disk, XFS_SHARED_CLONE, 15 * XFS_SHARED_BLOCK + 1, whole ? 2 * XFS_SHARED_BLOCK : XFS_SHARED_BLOCK - 1);
}

static bool xfs_many_blocks_match(const char *path) {
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    bool matches = fd >= 0;
    for (size_t offset = 0; matches && offset < XFS_SHARED_MANY_BLOCKS * XFS_SHARED_BLOCK; offset += XFS_SHARED_BLOCK) {
        matches = pread(fd, xfs_actual, XFS_SHARED_BLOCK, (off_t)offset) == XFS_SHARED_BLOCK;
        for (size_t i = 0; matches && i < XFS_SHARED_BLOCK; i++) matches = xfs_actual[i] == xfs_shared_source_byte(offset + i);
    }
    if (fd >= 0) close(fd);
    return matches;
}

/* A change of one owner's blocks must not reach the other owners, neither on the disk nor in mapped pages. */
static void run_xfs_alloc_shared_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    const size_t mapped_bytes = 20 * XFS_SHARED_BLOCK;
    const unsigned char *mappings[XFS_SHARED_FILES];
    bool mapped = true;
    build_xfs_shared_files();
    for (int file = 0; file < XFS_SHARED_FILES; file++) {
        int fd = open(xfs_shared_files[file].path, O_RDONLY | O_CLOEXEC);
        mappings[file] = mmap(NULL, mapped_bytes, PROT_READ, MAP_SHARED, fd, 0);
        mapped = mapped && mappings[file] != MAP_FAILED && memcmp(mappings[file], xfs_shared_files[file].contents, mapped_bytes) == 0;
        if (fd >= 0) close(fd);
    }
    bool original = xfs_shared_files_match() && xfs_many_blocks_match(ADAPTER_MOUNT_POINT "/many");
    bool changed = original && change_xfs_shared_files(true);
    for (int file = 0; mapped && file < XFS_SHARED_FILES; file++) {
        mapped = memcmp(mappings[file], xfs_shared_files[file].contents, mapped_bytes) == 0;
        munmap((void *)mappings[file], mapped_bytes);
    }
    bool released = changed && truncate(ADAPTER_MOUNT_POINT "/many-clone", 0) == 0 && xfs_many_blocks_match(ADAPTER_MOUNT_POINT "/many");
    bool matches = xfs_shared_files_match();
    sync();
    long unmounted = umount(ADAPTER_MOUNT_POINT) == 0 ? 0 : errno;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "original", "ok", original, original);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "change", "ok", changed, changed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "mapped-read", "ok", mapped, mapped);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "release", "ok", released, released);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "content", "ok", matches, matches);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmounted, unmounted == 0);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               original && changed && mapped && released && matches && unmounted == 0, SETUP_SUBTESTS + 6, SETUP_ASSERTIONS + 6);
}

static void run_xfs_alloc_shared_cut_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    build_xfs_shared_files();
    bool written = change_xfs_shared_cut_file(true, true);
    bool matches = xfs_shared_files_match();
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "write", "ok", written, written);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "content", "ok", matches, matches);
    emit_final(run_id, nonce, manifest_hash, payload_hash, written && matches, SETUP_SUBTESTS + 2, SETUP_ASSERTIONS + 2);
    if (written && matches) {
        for (;;) {
            pause();
        }
    }
}

static void run_xfs_alloc_reader_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool matches;
    if (strcmp(active_case_id, XFS_ALLOC_READBACK_CASE_ID) == 0) {
        matches = xfs_marker_matches(build_xfs_alloc_model()) && xfs_marker_has_hole();
    } else if (strcmp(active_case_id, XFS_ALLOC_TRUNCATE_READBACK_CASE_ID) == 0) {
        matches = xfs_marker_matches(build_xfs_truncate_model());
    } else if (strcmp(active_case_id, XFS_ALLOC_TRUNCATE_COMMITTED_CASE_ID) == 0 ||
               strcmp(active_case_id, XFS_ALLOC_TRUNCATE_UNCOMMITTED_CASE_ID) == 0) {
        bool committed = strcmp(active_case_id, XFS_ALLOC_TRUNCATE_COMMITTED_CASE_ID) == 0;
        size_t size = build_xfs_truncate_cut_model();
        matches = xfs_marker_matches(XFS_TRUNCATE_CUT_SIZE) || (!committed && xfs_marker_matches(size));
    } else if (strcmp(active_case_id, XFS_ALLOC_FALLOC_READBACK_CASE_ID) == 0) {
        matches = xfs_marker_matches(build_xfs_falloc_model());
    } else if (strcmp(active_case_id, XFS_ALLOC_FALLOC_COMMITTED_CASE_ID) == 0 ||
               strcmp(active_case_id, XFS_ALLOC_FALLOC_UNCOMMITTED_CASE_ID) == 0) {
        bool committed = strcmp(active_case_id, XFS_ALLOC_FALLOC_COMMITTED_CASE_ID) == 0;
        matches = xfs_marker_matches(build_xfs_falloc_cut_model(true))
            || (!committed && xfs_marker_matches(build_xfs_falloc_cut_model(false)));
    } else if (strcmp(active_case_id, XFS_ALLOC_PUNCH_READBACK_CASE_ID) == 0) {
        matches = xfs_marker_matches(build_xfs_punch_model());
    } else if (strcmp(active_case_id, XFS_ALLOC_PUNCH_COMMITTED_CASE_ID) == 0) {
        matches = xfs_marker_matches(build_xfs_punch_cut_model(true));
    } else if (strcmp(active_case_id, XFS_ALLOC_PUNCH_UNCOMMITTED_CASE_ID) == 0) {
        matches = xfs_marker_is_partly_cleared();
    } else if (strcmp(active_case_id, XFS_ALLOC_EXTENTS_READBACK_CASE_ID) == 0) {
        matches = xfs_marker_matches(build_xfs_extents_model(XFS_EXTENTS_BLOCKS, XFS_EXTENTS_BLOCKS - 2));
    } else if (strcmp(active_case_id, XFS_ALLOC_EXTENTS_COMMITTED_CASE_ID) == 0 ||
               strcmp(active_case_id, XFS_ALLOC_EXTENTS_UNCOMMITTED_CASE_ID) == 0) {
        bool committed = strcmp(active_case_id, XFS_ALLOC_EXTENTS_COMMITTED_CASE_ID) == 0;
        matches = xfs_marker_matches(build_xfs_extents_model(XFS_EXTENTS_CUT_BLOCKS, XFS_EXTENTS_CUT_BLOCKS - 2))
            || (!committed && xfs_marker_matches(build_xfs_extents_model(XFS_EXTENTS_CUT_BLOCKS, XFS_EXTENTS_CUT_BLOCKS - 4)));
    } else if (strcmp(active_case_id, XFS_ALLOC_SHARED_READBACK_CASE_ID) == 0) {
        build_xfs_shared_files();
        matches = change_xfs_shared_files(false) && xfs_shared_files_match() && xfs_many_blocks_match(ADAPTER_MOUNT_POINT "/many");
    } else if (strcmp(active_case_id, XFS_ALLOC_SHARED_COMMITTED_CASE_ID) == 0 ||
               strcmp(active_case_id, XFS_ALLOC_SHARED_UNCOMMITTED_CASE_ID) == 0) {
        bool committed = strcmp(active_case_id, XFS_ALLOC_SHARED_COMMITTED_CASE_ID) == 0;
        build_xfs_shared_files();
        change_xfs_shared_cut_file(false, false);
        matches = (!committed && xfs_shared_files_match()) || (change_xfs_shared_cut_file(false, true) && xfs_shared_files_match());
    } else if (strcmp(active_case_id, XFS_ALLOC_TREES_READBACK_CASE_ID) == 0) {
        matches = xfs_tree_files_match();
    } else if (strcmp(active_case_id, XFS_ALLOC_TREES_COMMITTED_CASE_ID) == 0 ||
               strcmp(active_case_id, XFS_ALLOC_TREES_UNCOMMITTED_CASE_ID) == 0) {
        bool committed = strcmp(active_case_id, XFS_ALLOC_TREES_COMMITTED_CASE_ID) == 0;
        matches = xfs_marker_matches(build_xfs_trees_cut_model(true))
            || (!committed && xfs_marker_matches(build_xfs_trees_cut_model(false)));
    } else {
        bool committed = strcmp(active_case_id, XFS_ALLOC_COMMITTED_CASE_ID) == 0;
        matches = xfs_marker_matches(build_xfs_cut_model(true))
            || (!committed && xfs_marker_matches(build_xfs_cut_model(false)));
    }
    sync();
    long unmounted = umount(ADAPTER_MOUNT_POINT) == 0 ? 0 : errno;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "content", "ok", matches, matches);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmounted, unmounted == 0);
    emit_final(run_id, nonce, manifest_hash, payload_hash, matches && unmounted == 0, SETUP_SUBTESTS + 2, SETUP_ASSERTIONS + 2);
}

/* `linux/fs.h` also defines `BLOCK_SIZE`, which cases use as a name. */
#define FICLONE _IOW(0x94, 9, int)
#define FS_IOC_FIEMAP _IOWR('f', 11, struct fiemap)
#define XFS_CLONE_MANY ADAPTER_MOUNT_POINT "/many-again"
#define XFS_CLONE_HOLES ADAPTER_MOUNT_POINT "/holes"
#define XFS_CLONE_HOLES_COPY ADAPTER_MOUNT_POINT "/holes-copy"
#define XFS_CLONE_HOLES_SIZE (8 * XFS_SHARED_BLOCK + 100)

static int clone_xfs_file(const char *from, const char *to, int flags) {
    int source = open(from, O_RDONLY | O_CLOEXEC);
    int destination = open(to, O_WRONLY | O_CLOEXEC | flags, 0644);
    int error = source < 0 || destination < 0 || ioctl(destination, FICLONE, source) != 0 || fsync(destination) != 0 ? errno : 0;
    if (source >= 0) close(source);
    if (destination >= 0) close(destination);
    return error;
}

/* Expects the first `blocks` blocks of `from` in `to`. A clone of the whole file is done on the disk too if `on_disk` is set. */
static bool clone_xfs_shared_file(bool on_disk, int from, int to, size_t blocks) {
    const struct xfs_shared_file *source = &xfs_shared_files[from];
    struct xfs_shared_file *destination = &xfs_shared_files[to];
    size_t copied = blocks * XFS_SHARED_BLOCK < source->size ? blocks * XFS_SHARED_BLOCK : source->size;
    memcpy(destination->contents, source->contents, copied);
    if (destination->size < copied) destination->size = copied;
    int error = on_disk ? clone_xfs_file(source->path, destination->path, 0) : 0;
    if (error != 0) diagnostic("cloning %s to %s: %s", source->path, destination->path, strerror(error));
    return error == 0;
}

static bool clone_xfs_shared_files(bool on_disk) {
    return clone_xfs_shared_file(on_disk, XFS_SHARED_PART, XFS_SHARED_SOURCE, SIZE_MAX / XFS_SHARED_BLOCK)
        && write_xfs_shared_file(on_disk, XFS_SHARED_PART, 5 * XFS_SHARED_BLOCK + 3, 2 * XFS_SHARED_BLOCK)
        && write_xfs_shared_file(on_disk, XFS_SHARED_SOURCE, 20 * XFS_SHARED_BLOCK, 3 * XFS_SHARED_BLOCK)
        && clear_xfs_shared_file(on_disk, XFS_SHARED_SOURCE, FALLOC_FL_PUNCH_HOLE, 30 * XFS_SHARED_BLOCK + 50, 5 * XFS_SHARED_BLOCK)
        && clone_xfs_shared_file(on_disk, XFS_SHARED_SOURCE, XFS_SHARED_CLONE, SIZE_MAX / XFS_SHARED_BLOCK)
        && write_xfs_shared_file(on_disk, XFS_SHARED_SOURCE, 32 * XFS_SHARED_BLOCK, XFS_SHARED_BLOCK)
        && resize_xfs_shared_file(on_disk, XFS_SHARED_CLONE, 40 * XFS_SHARED_BLOCK + 100);
}

/* Clones a file with a hole and unwritten blocks over a file that has data there. */
static bool clone_xfs_holes(void) {
    static unsigned char data[3 * XFS_SHARED_BLOCK];
    memset(data, 'h', sizeof(data));
    int source = open(XFS_CLONE_HOLES, O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0644);
    int destination = open(XFS_CLONE_HOLES_COPY, O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0644);
    bool made = source >= 0 && destination >= 0
        && pwrite(source, data, XFS_SHARED_BLOCK, 0) == XFS_SHARED_BLOCK
        && fallocate(source, 0, 3 * XFS_SHARED_BLOCK, 2 * XFS_SHARED_BLOCK) == 0
        && pwrite(source, data, 100, XFS_CLONE_HOLES_SIZE - 100) == 100
        && fsync(source) == 0
        && pwrite(destination, data, sizeof(data), 0) == sizeof(data)
        && pwrite(destination, data, sizeof(data), 3 * XFS_SHARED_BLOCK) == sizeof(data);
    if (source >= 0) close(source);
    if (destination >= 0) close(destination);
    return made && clone_xfs_file(XFS_CLONE_HOLES, XFS_CLONE_HOLES_COPY, 0) == 0;
}

static bool xfs_holes_copy_matches(void) {
    int fd = open(XFS_CLONE_HOLES_COPY, O_RDONLY | O_CLOEXEC);
    struct stat status;
    bool matches = fd >= 0 && fstat(fd, &status) == 0 && status.st_size == XFS_CLONE_HOLES_SIZE
        && pread(fd, xfs_actual, XFS_CLONE_HOLES_SIZE, 0) == XFS_CLONE_HOLES_SIZE;
    for (size_t i = 0; matches && i < XFS_CLONE_HOLES_SIZE; i++) {
        matches = xfs_actual[i] == (i < XFS_SHARED_BLOCK || i >= XFS_CLONE_HOLES_SIZE - 100 ? 'h' : 0);
    }
    if (fd >= 0) close(fd);
    return matches;
}

static bool xfs_clone_fails(const char *from, const char *to, int flags, int expected) {
    int error = clone_xfs_file(from, to, flags);
    if (error != expected) diagnostic("cloning %s to %s: errno %d, expected %d", from, to, error, expected);
    return error == expected;
}

static bool xfs_clone_refusals_match(void) {
    const char *source = xfs_shared_files[XFS_SHARED_SOURCE].path, *part = xfs_shared_files[XFS_SHARED_PART].path;
    const char *empty = ADAPTER_MOUNT_POINT "/empty";
    int fd = open(empty, O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0644);
    if (fd < 0) return false;
    close(fd);
    fd = open("/clone-elsewhere", O_CREAT | O_WRONLY | O_CLOEXEC, 0644);
    if (fd < 0) return false;
    close(fd);
    bool matches = xfs_clone_fails(empty, part, 0, 0)
        && xfs_clone_fails(part, part, 0, EINVAL)
        && xfs_clone_fails(part, source, O_APPEND, EBADF)
        && xfs_clone_fails(part, "/clone-elsewhere", 0, EXDEV)
        /* The source ends within a block of the longer destination. */
        && xfs_clone_fails(source, part, 0, EINVAL);
    unlink("/clone-elsewhere");
    struct rlimit original;
    if (getrlimit(RLIMIT_FSIZE, &original) != 0) return false;
    void (*handler)(int) = signal(SIGXFSZ, SIG_IGN);
    struct rlimit limited = {.rlim_cur = XFS_SHARED_BLOCK, .rlim_max = original.rlim_max};
    matches = matches && setrlimit(RLIMIT_FSIZE, &limited) == 0 && xfs_clone_fails(part, source, 0, EINVAL);
    limited.rlim_cur = 0;
    matches = matches && setrlimit(RLIMIT_FSIZE, &limited) == 0 && xfs_clone_fails(part, source, 0, EFBIG);
    matches = setrlimit(RLIMIT_FSIZE, &original) == 0 && matches;
    signal(SIGXFSZ, handler);
    return matches;
}

/* A clone clears capabilities and changes the times of the destination only. */
static bool xfs_clone_attributes_match(void) {
    const char *source = xfs_shared_files[XFS_SHARED_PART].path, *destination = xfs_shared_files[XFS_SHARED_SOURCE].path;
    struct vfs_cap_data capability = {.magic_etc = VFS_CAP_REVISION_2 | VFS_CAP_FLAGS_EFFECTIVE, .data = {{.permitted = 1}}};
    struct stat before[2], after[2];
    bool cloned = setxattr(destination, "security.capability", &capability, sizeof(capability), 0) == 0
        && stat(source, &before[0]) == 0 && stat(destination, &before[1]) == 0;
    usleep(20000);
    cloned = cloned && clone_xfs_shared_file(true, XFS_SHARED_PART, XFS_SHARED_SOURCE, SIZE_MAX / XFS_SHARED_BLOCK)
        && stat(source, &after[0]) == 0 && stat(destination, &after[1]) == 0;
    return cloned && before[0].st_ino != before[1].st_ino && after[1].st_ino == before[1].st_ino
        && memcmp(&before[0].st_mtim, &after[0].st_mtim, sizeof(struct timespec)) == 0
        && memcmp(&before[1].st_mtim, &after[1].st_mtim, sizeof(struct timespec)) != 0
        && memcmp(&before[1].st_ctim, &after[1].st_ctim, sizeof(struct timespec)) != 0
        && getxattr(destination, "security.capability", &capability, sizeof(capability)) < 0 && errno == ENODATA;
}

/* Cloned files share blocks, which later changes of one file must not carry over to the others. */
static void run_xfs_reflink_clone_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    const size_t mapped_bytes = 20 * XFS_SHARED_BLOCK;
    const struct xfs_shared_file *mapped_file = &xfs_shared_files[XFS_SHARED_SOURCE];
    build_xfs_shared_files();
    int fd = open(mapped_file->path, O_RDONLY | O_CLOEXEC);
    const unsigned char *mapping = mmap(NULL, mapped_bytes, PROT_READ, MAP_SHARED, fd, 0);
    if (fd >= 0) close(fd);
    bool mapped = mapping != MAP_FAILED && memcmp(mapping, mapped_file->contents, mapped_bytes) == 0;
    bool refused = xfs_clone_refusals_match() && xfs_shared_files_match();
    struct statfs before, after;
    bool shared = statfs(ADAPTER_MOUNT_POINT, &before) == 0
        && clone_xfs_file(ADAPTER_MOUNT_POINT "/many", XFS_CLONE_MANY, O_CREAT | O_EXCL) == 0
        && xfs_many_blocks_match(XFS_CLONE_MANY) && statfs(ADAPTER_MOUNT_POINT, &after) == 0
        /* A copy would take all blocks. The new extent lists need some. */
        && before.f_bfree - after.f_bfree < XFS_SHARED_MANY_BLOCKS / 10;
    bool attributes = xfs_clone_attributes_match();
    bool changed = clone_xfs_shared_files(true);
    if (mapping != MAP_FAILED) {
        mapped = mapped && memcmp(mapping, mapped_file->contents, mapped_bytes) == 0;
        munmap((void *)mapping, mapped_bytes);
    }
    bool holes = clone_xfs_holes() && xfs_holes_copy_matches();
    bool released = unlink(ADAPTER_MOUNT_POINT "/many-clone") == 0 && unlink(ADAPTER_MOUNT_POINT "/many") == 0
        && xfs_many_blocks_match(XFS_CLONE_MANY);
    bool matches = xfs_shared_files_match();
    sync();
    long unmounted = umount(ADAPTER_MOUNT_POINT) == 0 ? 0 : errno;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "refusals", "ok", refused, refused);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "sharing", "ok", shared, shared);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "attributes", "ok", attributes, attributes);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "isolation", "ok", changed, changed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "mapped-read", "ok", mapped, mapped);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "holes", "ok", holes, holes);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "release", "ok", released, released);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "content", "ok", matches, matches);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmounted, unmounted == 0);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               refused && shared && attributes && changed && mapped && holes && released && matches && unmounted == 0,
               SETUP_SUBTESTS + 9, SETUP_ASSERTIONS + 9);
}

static void run_xfs_reflink_clone_cut_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    build_xfs_shared_files();
    bool cloned = clone_xfs_shared_file(true, XFS_SHARED_PART, XFS_SHARED_SOURCE, SIZE_MAX / XFS_SHARED_BLOCK);
    bool matches = xfs_shared_files_match();
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "clone", "ok", cloned, cloned);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "content", "ok", matches, matches);
    emit_final(run_id, nonce, manifest_hash, payload_hash, cloned && matches, SETUP_SUBTESTS + 2, SETUP_ASSERTIONS + 2);
    if (cloned && matches) {
        for (;;) {
            pause();
        }
    }
}

static void run_xfs_reflink_reader_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    const size_t whole = SIZE_MAX / XFS_SHARED_BLOCK;
    bool matches;
    build_xfs_shared_files();
    if (strcmp(active_case_id, XFS_REFLINK_CLONE_READBACK_CASE_ID) == 0) {
        clone_xfs_shared_file(false, XFS_SHARED_PART, XFS_SHARED_SOURCE, whole);
        matches = clone_xfs_shared_files(false) && xfs_shared_files_match() && xfs_many_blocks_match(XFS_CLONE_MANY)
            && xfs_holes_copy_matches();
    } else {
        bool uncommitted = strcmp(active_case_id, XFS_REFLINK_CLONE_UNCOMMITTED_CASE_ID) == 0;
        matches = uncommitted && xfs_shared_files_match();
        clone_xfs_shared_file(false, XFS_SHARED_PART, XFS_SHARED_SOURCE, whole);
        matches = matches || xfs_shared_files_match();
    }
    sync();
    long unmounted = umount(ADAPTER_MOUNT_POINT) == 0 ? 0 : errno;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "content", "ok", matches, matches);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmounted, unmounted == 0);
    emit_final(run_id, nonce, manifest_hash, payload_hash, matches && unmounted == 0, SETUP_SUBTESTS + 2, SETUP_ASSERTIONS + 2);
}

#define XFS_MAP_CAPACITY 8

struct xfs_extent_map {
    struct fiemap header;
    struct fiemap_extent extents[XFS_MAP_CAPACITY];
};

/* Maps blocks of a file and returns the errno. */
static int map_xfs_extents(const char *path, uint64_t block, uint64_t blocks, uint32_t flags, uint32_t capacity, struct xfs_extent_map *map) {
    memset(map, 0, sizeof(*map));
    map->header.fm_start = block * XFS_SHARED_BLOCK;
    map->header.fm_length = blocks * XFS_SHARED_BLOCK;
    map->header.fm_flags = flags;
    map->header.fm_extent_count = capacity;
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    int error = fd >= 0 && ioctl(fd, FS_IOC_FIEMAP, map) == 0 ? 0 : errno;
    if (fd >= 0) close(fd);
    return error;
}

static bool xfs_extent_is(const struct xfs_extent_map *map, uint32_t index, uint64_t block, uint64_t blocks, uint32_t flags) {
    const struct fiemap_extent *extent = &map->extents[index];
    bool matches = index < map->header.fm_mapped_extents && extent->fe_logical == block * XFS_SHARED_BLOCK
        && extent->fe_length == blocks * XFS_SHARED_BLOCK && extent->fe_flags == flags && extent->fe_physical % XFS_SHARED_BLOCK == 0;
    if (!matches) {
        diagnostic("extent %u of %u: %llu+%llu flags %#x, expected %llu+%llu flags %#x", index, map->header.fm_mapped_extents,
                   (unsigned long long)extent->fe_logical, (unsigned long long)extent->fe_length, extent->fe_flags,
                   (unsigned long long)block * XFS_SHARED_BLOCK, (unsigned long long)blocks * XFS_SHARED_BLOCK, flags);
    }
    return matches;
}

static bool xfs_map_refusals_match(void) {
    const char *source = xfs_shared_files[XFS_SHARED_SOURCE].path;
    struct xfs_extent_map map;
    bool matches = map_xfs_extents(source, 0, 0, 0, 1, &map) == EINVAL
        && map_xfs_extents(source, UINT64_MAX / XFS_SHARED_BLOCK, 1, 0, 1, &map) == EFBIG
        && map_xfs_extents(source, 0, 1, 0, UINT32_MAX, &map) == EINVAL
        && map_xfs_extents(ADAPTER_MOUNT_POINT, 0, 1, 0, 1, &map) == EOPNOTSUPP;
    /* The kernel returns the flags that it does not know. */
    return matches && map_xfs_extents(source, 0, 1, FIEMAP_FLAG_SYNC | 0x100, 1, &map) == EBADR && map.header.fm_flags == 0x100;
}

static bool xfs_clones_have_the_same_blocks(void) {
    const char *part = xfs_shared_files[XFS_SHARED_PART].path, *source = xfs_shared_files[XFS_SHARED_SOURCE].path;
    struct xfs_extent_map maps[2];
    if (clone_xfs_file(part, source, 0) != 0) return false;
    if (map_xfs_extents(part, 0, 64, FIEMAP_FLAG_SYNC, XFS_MAP_CAPACITY, &maps[0]) != 0
        || map_xfs_extents(source, 0, 64, FIEMAP_FLAG_SYNC, XFS_MAP_CAPACITY, &maps[1]) != 0) return false;
    uint32_t count = maps[0].header.fm_mapped_extents;
    bool matches = count > 0 && count < XFS_MAP_CAPACITY && memcmp(&maps[0], &maps[1], sizeof(maps[0])) == 0;
    uint64_t end = 0;
    for (uint32_t i = 0; matches && i < count; i++) {
        const struct fiemap_extent *extent = &maps[0].extents[i];
        matches = extent->fe_logical == end && extent->fe_flags == (FIEMAP_EXTENT_SHARED | (i + 1 == count ? FIEMAP_EXTENT_LAST : 0u));
        end = extent->fe_logical + extent->fe_length;
    }
    return matches && end == XFS_SHARED_SIZE;
}

static bool xfs_write_ends_sharing(void) {
    struct xfs_extent_map maps[2];
    if (!write_xfs_shared_file(true, XFS_SHARED_PART, 20 * XFS_SHARED_BLOCK, 1)) return false;
    bool matches = true;
    for (int i = 0; i < 2; i++) {
        const char *path = xfs_shared_files[i == 0 ? XFS_SHARED_PART : XFS_SHARED_SOURCE].path;
        matches = matches && map_xfs_extents(path, 19, 1, 0, XFS_MAP_CAPACITY, &maps[i]) == 0
            && xfs_extent_is(&maps[i], 0, 19, 1, FIEMAP_EXTENT_SHARED | FIEMAP_EXTENT_LAST)
            && map_xfs_extents(path, 20, 1, 0, XFS_MAP_CAPACITY, &maps[i]) == 0
            /* The fixture's `clone` still has the old block. */
            && xfs_extent_is(&maps[i], 0, 20, 1, FIEMAP_EXTENT_LAST | (i == 0 ? 0u : FIEMAP_EXTENT_SHARED));
    }
    return matches && maps[0].extents[0].fe_physical != maps[1].extents[0].fe_physical;
}

static bool xfs_map_has_holes_and_unwritten_blocks(void) {
    int fd = open(XFS_CLONE_HOLES, O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0644);
    /* With the final size first, Linux allocates no blocks for later appends. */
    bool made = fd >= 0 && ftruncate(fd, 9 * XFS_SHARED_BLOCK) == 0 && pwrite(fd, "a", 1, 0) == 1
        && fallocate(fd, 0, 3 * XFS_SHARED_BLOCK, 2 * XFS_SHARED_BLOCK) == 0
        && pwrite(fd, "b", 1, 8 * XFS_SHARED_BLOCK) == 1 && fsync(fd) == 0;
    if (fd >= 0) close(fd);
    struct xfs_extent_map map;
    return made && map_xfs_extents(XFS_CLONE_HOLES, 0, UINT64_MAX / XFS_SHARED_BLOCK, 0, XFS_MAP_CAPACITY, &map) == 0
        && map.header.fm_mapped_extents == 3 && xfs_extent_is(&map, 0, 0, 1, 0)
        && xfs_extent_is(&map, 1, 3, 2, FIEMAP_EXTENT_UNWRITTEN) && xfs_extent_is(&map, 2, 8, 1, FIEMAP_EXTENT_LAST)
        /* Only a map with all extents marks the last one. */
        && map_xfs_extents(XFS_CLONE_HOLES, 0, 9, 0, 2, &map) == 0 && map.header.fm_mapped_extents == 2
        && xfs_extent_is(&map, 1, 3, 2, FIEMAP_EXTENT_UNWRITTEN)
        && map_xfs_extents(XFS_CLONE_HOLES, 0, 9, 0, 0, &map) == 0 && map.header.fm_mapped_extents == 3
        && map_xfs_extents(XFS_CLONE_HOLES, 4, 2, 0, 1, &map) == 0 && map.header.fm_mapped_extents == 1
        && xfs_extent_is(&map, 0, 4, 1, FIEMAP_EXTENT_UNWRITTEN | FIEMAP_EXTENT_LAST)
        && map_xfs_extents(XFS_CLONE_HOLES, 5, 3, 0, 1, &map) == 0 && map.header.fm_mapped_extents == 0;
}

static void run_xfs_reflink_extents_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    build_xfs_shared_files();
    bool refused = xfs_map_refusals_match();
    bool shared = xfs_clones_have_the_same_blocks();
    bool separated = xfs_write_ends_sharing();
    bool holes = xfs_map_has_holes_and_unwritten_blocks();
    sync();
    long unmounted = umount(ADAPTER_MOUNT_POINT) == 0 ? 0 : errno;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "refusals", "ok", refused, refused);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "sharing", "ok", shared, shared);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "isolation", "ok", separated, separated);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "holes", "ok", holes, holes);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmounted, unmounted == 0);
    emit_final(run_id, nonce, manifest_hash, payload_hash, refused && shared && separated && holes && unmounted == 0,
               SETUP_SUBTESTS + 5, SETUP_ASSERTIONS + 5);
}

#define XFS_DIR_NEW_FILES 12
/* The files in the root and in "nested" that the fixture has. */
#define XFS_DIR_ROOT_FILES 4
#define XFS_DIR_NESTED_FILES 1
#define XFS_DIR_GID 4321
#define XFS_DIR_CHILD_PATH ADAPTER_MOUNT_POINT "/nested/child"
/* Empty files in "nested", whose names need more than one index block and which need more inodes than the fixture has. */
#define XFS_DIR_MANY_FILES 600
/* The inode of the root has no room for a name of this length. */
#define XFS_DIR_CUT_NAME_LENGTH 200

static void xfs_dir_new_path(int file, char *path, size_t size) {
    snprintf(path, size, ADAPTER_MOUNT_POINT "/new-%02d", file);
}

static const char *xfs_dir_cut_path(void) {
    static char path[sizeof(ADAPTER_MOUNT_POINT "/") + XFS_DIR_CUT_NAME_LENGTH] = ADAPTER_MOUNT_POINT "/";
    memset(path + strlen(ADAPTER_MOUNT_POINT "/"), 'c', XFS_DIR_CUT_NAME_LENGTH);
    return path;
}

static bool create_xfs_dir_many_files(void) {
    for (int file = 0; file < XFS_DIR_MANY_FILES; file++) {
        char path[96];
        snprintf(path, sizeof(path), ADAPTER_MOUNT_POINT "/nested/many-%03d-with-a-longer-name", file);
        int fd = open(path, O_RDWR | O_CREAT | O_EXCL | O_CLOEXEC, 0666);
        if (fd < 0 || close(fd) != 0) return false;
    }
    return true;
}

/* Creates a file that contains its own path. */
static bool create_xfs_dir_file(const char *path) {
    int fd = open(path, O_RDWR | O_CREAT | O_EXCL | O_CLOEXEC, 0666);
    if (fd < 0) return false;
    size_t length = strlen(path);
    bool written = write(fd, path, length) == (ssize_t)length && fsync(fd) == 0;
    return close(fd) == 0 && written;
}

static bool xfs_dir_file_matches(const char *path, gid_t gid) {
    char contents[64];
    struct stat status;
    size_t length = strlen(path);
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return false;
    bool matches = fstat(fd, &status) == 0 && status.st_mode == (S_IFREG | 0640) && status.st_nlink == 1
        && status.st_uid == 0 && status.st_gid == gid && status.st_size == (off_t)length
        && pread(fd, contents, sizeof(contents), 0) == (ssize_t)length && memcmp(contents, path, length) == 0;
    close(fd);
    return matches;
}

static bool xfs_dir_files_match(void) {
    bool matches = xfs_dir_file_matches(XFS_DIR_CHILD_PATH, XFS_DIR_GID);
    for (int file = 0; matches && file < XFS_DIR_NEW_FILES; file++) {
        char path[64];
        xfs_dir_new_path(file, path, sizeof(path));
        matches = xfs_dir_file_matches(path, 0);
    }
    return matches;
}

/* Returns whether a directory lists this many files, each with the inode and type that a lookup finds. */
static bool xfs_dir_lists(const char *path, int files) {
    DIR *directory = opendir(path);
    if (directory == NULL) return false;
    bool matches = true;
    int count = 0;
    for (struct dirent *entry; matches && (entry = readdir(directory)) != NULL;) {
        struct stat status;
        if (strcmp(entry->d_name, ".") == 0 || strcmp(entry->d_name, "..") == 0) continue;
        matches = fstatat(dirfd(directory), entry->d_name, &status, AT_SYMLINK_NOFOLLOW) == 0 && status.st_ino == entry->d_ino
            && IFTODT(status.st_mode) == entry->d_type;
        count++;
    }
    closedir(directory);
    return matches && count == files;
}

static bool xfs_dir_listings_match(void) {
    return xfs_dir_lists(ADAPTER_MOUNT_POINT, XFS_DIR_ROOT_FILES + XFS_DIR_NEW_FILES)
        && xfs_dir_lists(ADAPTER_MOUNT_POINT "/nested", XFS_DIR_NESTED_FILES + 1 + XFS_DIR_MANY_FILES);
}

static void run_xfs_dir_create_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    struct stat before, after;
    char path[64];
    bool created = stat(ADAPTER_MOUNT_POINT, &before) == 0;
    mode_t old_umask = umask(027);
    for (int file = 0; created && file < XFS_DIR_NEW_FILES; file++) {
        xfs_dir_new_path(file, path, sizeof(path));
        created = create_xfs_dir_file(path);
    }
    bool times = stat(ADAPTER_MOUNT_POINT, &after) == 0 && timespec_after(after.st_mtim, before.st_mtim)
        && timespec_after(after.st_ctim, before.st_ctim);
    bool inherited = chown(ADAPTER_MOUNT_POINT "/nested", 0, XFS_DIR_GID) == 0 && chmod(ADAPTER_MOUNT_POINT "/nested", 02775) == 0
        && create_xfs_dir_file(XFS_DIR_CHILD_PATH);
    bool many = create_xfs_dir_many_files();
    umask(old_umask);
    xfs_dir_new_path(0, path, sizeof(path));
    int again = open(path, O_RDWR | O_CREAT | O_EXCL | O_CLOEXEC, 0666);
    long exclusive = again >= 0 ? 0 : errno;
    if (again >= 0) close(again);
    int existing = open(path, O_RDWR | O_CREAT | O_CLOEXEC, 0666);
    bool reopened = existing >= 0 && close(existing) == 0;
    bool matches = xfs_dir_files_match();
    bool listed = xfs_dir_listings_match();
    sync();
    long unmounted = umount(ADAPTER_MOUNT_POINT) == 0 ? 0 : errno;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "create", "ok", created, created);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "directory-times", "ok", times, times);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "inherited-group", "ok", inherited, inherited);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "many-files", "ok", many, many);
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "exclusive", "errno", exclusive, exclusive == EEXIST);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "reopen", "ok", reopened, reopened);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "content", "ok", matches, matches);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "listing", "ok", listed, listed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmounted, unmounted == 0);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               created && times && inherited && many && exclusive == EEXIST && reopened && matches && listed && unmounted == 0,
               SETUP_SUBTESTS + 9, SETUP_ASSERTIONS + 9);
}

/* Returns whether the root has the empty file of the cut case, and nothing else that is new. */
static bool xfs_dir_cut_file_exists(void) {
    struct stat status;
    return lstat(xfs_dir_cut_path(), &status) == 0 && status.st_mode == (S_IFREG | 0640) && status.st_nlink == 1
        && status.st_size == 0 && xfs_dir_lists(ADAPTER_MOUNT_POINT, XFS_DIR_ROOT_FILES + 1);
}

static void run_xfs_dir_create_cut_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    int fd = open(xfs_dir_cut_path(), O_RDWR | O_CREAT | O_EXCL | O_CLOEXEC, 0640);
    bool created = fd >= 0 && fsync(fd) == 0;
    if (fd >= 0) close(fd);
    bool matches = xfs_dir_cut_file_exists();
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "create", "ok", created, created);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "content", "ok", matches, matches);
    emit_final(run_id, nonce, manifest_hash, payload_hash, created && matches, SETUP_SUBTESTS + 2, SETUP_ASSERTIONS + 2);
    if (created && matches) {
        for (;;) {
            pause();
        }
    }
}

#define XFS_DIR_NODES_PATH ADAPTER_MOUNT_POINT "/nodes"
#define XFS_DIR_INNER_FILE_PATH XFS_DIR_NODES_PATH "/inner/file"
/* A target of this length does not fit in the inode next to the parent pointer. */
#define XFS_DIR_BLOCK_TARGET_LENGTH 200
/* The longest target that XFS creates. */
#define XFS_DIR_LONGEST_TARGET_LENGTH 1023
#define XFS_DIR_CUT_TARGET_LENGTH 1000

static const char *xfs_dir_target(size_t length) {
    static char target[XFS_DIR_LONGEST_TARGET_LENGTH + 2];
    for (size_t index = 0; index < length; index++) target[index] = (char)('a' + index % 26);
    target[length] = '\0';
    return target;
}

static const struct xfs_dir_node {
    const char *name;
    mode_t mode;
    dev_t device;
} xfs_dir_special_nodes[] = {
    {"fifo", S_IFIFO | 0640, 0},
    {"socket", S_IFSOCK | 0640, 0},
    {"character", S_IFCHR | 0640, makedev(5, 300)},
    {"block", S_IFBLK | 0640, makedev(259, 70000)},
    {"largest", S_IFBLK | 0640, makedev(511, (1 << 18) - 1)},
};
#define XFS_DIR_SPECIAL_NODES (sizeof(xfs_dir_special_nodes) / sizeof(xfs_dir_special_nodes[0]))
/* The special nodes, "bound", "inner" and three symbolic links. */
#define XFS_DIR_NODES (XFS_DIR_SPECIAL_NODES + 5)

static bool create_xfs_dir_special_nodes(void) {
    char path[64];
    for (size_t index = 0; index < XFS_DIR_SPECIAL_NODES; index++) {
        const struct xfs_dir_node *node = &xfs_dir_special_nodes[index];
        snprintf(path, sizeof(path), XFS_DIR_NODES_PATH "/%s", node->name);
        if (mknod(path, (node->mode & S_IFMT) | 0666, node->device) != 0) return false;
    }
    struct sockaddr_un address = {.sun_family = AF_UNIX, .sun_path = XFS_DIR_NODES_PATH "/bound"};
    int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (fd < 0) return false;
    bool bound = bind(fd, (struct sockaddr *)&address, sizeof(address)) == 0;
    close(fd);
    return bound;
}

static bool xfs_dir_node_matches(const char *name, mode_t mode, nlink_t links, dev_t device) {
    char path[64];
    struct stat status;
    snprintf(path, sizeof(path), XFS_DIR_NODES_PATH "/%s", name);
    return lstat(path, &status) == 0 && status.st_mode == mode && status.st_nlink == links && status.st_uid == 0
        && status.st_gid == XFS_DIR_GID && status.st_rdev == device;
}

static bool xfs_dir_special_nodes_match(void) {
    bool matches = xfs_dir_node_matches("bound", S_IFSOCK | 0750, 1, 0);
    for (size_t index = 0; matches && index < XFS_DIR_SPECIAL_NODES; index++) {
        const struct xfs_dir_node *node = &xfs_dir_special_nodes[index];
        matches = xfs_dir_node_matches(node->name, node->mode, 1, node->device);
    }
    return matches;
}

static bool xfs_dir_link_matches(const char *path, const char *target) {
    char contents[XFS_DIR_LONGEST_TARGET_LENGTH + 2];
    struct stat status;
    ssize_t length = (ssize_t)strlen(target);
    return lstat(path, &status) == 0 && status.st_mode == (S_IFLNK | 0777) && status.st_nlink == 1 && status.st_size == length
        && readlink(path, contents, sizeof(contents)) == length && memcmp(contents, target, (size_t)length) == 0;
}

static bool xfs_dir_links_match(void) {
    char contents[64];
    size_t length = strlen(XFS_DIR_INNER_FILE_PATH);
    int fd = open(XFS_DIR_NODES_PATH "/short", O_RDONLY | O_CLOEXEC);
    bool followed = fd >= 0 && read(fd, contents, sizeof(contents)) == (ssize_t)length
        && memcmp(contents, XFS_DIR_INNER_FILE_PATH, length) == 0;
    if (fd >= 0) close(fd);
    return followed && xfs_dir_link_matches(XFS_DIR_NODES_PATH "/short", "inner/file")
        && xfs_dir_link_matches(XFS_DIR_NODES_PATH "/block-target", xfs_dir_target(XFS_DIR_BLOCK_TARGET_LENGTH))
        && xfs_dir_link_matches(XFS_DIR_NODES_PATH "/longest-target", xfs_dir_target(XFS_DIR_LONGEST_TARGET_LENGTH));
}

/* Requires the new directories with their entries, and one link of the root for each directory in it. */
static bool xfs_dir_directories_match(void) {
    struct stat root;
    return stat(ADAPTER_MOUNT_POINT, &root) == 0 && root.st_nlink == 2 + 2
        && xfs_dir_node_matches("", S_IFDIR | S_ISGID | 0750, 3, 0) && xfs_dir_node_matches("inner", S_IFDIR | S_ISGID | 0750, 2, 0)
        && xfs_dir_file_matches(XFS_DIR_INNER_FILE_PATH, XFS_DIR_GID)
        && xfs_dir_lists(ADAPTER_MOUNT_POINT, XFS_DIR_ROOT_FILES + 1) && xfs_dir_lists(XFS_DIR_NODES_PATH, XFS_DIR_NODES)
        && xfs_dir_lists(XFS_DIR_NODES_PATH "/inner", 1);
}

static void run_xfs_dir_nodes_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    mode_t old_umask = umask(027);
    bool directories = mkdir(XFS_DIR_NODES_PATH, 0777) == 0 && chown(XFS_DIR_NODES_PATH, 0, XFS_DIR_GID) == 0
        && chmod(XFS_DIR_NODES_PATH, 02750) == 0 && mkdir(XFS_DIR_NODES_PATH "/inner", 0777) == 0
        && create_xfs_dir_file(XFS_DIR_INNER_FILE_PATH);
    bool links = symlink("inner/file", XFS_DIR_NODES_PATH "/short") == 0
        && symlink(xfs_dir_target(XFS_DIR_BLOCK_TARGET_LENGTH), XFS_DIR_NODES_PATH "/block-target") == 0
        && symlink(xfs_dir_target(XFS_DIR_LONGEST_TARGET_LENGTH), XFS_DIR_NODES_PATH "/longest-target") == 0;
    bool nodes = create_xfs_dir_special_nodes();
    umask(old_umask);
    long existing = mkdir(XFS_DIR_NODES_PATH "/fifo", 0777) == 0 ? 0 : errno;
    long target = symlink(xfs_dir_target(XFS_DIR_LONGEST_TARGET_LENGTH + 1), XFS_DIR_NODES_PATH "/refused") == 0 ? 0 : errno;
    long major_number = mknod(XFS_DIR_NODES_PATH "/refused", S_IFCHR | 0666, makedev(512, 0)) == 0 ? 0 : errno;
    long minor_number = mknod(XFS_DIR_NODES_PATH "/refused", S_IFCHR | 0666, makedev(1, 1 << 18)) == 0 ? 0 : errno;
    bool directories_match = xfs_dir_directories_match();
    bool links_match = xfs_dir_links_match();
    bool nodes_match = xfs_dir_special_nodes_match();
    sync();
    long unmounted = umount(ADAPTER_MOUNT_POINT) == 0 ? 0 : errno;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "create-directories", "ok", directories, directories);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "create-links", "ok", links, links);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "create-nodes", "ok", nodes, nodes);
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "existing-name", "errno", existing, existing == EEXIST);
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "long-target", "errno", target, target == ENAMETOOLONG);
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "large-major", "errno", major_number, major_number == EINVAL);
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "large-minor", "errno", minor_number, minor_number == EINVAL);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "directories", "ok", directories_match, directories_match);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "links", "ok", links_match, links_match);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "nodes", "ok", nodes_match, nodes_match);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmounted, unmounted == 0);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               directories && links && nodes && existing == EEXIST && target == ENAMETOOLONG && major_number == EINVAL
                   && minor_number == EINVAL && directories_match && links_match && nodes_match && unmounted == 0,
               SETUP_SUBTESTS + 11, SETUP_ASSERTIONS + 11);
}

/* Returns whether the root has the symbolic link of the cut case, and nothing else that is new. */
static bool xfs_dir_cut_link_exists(void) {
    return xfs_dir_link_matches(xfs_dir_cut_path(), xfs_dir_target(XFS_DIR_CUT_TARGET_LENGTH))
        && xfs_dir_lists(ADAPTER_MOUNT_POINT, XFS_DIR_ROOT_FILES + 1);
}

static void run_xfs_dir_nodes_cut_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool created = symlink(xfs_dir_target(XFS_DIR_CUT_TARGET_LENGTH), xfs_dir_cut_path()) == 0;
    sync();
    bool matches = xfs_dir_cut_link_exists();
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "create", "ok", created, created);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "content", "ok", matches, matches);
    emit_final(run_id, nonce, manifest_hash, payload_hash, created && matches, SETUP_SUBTESTS + 2, SETUP_ASSERTIONS + 2);
    if (created && matches) {
        for (;;) {
            pause();
        }
    }
}

/* Waits until the volume has this many inodes in use, as Linux frees deleted files in the background. */
static bool xfs_dir_inodes_in_use(unsigned long inodes) {
    for (int attempt = 0; attempt < 100; attempt++) {
        struct statfs status;
        if (statfs(ADAPTER_MOUNT_POINT, &status) != 0) return false;
        if (status.f_files - status.f_ffree == inodes) return true;
        usleep(100000);
    }
    return false;
}

/* The inodes in use in the fixture with four directories, the files in three of these, and those that the case leaves in the last. */
#define XFS_DIR_REMOVE_INODES 1902
#define XFS_DIR_REMOVE_BLOCK_FILES 40
#define XFS_DIR_REMOVE_LEAF_FILES 250
#define XFS_DIR_REMOVE_NODE_FILES 1600
#define XFS_DIR_REMOVE_NODE_LEFT 1500
#define XFS_DIR_REMOVE_BLOCK_PATH ADAPTER_MOUNT_POINT "/block"
#define XFS_DIR_REMOVE_LEAF_PATH ADAPTER_MOUNT_POINT "/leaf"
#define XFS_DIR_REMOVE_NODE_PATH ADAPTER_MOUNT_POINT "/node"
#define XFS_DIR_REMOVE_PATH ADAPTER_MOUNT_POINT "/removal"
#define XFS_DIR_REMOVE_SPACER_BYTES 5000
/* The inodes in use after the removal of the only file of the cut case. */
#define XFS_DIR_CUT_INODES 7

/* Removes the first files of a directory while it lists them. */
static bool remove_xfs_dir_files(const char *path, int files) {
    DIR *directory = opendir(path);
    if (directory == NULL) return false;
    bool removed = true;
    int count = 0;
    for (struct dirent *entry; removed && count < files && (entry = readdir(directory)) != NULL;) {
        if (strcmp(entry->d_name, ".") == 0 || strcmp(entry->d_name, "..") == 0) continue;
        removed = unlinkat(dirfd(directory), entry->d_name, 0) == 0;
        count++;
    }
    closedir(directory);
    return removed && count == files;
}

static bool xfs_dir_is_absent(const char *path) {
    struct stat status;
    return lstat(path, &status) != 0 && errno == ENOENT;
}

/* Writes and reads a file that no longer has a name. */
static bool xfs_dir_open_file_works(int fd, const char *contents) {
    char found[64];
    struct stat status;
    size_t length = strlen(contents);
    return fstat(fd, &status) == 0 && status.st_nlink == 0 && status.st_size == (off_t)length
        && pwrite(fd, contents, length, XFS_DIR_REMOVE_SPACER_BYTES) == (ssize_t)length && fsync(fd) == 0
        && pread(fd, found, length, 0) == (ssize_t)length && memcmp(found, contents, length) == 0
        && pread(fd, found, sizeof(found), XFS_DIR_REMOVE_SPACER_BYTES) == (ssize_t)length && memcmp(found, contents, length) == 0;
}

static bool xfs_dir_removals_match(void) {
    return xfs_dir_is_absent(XFS_DIR_REMOVE_PATH) && xfs_dir_is_absent(XFS_DIR_REMOVE_BLOCK_PATH)
        && xfs_dir_lists(XFS_DIR_REMOVE_LEAF_PATH, 0) && xfs_dir_lists(XFS_DIR_REMOVE_NODE_PATH, XFS_DIR_REMOVE_NODE_LEFT)
        && xfs_dir_lists(ADAPTER_MOUNT_POINT "/shortform", 2)
        && xfs_dir_inodes_in_use(XFS_DIR_REMOVE_INODES - XFS_DIR_REMOVE_BLOCK_FILES - 1 - XFS_DIR_REMOVE_LEAF_FILES
                                 - (XFS_DIR_REMOVE_NODE_FILES - XFS_DIR_REMOVE_NODE_LEFT));
}

static void run_xfs_dir_remove_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    const char *file = XFS_DIR_REMOVE_PATH "/file";
    const char *inner = XFS_DIR_REMOVE_PATH "/inner";
    struct stat before, after;
    bool created = stat(ADAPTER_MOUNT_POINT, &before) == 0 && mkdir(XFS_DIR_REMOVE_PATH, 0700) == 0 && mkdir(inner, 0700) == 0
        && create_xfs_dir_file(file) && symlink("file", XFS_DIR_REMOVE_PATH "/short") == 0
        && symlink(xfs_dir_target(XFS_DIR_CUT_TARGET_LENGTH), XFS_DIR_REMOVE_PATH "/long") == 0
        && mkfifo(XFS_DIR_REMOVE_PATH "/fifo", 0600) == 0;
    long full = rmdir(XFS_DIR_REMOVE_PATH) == 0 ? 0 : errno;
    long directory = unlink(inner) == 0 ? 0 : errno;
    long other = rmdir(file) == 0 ? 0 : errno;
    long missing = unlink(XFS_DIR_REMOVE_PATH "/missing") == 0 ? 0 : errno;

    int open_file = open(file, O_RDWR | O_CLOEXEC);
    int open_directory = open(inner, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    bool removed = open_file >= 0 && open_directory >= 0 && unlink(file) == 0 && unlink(XFS_DIR_REMOVE_PATH "/short") == 0
        && unlink(XFS_DIR_REMOVE_PATH "/long") == 0 && unlink(XFS_DIR_REMOVE_PATH "/fifo") == 0 && rmdir(inner) == 0
        && rmdir(XFS_DIR_REMOVE_PATH) == 0;
    bool usable = removed && xfs_dir_open_file_works(open_file, file);
    long late = openat(open_directory, "late", O_RDWR | O_CREAT | O_CLOEXEC, 0600) >= 0 ? 0 : errno;
    /* The two open files keep their inodes, and their cached names keep the inode of the directory. */
    bool kept = xfs_dir_inodes_in_use(XFS_DIR_REMOVE_INODES + 3);
    if (open_file >= 0) close(open_file);
    if (open_directory >= 0) close(open_directory);
    bool emptied = remove_xfs_dir_files(XFS_DIR_REMOVE_BLOCK_PATH, XFS_DIR_REMOVE_BLOCK_FILES) && rmdir(XFS_DIR_REMOVE_BLOCK_PATH) == 0
        && remove_xfs_dir_files(XFS_DIR_REMOVE_LEAF_PATH, XFS_DIR_REMOVE_LEAF_FILES)
        && remove_xfs_dir_files(XFS_DIR_REMOVE_NODE_PATH, XFS_DIR_REMOVE_NODE_FILES - XFS_DIR_REMOVE_NODE_LEFT);
    bool links = stat(ADAPTER_MOUNT_POINT, &after) == 0 && after.st_nlink == before.st_nlink - 1;
    bool matches = xfs_dir_removals_match();
    sync();
    long unmounted = umount(ADAPTER_MOUNT_POINT) == 0 ? 0 : errno;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "create", "ok", created, created);
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "full-directory", "errno", full, full == ENOTEMPTY);
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "unlink-directory", "errno", directory, directory == EISDIR);
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "rmdir-file", "errno", other, other == ENOTDIR);
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "missing-name", "errno", missing, missing == ENOENT);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "remove", "ok", removed, removed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "open-file", "ok", usable, usable);
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "removed-directory", "errno", late, late == ENOENT);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "open-inodes", "ok", kept, kept);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "empty-directories", "ok", emptied, emptied);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "root-links", "ok", links, links);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "content", "ok", matches, matches);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmounted, unmounted == 0);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               created && full == ENOTEMPTY && directory == EISDIR && other == ENOTDIR && missing == ENOENT && removed && usable
                   && late == ENOENT && kept && emptied && links && matches && unmounted == 0,
               SETUP_SUBTESTS + 13, SETUP_ASSERTIONS + 13);
}

/* Returns whether the file of the cut case and its inode are gone, and nothing else. */
static bool xfs_dir_cut_file_is_gone(void) {
    return xfs_dir_is_absent(XFS_JOURNAL_MARKER_PATH) && xfs_dir_lists(ADAPTER_MOUNT_POINT, XFS_DIR_ROOT_FILES - 1)
        && xfs_dir_inodes_in_use(XFS_DIR_CUT_INODES);
}

static void run_xfs_dir_remove_cut_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool removed = unlink(XFS_JOURNAL_MARKER_PATH) == 0;
    sync();
    bool matches = xfs_dir_cut_file_is_gone();
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "remove", "ok", removed, removed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "content", "ok", matches, matches);
    emit_final(run_id, nonce, manifest_hash, payload_hash, removed && matches, SETUP_SUBTESTS + 2, SETUP_ASSERTIONS + 2);
    if (removed && matches) {
        for (;;) {
            pause();
        }
    }
}

#define XFS_DIR_RENAME_PATH ADAPTER_MOUNT_POINT "/renames"
#define XFS_DIR_RENAME_FROM XFS_DIR_RENAME_PATH "/from"
#define XFS_DIR_RENAME_TO XFS_DIR_RENAME_PATH "/to"
#define XFS_DIR_RENAME_SMALL_PATH ADAPTER_MOUNT_POINT "/shortform"
#define XFS_DIR_RENAME_SMALL_FILES 2
/* The inodes in use after the case, and those that it frees before its end. */
#define XFS_DIR_RENAME_INODES (XFS_DIR_REMOVE_INODES + 7)

/* Moves the files of a directory to another one while it lists them. */
static bool move_xfs_dir_files(const char *from, const char *to, int files) {
    DIR *source = opendir(from);
    int target = open(to, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    bool moved = source != NULL && target >= 0;
    int count = 0;
    for (struct dirent *entry; moved && (entry = readdir(source)) != NULL;) {
        if (strcmp(entry->d_name, ".") == 0 || strcmp(entry->d_name, "..") == 0) continue;
        moved = renameat(dirfd(source), entry->d_name, target, entry->d_name) == 0;
        count++;
    }
    if (source != NULL) closedir(source);
    if (target >= 0) close(target);
    return moved && count == files;
}

static bool xfs_dir_file_has(const char *path, const char *contents, nlink_t links) {
    char found[64];
    struct stat status;
    size_t length = strlen(contents);
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return false;
    bool matches = fstat(fd, &status) == 0 && status.st_nlink == links && status.st_size == (off_t)length
        && read(fd, found, sizeof(found)) == (ssize_t)length && memcmp(found, contents, length) == 0;
    close(fd);
    return matches;
}

static bool xfs_dir_same_inode(const char *first, const char *second) {
    struct stat one, two;
    return stat(first, &one) == 0 && stat(second, &two) == 0 && one.st_ino == two.st_ino;
}

static bool xfs_dir_renames_match(void) {
    struct stat from, to;
    return stat(XFS_DIR_RENAME_FROM, &from) == 0 && from.st_nlink == 2 && stat(XFS_DIR_RENAME_TO, &to) == 0 && to.st_nlink == 4
        && xfs_dir_lists(XFS_DIR_RENAME_FROM, 0) && xfs_dir_lists(XFS_DIR_RENAME_TO, 5)
        && xfs_dir_file_has(XFS_DIR_RENAME_TO "/link", XFS_DIR_RENAME_FROM "/file", 2)
        && xfs_dir_same_inode(XFS_DIR_RENAME_TO "/link", XFS_DIR_RENAME_TO "/moved")
        && xfs_dir_file_has(XFS_DIR_RENAME_TO "/target", XFS_DIR_RENAME_FROM "/new", 1)
        && xfs_dir_file_has(XFS_DIR_RENAME_TO "/empty/inner", XFS_DIR_RENAME_FROM "/dir/inner", 1)
        && xfs_dir_lists(XFS_DIR_RENAME_TO "/empty", 1) && xfs_dir_same_inode(XFS_DIR_RENAME_TO "/empty/..", XFS_DIR_RENAME_TO)
        && xfs_dir_lists(XFS_DIR_RENAME_TO "/block", XFS_DIR_REMOVE_BLOCK_FILES)
        && xfs_dir_same_inode(XFS_DIR_RENAME_TO "/block/..", XFS_DIR_RENAME_TO) && xfs_dir_is_absent(XFS_DIR_REMOVE_BLOCK_PATH)
        && xfs_dir_lists(XFS_DIR_REMOVE_LEAF_PATH, 0)
        && xfs_dir_lists(XFS_DIR_RENAME_SMALL_PATH, XFS_DIR_RENAME_SMALL_FILES + XFS_DIR_REMOVE_LEAF_FILES)
        && xfs_dir_inodes_in_use(XFS_DIR_RENAME_INODES);
}

static long rename_error(const char *from, const char *to, unsigned int flags) {
    return syscall(SYS_renameat2, AT_FDCWD, from, AT_FDCWD, to, flags) == 0 ? 0 : errno;
}

static void run_xfs_dir_rename_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    const char *file = XFS_DIR_RENAME_FROM "/file", *new = XFS_DIR_RENAME_FROM "/new", *directory = XFS_DIR_RENAME_FROM "/dir";
    const char *link_path = XFS_DIR_RENAME_TO "/link", *target = XFS_DIR_RENAME_TO "/target", *empty = XFS_DIR_RENAME_TO "/empty";
    const char *renamed = XFS_DIR_RENAME_FROM "/renamed";
    struct stat root, before, after, parent_before, parent_after;
    bool created = stat(ADAPTER_MOUNT_POINT, &root) == 0 && mkdir(XFS_DIR_RENAME_PATH, 0700) == 0 && mkdir(XFS_DIR_RENAME_FROM, 0700) == 0
        && mkdir(XFS_DIR_RENAME_TO, 0700) == 0 && mkdir(directory, 0700) == 0 && mkdir(empty, 0700) == 0 && create_xfs_dir_file(file)
        && create_xfs_dir_file(new) && create_xfs_dir_file(target) && create_xfs_dir_file(XFS_DIR_RENAME_FROM "/dir/inner");
    bool linked = link(file, link_path) == 0 && xfs_dir_same_inode(file, link_path) && xfs_dir_file_has(file, file, 2);

    const struct { const char *name; long found; long expected; } errors[] = {
        {"link-existing", link(new, target) == 0 ? 0 : errno, EEXIST},
        {"link-directory", link(directory, XFS_DIR_RENAME_TO "/other") == 0 ? 0 : errno, EPERM},
        {"rename-missing", rename_error(XFS_DIR_RENAME_FROM "/missing", target, 0), ENOENT},
        {"file-over-directory", rename_error(new, empty, 0), EISDIR},
        {"directory-over-file", rename_error(directory, target, 0), ENOTDIR},
        {"over-full-directory", rename_error(empty, directory, 0), EEXIST},
        {"into-itself", rename_error(directory, XFS_DIR_RENAME_FROM "/dir/other", 0), EINVAL},
        {"no-replace", rename_error(new, target, DIR_NOREPLACE), EEXIST},
    };
    bool same = rename(file, link_path) == 0 && xfs_dir_file_has(file, file, 2);
    bool times = stat(file, &before) == 0 && stat(XFS_DIR_RENAME_FROM, &parent_before) == 0 && rename(file, renamed) == 0
        && stat(renamed, &after) == 0 && stat(XFS_DIR_RENAME_FROM, &parent_after) == 0 && timespec_after(after.st_ctim, before.st_ctim)
        && !timespec_after(after.st_mtim, before.st_mtim) && timespec_after(parent_after.st_mtim, parent_before.st_mtim)
        && timespec_after(parent_after.st_ctim, parent_before.st_ctim);
    bool moved = rename_error(renamed, XFS_DIR_RENAME_TO "/moved", DIR_NOREPLACE) == 0;

    int open_file = open(target, O_RDWR | O_CLOEXEC);
    bool replaced = open_file >= 0 && rename(new, target) == 0 && xfs_dir_open_file_works(open_file, target);
    bool directories = rename(directory, empty) == 0 && rename(XFS_DIR_REMOVE_BLOCK_PATH, XFS_DIR_RENAME_TO "/block") == 0;
    /* The open file keeps its inode. */
    bool kept = xfs_dir_inodes_in_use(XFS_DIR_RENAME_INODES + 1);
    if (open_file >= 0) close(open_file);
    bool many = move_xfs_dir_files(XFS_DIR_REMOVE_LEAF_PATH, XFS_DIR_RENAME_SMALL_PATH, XFS_DIR_REMOVE_LEAF_FILES);
    bool links = stat(ADAPTER_MOUNT_POINT, &after) == 0 && after.st_nlink == root.st_nlink;
    bool matches = xfs_dir_renames_match();
    sync();
    long unmounted = umount(ADAPTER_MOUNT_POINT) == 0 ? 0 : errno;
    const struct { const char *name; bool ok; } checks[] = {
        {"create", created}, {"link", linked}, {"same-file", same}, {"times", times}, {"move", moved}, {"replace", replaced},
        {"directories", directories}, {"open-inodes", kept}, {"many-files", many}, {"root-links", links}, {"content", matches},
    };
    bool passed = unmounted == 0;
    for (size_t index = 0; index < sizeof(checks) / sizeof(checks[0]); index++) {
        emit_integer_named(run_id, nonce, manifest_hash, payload_hash, checks[index].name, "ok", checks[index].ok, checks[index].ok);
        passed = passed && checks[index].ok;
    }
    for (size_t index = 0; index < sizeof(errors) / sizeof(errors[0]); index++) {
        bool ok = errors[index].found == errors[index].expected;
        emit_errno_named(run_id, nonce, manifest_hash, payload_hash, errors[index].name, "errno", errors[index].found, ok);
        passed = passed && ok;
    }
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmounted, unmounted == 0);
    const int subtests = SETUP_SUBTESTS + sizeof(checks) / sizeof(checks[0]) + sizeof(errors) / sizeof(errors[0]) + 1;
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed, subtests, subtests);
}

#define XFS_DIR_INNER_PATH ADAPTER_MOUNT_POINT "/nested/inner"

/* Returns whether the file of the cut case replaced the one in the other directory, whose inode is free. */
static bool xfs_dir_cut_file_is_renamed(void) {
    return xfs_dir_cut_file_is_gone() && xfs_dir_file_has(XFS_DIR_INNER_PATH, XFS_MARKER, 1)
        && xfs_dir_lists(ADAPTER_MOUNT_POINT "/nested", XFS_DIR_NESTED_FILES);
}

static void run_xfs_dir_rename_cut_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool renamed = rename(XFS_JOURNAL_MARKER_PATH, XFS_DIR_INNER_PATH) == 0;
    sync();
    bool matches = xfs_dir_cut_file_is_renamed();
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "rename", "ok", renamed, renamed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "content", "ok", matches, matches);
    emit_final(run_id, nonce, manifest_hash, payload_hash, renamed && matches, SETUP_SUBTESTS + 2, SETUP_ASSERTIONS + 2);
    if (renamed && matches) {
        for (;;) {
            pause();
        }
    }
}

static void run_xfs_dir_reader_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool matches;
    if (strcmp(active_case_id, XFS_DIR_CREATE_READBACK_CASE_ID) == 0) {
        matches = xfs_dir_files_match() && xfs_dir_listings_match();
    } else if (strcmp(active_case_id, XFS_DIR_NODES_READBACK_CASE_ID) == 0) {
        matches = xfs_dir_directories_match() && xfs_dir_links_match() && xfs_dir_special_nodes_match();
    } else if (strcmp(active_case_id, XFS_DIR_REMOVE_READBACK_CASE_ID) == 0) {
        matches = xfs_dir_removals_match();
    } else if (strcmp(active_case_id, XFS_DIR_RENAME_READBACK_CASE_ID) == 0) {
        matches = xfs_dir_renames_match();
    } else if (strncmp(active_case_id, XFS_DIR_RENAME_CASE_ID "-", sizeof(XFS_DIR_RENAME_CASE_ID)) == 0) {
        bool committed = strcmp(active_case_id, XFS_DIR_RENAME_COMMITTED_CASE_ID) == 0;
        matches = xfs_dir_cut_file_is_renamed()
            || (!committed && xfs_marker_matches(build_xfs_cut_model(false)) && xfs_dir_file_has(XFS_DIR_INNER_PATH, "nested content\n", 1)
                && xfs_dir_lists(ADAPTER_MOUNT_POINT, XFS_DIR_ROOT_FILES) && xfs_dir_inodes_in_use(XFS_DIR_CUT_INODES + 1));
    } else if (strcmp(active_case_id, XFS_RECOVER_UNLINKED_CASE_ID) == 0) {
        matches = xfs_dir_lists(ADAPTER_MOUNT_POINT, XFS_DIR_ROOT_FILES) && xfs_dir_inodes_in_use(XFS_DIR_CUT_INODES + 1);
    } else if (strncmp(active_case_id, XFS_DIR_REMOVE_CASE_ID "-", sizeof(XFS_DIR_REMOVE_CASE_ID)) == 0) {
        bool committed = strcmp(active_case_id, XFS_DIR_REMOVE_COMMITTED_CASE_ID) == 0;
        matches = xfs_dir_cut_file_is_gone()
            || (!committed && xfs_marker_matches(build_xfs_cut_model(false)) && xfs_dir_lists(ADAPTER_MOUNT_POINT, XFS_DIR_ROOT_FILES)
                && xfs_dir_inodes_in_use(XFS_DIR_CUT_INODES + 1));
    } else {
        bool nodes = strncmp(active_case_id, XFS_DIR_NODES_CASE_ID "-", sizeof(XFS_DIR_NODES_CASE_ID)) == 0;
        bool committed = strcmp(active_case_id, nodes ? XFS_DIR_NODES_COMMITTED_CASE_ID : XFS_DIR_CREATE_COMMITTED_CASE_ID) == 0;
        bool absent = xfs_dir_is_absent(xfs_dir_cut_path());
        matches = (nodes ? xfs_dir_cut_link_exists() : xfs_dir_cut_file_exists()) || (!committed && absent && xfs_dir_lists(ADAPTER_MOUNT_POINT, XFS_DIR_ROOT_FILES));
    }
    sync();
    long unmounted = umount(ADAPTER_MOUNT_POINT) == 0 ? 0 : errno;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "content", "ok", matches, matches);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmounted, unmounted == 0);
    emit_final(run_id, nonce, manifest_hash, payload_hash, matches && unmounted == 0, SETUP_SUBTESTS + 2, SETUP_ASSERTIONS + 2);
}

#define XFS_XATTR_FILE ADAPTER_MOUNT_POINT "/attributes"
#define XFS_XATTR_PROGRAM ADAPTER_MOUNT_POINT "/program"
#define XFS_XATTR_LINK ADAPTER_MOUNT_POINT "/link"
#define XFS_XATTR_FIFO ADAPTER_MOUNT_POINT "/fifo"
#define XFS_XATTR_LONG_VALUE "a value that is much longer than the one before it, so that its attribute needs more room in the inode"

static bool xattr_is(const char *path, const char *name, const char *value) {
    char found[256];
    ssize_t length = lgetxattr(path, name, found, sizeof(found));
    return length == (ssize_t)strlen(value) && memcmp(found, value, (size_t)length) == 0;
}

static bool xattr_is_absent(const char *path, const char *name) {
    return lgetxattr(path, name, NULL, 0) < 0 && errno == ENODATA;
}

/* Returns whether a file has exactly these attributes, in any order. */
static bool xattr_names_are(const char *path, const char *const *names, size_t count) {
    char found[512];
    ssize_t length = llistxattr(path, found, sizeof(found));
    size_t expected = 0;
    for (size_t index = 0; index < count; index++) {
        bool listed = false;
        for (ssize_t at = 0; at < length; at += (ssize_t)strlen(found + at) + 1) listed = listed || strcmp(found + at, names[index]) == 0;
        if (!listed) return false;
        expected += strlen(names[index]) + 1;
    }
    return length == (ssize_t)expected;
}

static bool xfs_xattrs_match(void) {
    const char *const names[] = {"user.first", "trusted.first", "security.first"};
    const char *const kept[] = {"user.kept"};
    struct stat program;
    return xattr_names_are(XFS_XATTR_FILE, names, 3) && xattr_is(XFS_XATTR_FILE, "user.first", XFS_XATTR_LONG_VALUE)
        && xattr_is(XFS_XATTR_FILE, "trusted.first", "") && xattr_is(XFS_XATTR_FILE, "security.first", "three")
        && xfs_dir_file_has(XFS_XATTR_FILE, XFS_XATTR_FILE, 1) && xattr_is(ADAPTER_MOUNT_POINT, "user.root", "root")
        && xattr_is(XFS_XATTR_LINK, "trusted.link", "link") && xattr_is(XFS_XATTR_FIFO, "trusted.fifo", "fifo")
        && xattr_names_are(XFS_XATTR_PROGRAM, kept, 1) && xattr_is(XFS_XATTR_PROGRAM, "user.kept", "kept")
        && stat(XFS_XATTR_PROGRAM, &program) == 0 && program.st_uid == 1234;
}

/* Files of every kind take the group and the default list of their directory, and keep the set-group-ID bit. */
static bool xfs_modes_are_inherited(void) {
    const struct { uint32_t version; struct { uint16_t tag, perm; uint32_t id; } entry[5]; } acl = {2, {
        {1, 6, UINT32_MAX}, {2, 4, 65534}, {4, 0, UINT32_MAX}, {16, 4, UINT32_MAX}, {32, 0, UINT32_MAX}}};
    const struct { const char *path; mode_t mode; } made[] = {
        {ADAPTER_MOUNT_POINT "/group/file", S_IFREG | 02640}, {ADAPTER_MOUNT_POINT "/group/dir", S_IFDIR | 02640},
        {ADAPTER_MOUNT_POINT "/group/fifo", S_IFIFO | 0640},
    };
    if (mkdir(ADAPTER_MOUNT_POINT "/group", 0755) != 0 || chown(ADAPTER_MOUNT_POINT "/group", 0, 1234) != 0
        || chmod(ADAPTER_MOUNT_POINT "/group", 02755) != 0
        || setxattr(ADAPTER_MOUNT_POINT "/group", "system.posix_acl_default", &acl, sizeof(acl), 0) != 0) return false;
    int file = open(made[0].path, O_CREAT | O_EXCL | O_RDWR | O_CLOEXEC, 02755);
    if (file < 0 || close(file) != 0 || mkdir(made[1].path, 0777) != 0 || mkfifo(made[2].path, 0666) != 0) return false;
    for (size_t index = 0; index < sizeof(made) / sizeof(made[0]); index++) {
        struct stat found;
        if (stat(made[index].path, &found) != 0 || found.st_mode != made[index].mode || found.st_gid != 1234
            || getxattr(made[index].path, "system.posix_acl_access", NULL, 0) != (ssize_t)sizeof(acl)) return false;
    }
    return getxattr(made[1].path, "system.posix_acl_default", NULL, 0) == (ssize_t)sizeof(acl);
}

/* The owner of a file cannot change its security attributes without privilege. */
static bool xfs_security_xattrs_need_privilege(void) {
    const char *path = ADAPTER_MOUNT_POINT "/owned";
    if (!create_xfs_dir_file(path) || setxattr(path, "security.label", "label", 5, 0) != 0 || chown(path, 65534, 65534) != 0) return false;
    pid_t child = fork();
    if (child == 0) {
        if (setgid(65534) != 0 || setuid(65534) != 0) _exit(1);
        bool user = setxattr(path, "user.mine", "mine", 4, 0) == 0;
        bool set = setxattr(path, "security.label", "other", 5, 0) < 0 && errno == EPERM;
        bool removed = removexattr(path, "security.label") < 0 && errno == EPERM;
        _exit(user && set && removed ? 0 : 1);
    }
    int status;
    return child > 0 && waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0
        && xattr_is(path, "security.label", "label") && xattr_is(path, "user.mine", "mine");
}

static void run_xfs_ops_xattr_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    const struct vfs_cap_data capability = {
        .magic_etc = VFS_CAP_REVISION_2 | VFS_CAP_FLAGS_EFFECTIVE, .data = {{.permitted = 1, .inheritable = 0}, {0, 0}},
    };
    struct stat before, after;
    bool created = create_xfs_dir_file(XFS_XATTR_FILE) && create_xfs_dir_file(XFS_XATTR_PROGRAM)
        && symlink("attributes", XFS_XATTR_LINK) == 0 && mkfifo(XFS_XATTR_FIFO, 0600) == 0;
    bool set = stat(XFS_XATTR_FILE, &before) == 0 && setxattr(XFS_XATTR_FILE, "user.first", "one", 3, 0) == 0
        && setxattr(XFS_XATTR_FILE, "trusted.first", "", 0, XATTR_CREATE) == 0
        && setxattr(XFS_XATTR_FILE, "security.first", "three", 5, 0) == 0 && xattr_is(XFS_XATTR_FILE, "user.first", "one")
        && xattr_is(XFS_XATTR_FILE, "trusted.first", "") && xattr_is(XFS_XATTR_FILE, "security.first", "three");
    bool times = stat(XFS_XATTR_FILE, &after) == 0 && timespec_after(after.st_ctim, before.st_ctim)
        && !timespec_after(after.st_mtim, before.st_mtim);
    bool kinds = setxattr(ADAPTER_MOUNT_POINT, "user.root", "root", 4, 0) == 0
        && lsetxattr(XFS_XATTR_LINK, "trusted.link", "link", 4, 0) == 0 && setxattr(XFS_XATTR_FIFO, "trusted.fifo", "fifo", 4, 0) == 0;
    long exists = setxattr(XFS_XATTR_FILE, "user.first", "two", 3, XATTR_CREATE) == 0 ? 0 : errno;
    long missing = setxattr(XFS_XATTR_FILE, "user.missing", "two", 3, XATTR_REPLACE) == 0 ? 0 : errno;
    bool replaced = setxattr(XFS_XATTR_FILE, "user.first", XFS_XATTR_LONG_VALUE, strlen(XFS_XATTR_LONG_VALUE), XATTR_REPLACE) == 0;
    bool removed = setxattr(XFS_XATTR_FILE, "user.second", "two", 3, 0) == 0 && removexattr(XFS_XATTR_FILE, "user.second") == 0
        && xattr_is_absent(XFS_XATTR_FILE, "user.second");
    long absent = removexattr(XFS_XATTR_FILE, "user.second") == 0 ? 0 : errno;
    /* A new owner does not get the capabilities. */
    bool chown_clears = setxattr(XFS_XATTR_PROGRAM, "security.capability", &capability, sizeof(capability), 0) == 0
        && setxattr(XFS_XATTR_PROGRAM, "user.kept", "kept", 4, 0) == 0 && chown(XFS_XATTR_PROGRAM, 1234, (gid_t)-1) == 0
        && xattr_is_absent(XFS_XATTR_PROGRAM, "security.capability");
    bool inherited = xfs_modes_are_inherited();
    bool privileged = xfs_security_xattrs_need_privilege();
    bool matches = xfs_xattrs_match();
    sync();
    long unmounted = umount(ADAPTER_MOUNT_POINT) == 0 ? 0 : errno;
    const struct { const char *name; bool ok; } checks[] = {
        {"create", created}, {"set", set}, {"times", times}, {"file-kinds", kinds}, {"replace", replaced}, {"remove", removed},
        {"chown-clears-capability", chown_clears}, {"inherited-modes", inherited}, {"security-privilege", privileged}, {"content", matches},
    };
    const struct { const char *name; long found; long expected; } errors[] = {
        {"create-existing", exists, EEXIST}, {"replace-missing", missing, ENODATA}, {"remove-missing", absent, ENODATA},
    };
    bool passed = unmounted == 0;
    for (size_t index = 0; index < sizeof(checks) / sizeof(checks[0]); index++) {
        emit_integer_named(run_id, nonce, manifest_hash, payload_hash, checks[index].name, "ok", checks[index].ok, checks[index].ok);
        passed = passed && checks[index].ok;
    }
    for (size_t index = 0; index < sizeof(errors) / sizeof(errors[0]); index++) {
        bool ok = errors[index].found == errors[index].expected;
        emit_errno_named(run_id, nonce, manifest_hash, payload_hash, errors[index].name, "errno", errors[index].found, ok);
        passed = passed && ok;
    }
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmounted, unmounted == 0);
    const int subtests = SETUP_SUBTESTS + sizeof(checks) / sizeof(checks[0]) + sizeof(errors) / sizeof(errors[0]) + 1;
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed, subtests, subtests);
}

/* The root directory of the volume has no place for attributes before the case. */
static bool xfs_xattr_cut_matches(void) {
    return xattr_is(ADAPTER_MOUNT_POINT, "user.root", XFS_XATTR_LONG_VALUE) && xfs_dir_lists(ADAPTER_MOUNT_POINT, XFS_DIR_ROOT_FILES);
}

static void run_xfs_ops_xattr_cut_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool set = setxattr(ADAPTER_MOUNT_POINT, "user.root", XFS_XATTR_LONG_VALUE, strlen(XFS_XATTR_LONG_VALUE), 0) == 0;
    sync();
    bool matches = xfs_xattr_cut_matches();
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "set", "ok", set, set);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "content", "ok", matches, matches);
    emit_final(run_id, nonce, manifest_hash, payload_hash, set && matches, SETUP_SUBTESTS + 2, SETUP_ASSERTIONS + 2);
    if (set && matches) {
        for (;;) {
            pause();
        }
    }
}

static void run_xfs_ops_xattr_reader_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool matches;
    if (strcmp(active_case_id, XFS_OPS_XATTR_COMMITTED_CASE_ID) == 0) {
        matches = xfs_xattr_cut_matches();
    } else if (strcmp(active_case_id, XFS_OPS_XATTR_UNCOMMITTED_CASE_ID) == 0) {
        matches = xfs_xattr_cut_matches()
            || (xattr_names_are(ADAPTER_MOUNT_POINT, NULL, 0) && xfs_dir_lists(ADAPTER_MOUNT_POINT, XFS_DIR_ROOT_FILES));
    } else {
        matches = xfs_xattrs_match();
    }
    sync();
    long unmounted = umount(ADAPTER_MOUNT_POINT) == 0 ? 0 : errno;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "content", "ok", matches, matches);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmounted, unmounted == 0);
    emit_final(run_id, nonce, manifest_hash, payload_hash, matches && unmounted == 0, SETUP_SUBTESTS + 2, SETUP_ASSERTIONS + 2);
}

static void run_xfs_rmap_recovery_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    unsigned char byte = 0;
    int marker = open(ADAPTER_MOUNT_POINT "/extent-marker", O_RDONLY);
    ssize_t marker_bytes = marker < 0 ? -1 : pread(marker, &byte, 1, 0);
    if (marker >= 0) close(marker);
    int spacer = open(ADAPTER_MOUNT_POINT "/extent-spacer", O_RDONLY);
    ssize_t spacer_bytes = spacer < 0 ? -1 : pread(spacer, &byte, 1, 127 * 4096);
    if (spacer >= 0) close(spacer);
    bool marker_ok = marker_bytes == 0;
    bool spacer_ok = spacer_bytes == 1 && byte == 1;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "marker-at-eof", "bytes", marker_bytes, marker_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "spacer-data", "byte", byte, spacer_ok);
    sync();
    int unmounted = umount(ADAPTER_MOUNT_POINT);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmounted, unmounted == 0);
    emit_final(run_id, nonce, manifest_hash, payload_hash, marker_ok && spacer_ok && unmounted == 0,
               SETUP_SUBTESTS + 3, SETUP_ASSERTIONS + 3);
}

static void run_xfs_attribute_recovery_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    const char *path = ADAPTER_MOUNT_POINT "/attr-marker";
    char listing[1024];
    ssize_t length = listxattr(path, listing, sizeof(listing));
    bool seen[48] = {false};
    bool names_ok = length >= 0;
    int count = 0;
    for (size_t pos = 0; names_ok && pos < (size_t)length;) {
        size_t remaining = (size_t)length - pos;
        size_t size = strnlen(listing + pos, remaining);
        if (size != 13 || size == remaining || memcmp(listing + pos, "user.entry", 10) != 0 ||
            listing[pos + 10] < '0' || listing[pos + 10] > '9' ||
            listing[pos + 11] < '0' || listing[pos + 11] > '9' ||
            listing[pos + 12] < '0' || listing[pos + 12] > '9') { names_ok = false; break; }
        unsigned index = (unsigned)(listing[pos + 10] - '0') * 100 +
                         (unsigned)(listing[pos + 11] - '0') * 10 + (unsigned)(listing[pos + 12] - '0');
        if (index >= 48 || seen[index]) { names_ok = false; break; }
        seen[index] = true;
        count++;
        pos += size + 1;
    }
    names_ok = names_ok && count == 48;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "attribute-count", "count", count, names_ok);
    const unsigned chosen[] = {0, 7, 16, 25, 47};
    char encoded[5][257] = {{0}};
    bool selected_ok[5] = {false};
    int matched = 0;
    for (unsigned i = 0; i < 48; i++) {
        char name[14];
        unsigned char value[192], expected[192];
        snprintf(name, sizeof(name), "user.entry%03u", i);
        expected[0] = (unsigned char)i;
        for (size_t j = 1; j < sizeof(expected); j++) expected[j] = (unsigned char)('a' + j % 26);
        ssize_t size = getxattr(path, name, value, sizeof(value));
        bool ok = size == (ssize_t)sizeof(value) && memcmp(value, expected, sizeof(value)) == 0;
        if (ok) matched++;
        for (size_t j = 0; j < sizeof(chosen) / sizeof(chosen[0]); j++) {
            if (i == chosen[j]) {
                selected_ok[j] = ok;
                if (size == (ssize_t)sizeof(value)) base64_encode(value, sizeof(value), encoded[j], sizeof(encoded[j]));
            }
        }
    }
    for (size_t i = 0; i < sizeof(chosen) / sizeof(chosen[0]); i++) {
        char subtest[32];
        snprintf(subtest, sizeof(subtest), "attribute-%03u", chosen[i]);
        emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, subtest, "bytes", encoded[i], selected_ok[i]);
    }
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "attribute-values", "matched", matched, matched == 48);
    sync();
    int unmounted = umount(ADAPTER_MOUNT_POINT);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "unmount", "result", unmounted, unmounted == 0);
    emit_final(run_id, nonce, manifest_hash, payload_hash, names_ok && matched == 48 && unmounted == 0,
               SETUP_SUBTESTS + 8, SETUP_ASSERTIONS + 8);
}

static void run_xfs_policy_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    setup_storage_volume(&setup);
    bool serial_ok = setup.disk_found && strcmp(setup.serial, ADAPTER_SERIAL) == 0;
    bool clean = strcmp(active_case_id, "xfs.clean") == 0;
    int expected_errno = strcmp(active_case_id, "xfs.read-write") == 0 ? EROFS :
                         strcmp(active_case_id, "xfs.unknown-incompat") == 0 ? EINVAL :
                         strcmp(active_case_id, "xfs.bad-agf") == 0 ? EIO : EUCLEAN;
    bool mount_ok = clean ? setup.mounted : !setup.mounted && setup.mount_errno == expected_errno;
    struct stat st;
    struct statfs fs;
    bool root_ok = clean ? setup.mounted && stat(ADAPTER_MOUNT_POINT, &st) == 0 && S_ISDIR(st.st_mode) : true;
    bool statfs_ok = clean ? setup.mounted && statfs(ADAPTER_MOUNT_POINT, &fs) == 0 && (unsigned long)fs.f_type == 0x58465342UL : true;
    int mount_error = setup.mounted ? 0 : setup.mount_errno;
    if (setup.mounted) unmount_adapter_volume();
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "setup-disk-identity", "serial", setup.serial, serial_ok);
    emit_text_named(run_id, nonce, manifest_hash, payload_hash, "setup-write-cache", "mode", setup.write_cache, setup.cache_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "setup-privilege", "uid", setup.uid, setup.privilege_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "mount", "errno", mount_error, mount_ok);
    if (clean) {
        emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "root-stat", "ok", root_ok, root_ok);
        emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "statfs", "ok", statfs_ok, statfs_ok);
    }
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               serial_ok && setup.cache_ok && setup.privilege_ok && mount_ok && root_ok && statfs_ok, clean ? 6 : 4, clean ? 6 : 4);
}

static void run_ext4_bad_root_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    setup_storage_volume(&setup);
    bool serial_ok = setup.disk_found && strcmp(setup.serial, ADAPTER_SERIAL) == 0;
    bool rejected = !setup.mounted &&
                    (setup.mount_errno == EINVAL || setup.mount_errno == EUCLEAN ||
                     (strcmp(active_case_id, EXT4_BAD_ROOT_CSUM_CASE_ID) == 0 && setup.mount_errno == EBADMSG));
    if (setup.mounted) {
        unmount_adapter_volume();
    }
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "setup-disk-identity", "serial", setup.serial, serial_ok);
    emit_text_named(run_id, nonce, manifest_hash, payload_hash, "setup-write-cache", "mode", setup.write_cache, setup.cache_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "setup-privilege", "uid", setup.uid, setup.privilege_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "mount-rejected", "result", rejected, rejected);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               serial_ok && setup.cache_ok && setup.privilege_ok && rejected, 4, 4);
}

static void run_ext4_recovery_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    struct storage_setup setup;
    setup_storage_volume(&setup);
    char marker[128] = "";
    if (setup.mounted) {
        read_file_base64(ADAPTER_MARKER_PATH, marker, sizeof(marker));
        unmount_adapter_volume();
    }
    bool disk_ok = setup.disk_found && strcmp(setup.serial, ADAPTER_SERIAL) == 0;
    bool mount_ok = setup.mounted && strcmp(setup.filesystem, "ext4") == 0;
    bool bytes_ok = strcmp(marker, "UGMxNC1iYXNpYwo=") == 0;
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "setup-disk-identity", "serial", setup.serial, disk_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "setup-privilege", "uid", setup.uid, setup.privilege_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "setup-mount", "result", mount_ok ? 0 : -1, mount_ok);
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "replayed-marker", "bytes", marker, bytes_ok);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               disk_ok && setup.privilege_ok && mount_ok && bytes_ok, 4, 4);
}

static void run_ext4_multigroup_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    run_ext4_file_case(run_id, nonce, manifest_hash, payload_hash,
                       "f64.txt", "Z3JvdXAtMDY0Cg==", 10, false);
}

static void run_ext4_sparse_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    run_ext4_file_case(run_id, nonce, manifest_hash, payload_hash,
                       "marker.txt", "bGMxNC1zcGFyc2UK", 12, true);
}

static void run_ext2_create_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    const char *directory_path = ADAPTER_MOUNT_POINT "/create-read-write";
    const char *path = ADAPTER_MOUNT_POINT "/create-read-write/data.bin";
    const char *expected_text = "ext2-create-write\n";
    const size_t expected_length = strlen(expected_text);
    struct storage_setup setup;
    char roundtrip[256] = "";
    long written = -1;
    long fsync_result = -1;
    long size = -1;
    if (begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        make_case_directory(directory_path);
        int fd = open(path, O_WRONLY | O_CREAT | O_EXCL, 0640);
        if (fd >= 0) {
            written = write(fd, expected_text, expected_length);
            fsync_result = fsync(fd);
            close(fd);
        } else {
            diagnostic("create open failed: %s", strerror(errno));
        }
        read_file_base64(path, roundtrip, sizeof(roundtrip));
        struct stat status;
        if (stat(path, &status) == 0) {
            size = (long)status.st_size;
        }
        unmount_adapter_volume();
    } else {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool write_passed = written == (long)expected_length;
    bool fsync_passed = fsync_result == 0;
    bool bytes_passed = strcmp(roundtrip, "ZXh0Mi1jcmVhdGUtd3JpdGUK") == 0;
    bool size_passed = size == (long)expected_length;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "create-write", "bytes_written", written, write_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "file-fsync", "result", fsync_result, fsync_passed);
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "reopen-read", "bytes", roundtrip, bytes_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "file-size", "bytes", size, size_passed);
    emit_final(run_id, nonce, manifest_hash, payload_hash, write_passed && fsync_passed && bytes_passed && size_passed,
               SETUP_SUBTESTS + 4, SETUP_ASSERTIONS + 4);
}

static void run_ext2_sparse_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    const char *directory_path = ADAPTER_MOUNT_POINT "/sparse-truncate";
    const char *path = ADAPTER_MOUNT_POINT "/sparse-truncate/sparse.bin";
    struct storage_setup setup;
    char hole[64] = "";
    char extended[64] = "";
    long write_result = -1;
    long initial_size = -1;
    long shrink_result = -1;
    long extend_result = -1;
    long final_size = -1;
    if (begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        make_case_directory(directory_path);
        int fd = open(path, O_RDWR | O_CREAT | O_EXCL, 0644);
        if (fd >= 0) {
            write_result = pwrite(fd, "END!", 4, 8192);
            struct stat status;
            if (fstat(fd, &status) == 0) {
                initial_size = (long)status.st_size;
            }
            read_at_base64(fd, 4096, 16, hole, sizeof(hole));
            shrink_result = ftruncate(fd, 4096);
            extend_result = ftruncate(fd, 12288);
            read_at_base64(fd, 8192, 16, extended, sizeof(extended));
            if (fstat(fd, &status) == 0) {
                final_size = (long)status.st_size;
            }
            close(fd);
        } else {
            diagnostic("sparse open failed: %s", strerror(errno));
        }
        unmount_adapter_volume();
    } else {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool write_passed = write_result == 4;
    bool initial_size_passed = initial_size == 8196;
    bool hole_passed = strcmp(hole, "AAAAAAAAAAAAAAAAAAAAAA==") == 0;
    bool shrink_passed = shrink_result == 0;
    bool extend_passed = extend_result == 0;
    bool extended_passed = strcmp(extended, "AAAAAAAAAAAAAAAAAAAAAA==") == 0;
    bool final_size_passed = final_size == 12288;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "sparse-write", "bytes_written", write_result, write_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "sparse-size", "bytes", initial_size, initial_size_passed);
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "hole-zeroing", "bytes", hole, hole_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "truncate-shrink", "result", shrink_result, shrink_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "truncate-extend", "result", extend_result, extend_passed);
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "extend-zeroing", "bytes", extended, extended_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "final-size", "bytes", final_size, final_size_passed);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               write_passed && initial_size_passed && hole_passed && shrink_passed && extend_passed && extended_passed && final_size_passed,
               SETUP_SUBTESTS + 7, SETUP_ASSERTIONS + 7);
}

static void run_ext2_links_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    const char *directory_path = ADAPTER_MOUNT_POINT "/links-rename";
    const char *original = ADAPTER_MOUNT_POINT "/links-rename/original";
    const char *hardlink = ADAPTER_MOUNT_POINT "/links-rename/hardlink";
    const char *symlink_path = ADAPTER_MOUNT_POINT "/links-rename/alias";
    const char *renamed = ADAPTER_MOUNT_POINT "/links-rename/renamed";
    const char *content = "link-target\n";
    struct storage_setup setup;
    char hardlink_bytes[256] = "";
    char symlink_bytes[256] = "";
    char symlink_target[128] = "";
    long hardlink_result = -1;
    long link_count = -1;
    long symlink_result = -1;
    long rename_result = -1;
    if (begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        make_case_directory(directory_path);
        write_file_bytes(original, content, strlen(content));
        hardlink_result = link(original, hardlink);
        struct stat status;
        if (stat(hardlink, &status) == 0) {
            link_count = (long)status.st_nlink;
        }
        symlink_result = symlink("renamed", symlink_path);
        ssize_t target_length = readlink(symlink_path, symlink_target, sizeof(symlink_target) - 1);
        if (target_length >= 0) {
            symlink_target[target_length] = '\0';
        }
        rename_result = rename(original, renamed);
        read_file_base64(hardlink, hardlink_bytes, sizeof(hardlink_bytes));
        read_file_base64(symlink_path, symlink_bytes, sizeof(symlink_bytes));
        unmount_adapter_volume();
    } else {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool hardlink_create_passed = hardlink_result == 0;
    bool count_passed = link_count == 2;
    bool symlink_create_passed = symlink_result == 0;
    bool target_passed = strcmp(symlink_target, "renamed") == 0;
    bool rename_passed = rename_result == 0;
    bool hardlink_read_passed = strcmp(hardlink_bytes, "bGluay10YXJnZXQK") == 0;
    bool symlink_read_passed = strcmp(symlink_bytes, "bGluay10YXJnZXQK") == 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "hardlink-create", "result", hardlink_result, hardlink_create_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "hardlink-count", "links", link_count, count_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "symlink-create", "result", symlink_result, symlink_create_passed);
    emit_text_named(run_id, nonce, manifest_hash, payload_hash, "symlink-target", "target", symlink_target, target_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "rename", "result", rename_result, rename_passed);
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "hardlink-read", "bytes", hardlink_bytes, hardlink_read_passed);
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "symlink-read", "bytes", symlink_bytes, symlink_read_passed);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               hardlink_create_passed && count_passed && symlink_create_passed && target_passed && rename_passed &&
                   hardlink_read_passed && symlink_read_passed,
               SETUP_SUBTESTS + 7, SETUP_ASSERTIONS + 7);
}

struct permission_observation {
    int setup_failed;
    int private_allowed;
    int private_errno;
    int readonly_allowed;
    int readonly_errno;
    int public_allowed;
};

static void observe_open_permission(const char *path, int flags, int *allowed, int *error_number) {
    errno = 0;
    int fd = open(path, flags);
    if (fd >= 0) {
        *allowed = 1;
        *error_number = 0;
        close(fd);
    } else {
        *allowed = 0;
        *error_number = errno;
    }
}

static bool collect_permission_observation(struct permission_observation *observation) {
    int pipes[2];
    if (pipe(pipes) != 0) {
        diagnostic("permission pipe failed: %s", strerror(errno));
        return false;
    }
    pid_t child = fork();
    if (child == 0) {
        close(pipes[0]);
        struct permission_observation child_observation = {0};
        if (setgid(65534) != 0 || setuid(65534) != 0) {
            child_observation.setup_failed = 1;
        } else {
            observe_open_permission(ADAPTER_MOUNT_POINT "/permissions/private.txt", O_RDONLY,
                                    &child_observation.private_allowed, &child_observation.private_errno);
            observe_open_permission(ADAPTER_MOUNT_POINT "/permissions/readonly.txt", O_WRONLY,
                                    &child_observation.readonly_allowed, &child_observation.readonly_errno);
            int public_errno = 0;
            observe_open_permission(ADAPTER_MOUNT_POINT "/permissions/public.txt", O_RDONLY,
                                    &child_observation.public_allowed, &public_errno);
        }
        write_all(pipes[1], (const char *)&child_observation, sizeof(child_observation));
        _exit(0);
    }
    close(pipes[1]);
    bool complete = false;
    bool exited = false;
    if (child > 0) {
        complete = read_all(pipes[0], (char *)observation, sizeof(*observation));
        int status = 0;
        exited = waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0;
    }
    close(pipes[0]);
    if (child < 0) {
        diagnostic("permission fork failed: %s", strerror(errno));
    }
    return complete && exited;
}

static void run_ext2_permissions_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    const char *directory_path = ADAPTER_MOUNT_POINT "/permissions";
    const char *private_path = ADAPTER_MOUNT_POINT "/permissions/private.txt";
    const char *readonly_path = ADAPTER_MOUNT_POINT "/permissions/readonly.txt";
    const char *public_path = ADAPTER_MOUNT_POINT "/permissions/public.txt";
    struct storage_setup setup;
    struct permission_observation observation = {
        .setup_failed = 1,
        .private_allowed = 1,
        .private_errno = 0,
        .readonly_allowed = 1,
        .readonly_errno = 0,
        .public_allowed = 0,
    };
    bool child_ok = false;
    if (begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        make_case_directory(directory_path);
        write_file_bytes(private_path, "private\n", 8);
        chmod(private_path, 0600);
        write_file_bytes(readonly_path, "readonly\n", 9);
        chmod(readonly_path, 0444);
        write_file_bytes(public_path, "public\n", 7);
        child_ok = collect_permission_observation(&observation);
        unmount_adapter_volume();
    } else {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool usable = child_ok && observation.setup_failed == 0;
    const char *private_decision = observation.private_allowed ? "allow" : "deny";
    const char *readonly_decision = observation.readonly_allowed ? "allow" : "deny";
    const char *public_decision = observation.public_allowed ? "allow" : "deny";
    bool private_decision_passed = usable && !observation.private_allowed;
    bool private_errno_passed = usable && observation.private_errno == EACCES;
    bool readonly_decision_passed = usable && !observation.readonly_allowed;
    bool readonly_errno_passed = usable && observation.readonly_errno == EACCES;
    bool public_decision_passed = usable && observation.public_allowed;
    emit_permission_named(run_id, nonce, manifest_hash, payload_hash, "private-read-decision", "decision", private_decision, private_decision_passed);
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "private-read-errno", "errno", observation.private_errno, private_errno_passed);
    emit_permission_named(run_id, nonce, manifest_hash, payload_hash, "readonly-write-decision", "decision", readonly_decision, readonly_decision_passed);
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "readonly-write-errno", "errno", observation.readonly_errno, readonly_errno_passed);
    emit_permission_named(run_id, nonce, manifest_hash, payload_hash, "public-read-decision", "decision", public_decision, public_decision_passed);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               private_decision_passed && private_errno_passed && readonly_decision_passed && readonly_errno_passed && public_decision_passed,
               SETUP_SUBTESTS + 5, SETUP_ASSERTIONS + 5);
}

static void run_ext2_remount_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    const char *directory_path = ADAPTER_MOUNT_POINT "/sync-remount";
    const char *path = ADAPTER_MOUNT_POINT "/sync-remount/durable.txt";
    const char *content = "durability\n";
    struct storage_setup setup;
    char roundtrip[256] = "";
    long file_fsync = -1;
    long directory_fsync = -1;
    long first_umount = -1;
    long remount_result = -1;
    long final_umount = -1;
    long size = -1;
    if (begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        make_case_directory(directory_path);
        int fd = open(path, O_WRONLY | O_CREAT | O_EXCL, 0644);
        if (fd >= 0) {
            write_all(fd, content, strlen(content));
            file_fsync = fsync(fd);
            close(fd);
        }
        int directory = open(directory_path, O_RDONLY | O_DIRECTORY);
        if (directory >= 0) {
            directory_fsync = fsync(directory);
            close(directory);
        }
        sync();
        first_umount = umount(ADAPTER_MOUNT_POINT);
        if (first_umount == 0) {
            if (mount(setup.device_path, ADAPTER_MOUNT_POINT, "ext2", 0, NULL) == 0) {
                remount_result = 0;
                read_file_base64(path, roundtrip, sizeof(roundtrip));
                struct stat status;
                if (stat(path, &status) == 0) {
                    size = (long)status.st_size;
                }
                sync();
                final_umount = umount(ADAPTER_MOUNT_POINT);
            } else {
                diagnostic("ext2 remount failed: %s", strerror(errno));
            }
        } else {
            diagnostic("ext2 first umount failed: %s", strerror(errno));
            unmount_adapter_volume();
        }
    } else {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool file_fsync_passed = file_fsync == 0;
    bool directory_fsync_passed = directory_fsync == 0;
    bool first_umount_passed = first_umount == 0;
    bool remount_passed = remount_result == 0;
    bool bytes_passed = strcmp(roundtrip, "ZHVyYWJpbGl0eQo=") == 0;
    bool size_passed = size == 11;
    bool final_umount_passed = final_umount == 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "file-fsync", "result", file_fsync, file_fsync_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "directory-fsync", "result", directory_fsync, directory_fsync_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "clean-umount", "result", first_umount, first_umount_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "remount", "result", remount_result, remount_passed);
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "persistent-data", "bytes", roundtrip, bytes_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "persistent-size", "bytes", size, size_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "final-umount", "result", final_umount, final_umount_passed);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               file_fsync_passed && directory_fsync_passed && first_umount_passed && remount_passed && bytes_passed &&
                   size_passed && final_umount_passed,
               SETUP_SUBTESTS + 7, SETUP_ASSERTIONS + 7);
}

static void run_ext2_enospc_case(const char *run_id, const char *nonce, const char *manifest_hash, const char *payload_hash) {
    const char *directory_path = ADAPTER_MOUNT_POINT "/enospc-fill";
    const char *path = ADAPTER_MOUNT_POINT "/enospc-fill/fill.bin";
    const char *full_directory = ADAPTER_MOUNT_POINT "/enospc-fill/full-directory";
    static unsigned char chunk[16384];
    struct storage_setup setup;
    long data_write_result = 0;
    long data_write_errno = 0;
    long metadata_create_result = 0;
    long metadata_create_errno = 0;
    long fsync_result = -1;
    if (begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        make_case_directory(directory_path);
        int fd = open(path, O_WRONLY | O_CREAT | O_EXCL, 0644);
        if (fd >= 0) {
            memset(chunk, 'q', sizeof(chunk));
            for (unsigned int iterations = 0; iterations < 4096; iterations += 1) {
                ssize_t written = write(fd, chunk, sizeof(chunk));
                if (written <= 0) {
                    break;
                }
            }
            errno = 0;
            ssize_t final_write = write(fd, "x", 1);
            data_write_result = final_write;
            data_write_errno = final_write < 0 ? errno : 0;
            fsync_result = fsync(fd);
            close(fd);
        } else {
            diagnostic("enospc open failed: %s", strerror(errno));
        }
        errno = 0;
        metadata_create_result = mkdir(full_directory, 0755);
        metadata_create_errno = metadata_create_result < 0 ? errno : 0;
        unmount_adapter_volume();
    } else {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }
    bool data_result_passed = data_write_result == -1;
    bool data_errno_passed = data_write_errno == ENOSPC;
    bool fsync_passed = fsync_result == 0;
    bool metadata_result_passed = metadata_create_result == -1;
    bool metadata_errno_passed = metadata_create_errno == ENOSPC;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "data-write-result", "result", data_write_result, data_result_passed);
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "data-write-errno", "errno", data_write_errno, data_errno_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "filled-file-fsync", "result", fsync_result, fsync_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "metadata-create-result", "result", metadata_create_result, metadata_result_passed);
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "metadata-create-errno", "errno", metadata_create_errno, metadata_errno_passed);
    emit_final(run_id, nonce, manifest_hash, payload_hash,
               data_result_passed && data_errno_passed && fsync_passed && metadata_result_passed && metadata_errno_passed,
               SETUP_SUBTESTS + 5, SETUP_ASSERTIONS + 5);
}

static void run_adapter_probe(const char *run_id, const char *nonce, const char *manifest_hash,
                              const char *payload_hash) {
    struct storage_setup setup;
    char marker_b64[256] = "";
    char roundtrip_b64[256] = "";
    const char *network_state = "missing";
    setup_storage_volume(&setup);

    if (setup.mounted) {
        unsigned char marker[128];
        size_t marker_length = read_file_bytes(ADAPTER_MARKER_PATH, marker, sizeof(marker));
        base64_encode(marker, marker_length, marker_b64, sizeof(marker_b64));
        if (write_file_bytes(ADAPTER_ROUNDTRIP_PATH, ADAPTER_ROUNDTRIP_TEXT, strlen(ADAPTER_ROUNDTRIP_TEXT))) {
            unsigned char roundtrip[128];
            size_t roundtrip_length = read_file_bytes(ADAPTER_ROUNDTRIP_PATH, roundtrip, sizeof(roundtrip));
            base64_encode(roundtrip, roundtrip_length, roundtrip_b64, sizeof(roundtrip_b64));
        }
        sync();
        if (umount(ADAPTER_MOUNT_POINT) != 0) {
            diagnostic("umount failed: %s", strerror(errno));
        }
    } else if (setup.mount_errno != 0) {
        diagnostic("adapter mount errno=%d", setup.mount_errno);
    }

    struct stat network_status;
    if (stat("/sys/class/net/" ADAPTER_NETWORK_INTERFACE, &network_status) == 0) {
        network_state = "present";
    }
    long uid_value = (long)setup.uid;

    bool serial_passed = strcmp(setup.serial, ADAPTER_SERIAL) == 0;
    bool cache_passed = strcmp(setup.write_cache, ADAPTER_WRITE_CACHE) == 0;
    bool marker_passed = strcmp(marker_b64, "bGMwNi1hZGFwdGVyCg==") == 0;
    bool roundtrip_passed = strcmp(roundtrip_b64, "cWMwNi13cml0ZQo=") == 0;
    bool network_passed = strcmp(network_state, "present") == 0;
    bool uid_passed = uid_value == 0;

    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "serial-identity", "serial", setup.serial, serial_passed);
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "write-cache", "mode", setup.write_cache, cache_passed);
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "mount-identity", "marker", marker_b64, marker_passed);
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "mount-writeback", "roundtrip", roundtrip_b64, roundtrip_passed);
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "network-interface", "interface", network_state, network_passed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "privilege-identity", "uid", uid_value, uid_passed);

    bool passed = serial_passed && cache_passed && marker_passed && roundtrip_passed && network_passed && uid_passed;
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed, 6, 6);
    diagnostic("adapter probe complete status=%s", passed ? "pass" : "fail");
}

static void run_selfcheck_probe(const char *run_id, const char *nonce, const char *manifest_hash,
                                const char *payload_hash) {
    int missing_errno = probe_missing_errno();
    emit_errno_subtest(run_id, nonce, manifest_hash, payload_hash, missing_errno, missing_errno == ENOENT);

    char encoded[256];
    size_t input_length = probe_input_bytes(encoded, sizeof(encoded));
    bool input_passed = input_length == 6 && memcmp(encoded, "aGVsbG8K", 8) == 0;
    emit_bytes_subtest(run_id, nonce, manifest_hash, payload_hash, encoded, input_passed);

    bool null_write = probe_dev_null_write();
    emit_permission_subtest(run_id, nonce, manifest_hash, payload_hash, null_write ? "allow" : "deny", null_write);

    bool passed = missing_errno == ENOENT && input_passed && null_write;
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed, 3, 3);
    diagnostic("probe complete status=%s", passed ? "pass" : "fail");
}


static void run_fd_eventfd_case(const char *run_id, const char *nonce, const char *manifest_hash,
                                const char *payload_hash) {
    int efd = eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC);
    bool create_ok = efd >= 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "eventfd-create", "ok", create_ok ? 1 : 0, create_ok);
    if (!create_ok) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, 1, 1);
        close(efd);
        return;
    }

    uint64_t value = 0;
    errno = 0;
    long empty_read = read(efd, &value, sizeof(value));
    long empty_errno = empty_read < 0 ? errno : 0;
    bool empty_ok = empty_read < 0 && empty_errno == EAGAIN;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "empty-read", "result", empty_read, empty_ok);
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "empty-read-errno", "errno", empty_errno, empty_errno == EAGAIN);

    uint64_t seed = 7;
    long write_result = write(efd, &seed, sizeof(seed));
    bool write_ok = write_result == (long)sizeof(seed);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "semaphore-write", "result", write_result, write_ok);

    value = 0;
    long read_result = read(efd, &value, sizeof(value));
    bool read_ok = read_result == (long)sizeof(value) && value == seed;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "semaphore-read", "result", read_result, read_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "semaphore-value", "value", (long)value, value == seed);

    uint64_t first = 3, second = 2;
    write(efd, &first, sizeof(first));
    write(efd, &second, sizeof(second));
    value = 0;
    long coalesced = read(efd, &value, sizeof(value));
    bool coalesced_ok = coalesced == (long)sizeof(value) && value == 5;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "coalesced-read", "value", (long)value, coalesced_ok);

    close(efd);
    bool passed = create_ok && empty_ok && write_ok && read_ok && coalesced_ok;
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed, 7, 7);
}

static void run_fd_epoll_case(const char *run_id, const char *nonce, const char *manifest_hash,
                              const char *payload_hash) {
    int pipefd[2];
    long pipe_result = pipe2(pipefd, O_NONBLOCK | O_CLOEXEC);
    bool pipe_ok = pipe_result == 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "pipe-create", "ok", pipe_ok ? 1 : 0, pipe_ok);
    if (!pipe_ok) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, 1, 1);
        return;
    }

    int epfd = epoll_create1(EPOLL_CLOEXEC);
    bool create_ok = epfd >= 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "epoll-create", "ok", create_ok ? 1 : 0, create_ok);
    if (!create_ok) {
        close(pipefd[0]);
        close(pipefd[1]);
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, 2, 2);
        return;
    }

    struct epoll_event event = {0};
    event.events = EPOLLIN;
    event.data.fd = pipefd[0];
    long ctl_result = epoll_ctl(epfd, EPOLL_CTL_ADD, pipefd[0], &event);
    bool ctl_ok = ctl_result == 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "ctl-add", "result", ctl_result, ctl_ok);

    struct epoll_event ready = {0};
    long wait_before = epoll_wait(epfd, &ready, 1, 0);
    bool before_ok = wait_before == 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "wait-before", "result", wait_before, before_ok);

    long byte_written = write(pipefd[1], "x", 1);
    long wait_after = epoll_wait(epfd, &ready, 1, 1000);
    bool after_ok = byte_written == 1 && wait_after == 1;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "wait-after", "result", wait_after, after_ok);

    long event_mask = (long)(ready.events & EPOLLIN);
    bool mask_ok = wait_after == 1 && event_mask == EPOLLIN;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "event-mask", "mask", event_mask, mask_ok);

    char byte = 0;
    long drained = read(pipefd[0], &byte, 1);
    long wait_after_read = epoll_wait(epfd, &ready, 1, 0);
    bool after_read_ok = drained == 1 && wait_after_read == 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "wait-after-read", "result", wait_after_read, after_read_ok);

    close(epfd);
    close(pipefd[0]);
    close(pipefd[1]);
    bool passed = pipe_ok && create_ok && ctl_ok && before_ok && after_ok && mask_ok && after_read_ok;
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed, 7, 7);
}

static void run_fd_pipe_case(const char *run_id, const char *nonce, const char *manifest_hash,
                             const char *payload_hash) {
    int pipefd[2];
    long pipe_result = pipe2(pipefd, O_NONBLOCK | O_CLOEXEC);
    bool pipe_ok = pipe_result == 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "pipe-create", "ok", pipe_ok ? 1 : 0, pipe_ok);
    if (!pipe_ok) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, 1, 1);
        return;
    }

    char buffer[16];
    errno = 0;
    long empty_read = read(pipefd[0], buffer, sizeof(buffer));
    long empty_errno = empty_read < 0 ? errno : 0;
    bool empty_ok = empty_read < 0 && empty_errno == EAGAIN;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "empty-read", "result", empty_read, empty_ok);
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "empty-read-errno", "errno", empty_errno, empty_errno == EAGAIN);

    const char message[] = "ready";
    long write_result = write(pipefd[1], message, sizeof(message) - 1);
    bool write_ok = write_result == (long)(sizeof(message) - 1);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "write", "result", write_result, write_ok);

    memset(buffer, 0, sizeof(buffer));
    long read_result = read(pipefd[0], buffer, sizeof(buffer));
    bool read_ok = read_result == (long)(sizeof(message) - 1);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "read", "result", read_result, read_ok);

    char encoded[64];
    base64_encode((unsigned char *)buffer, read_ok ? (size_t)read_result : 0, encoded, sizeof(encoded));
    bool bytes_ok = strcmp(encoded, "cmVhZHk=") == 0;
    emit_bytes_named(run_id, nonce, manifest_hash, payload_hash, "read-bytes", "bytes", encoded, bytes_ok);

    close(pipefd[1]);
    errno = 0;
    long eof_read = read(pipefd[0], buffer, sizeof(buffer));
    bool eof_ok = eof_read == 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "eof-read", "result", eof_read, eof_ok);

    close(pipefd[0]);
    bool passed = pipe_ok && empty_ok && write_ok && read_ok && bytes_ok && eof_ok;
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed, 7, 7);
}

static void run_fd_lifetime_case(const char *run_id, const char *nonce, const char *manifest_hash,
                                 const char *payload_hash) {
    int fd = open("/dev/null", O_RDONLY);
    bool open_ok = fd >= 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "open", "ok", open_ok ? 1 : 0, open_ok);
    if (!open_ok) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, 1, 1);
        return;
    }

    int duplicate = dup(fd);
    bool dup_ok = duplicate >= 0 && duplicate != fd;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "dup-distinct", "ok", dup_ok ? 1 : 0, dup_ok);
    if (!dup_ok) {
        close(fd);
        if (duplicate >= 0) close(duplicate);
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, 2, 2);
        return;
    }

    long flags_before = fcntl(duplicate, F_GETFD);
    bool before_ok = flags_before >= 0 && (flags_before & FD_CLOEXEC) == 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "cloexec-before", "flag",
                       (flags_before & FD_CLOEXEC) != 0 ? 1 : 0, before_ok);

    long set_result = fcntl(duplicate, F_SETFD, FD_CLOEXEC);
    long flags_after = fcntl(duplicate, F_GETFD);
    bool after_ok = set_result == 0 && flags_after >= 0 && (flags_after & FD_CLOEXEC) != 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "cloexec-after", "flag",
                       (flags_after & FD_CLOEXEC) != 0 ? 1 : 0, after_ok);

    close(fd);
    char byte = 0;
    errno = 0;
    long independent_read = read(duplicate, &byte, 1);
    bool independent_ok = independent_read == 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "dup-independent", "result",
                       independent_read, independent_ok);

    close(duplicate);
    int reused = open("/dev/null", O_RDONLY);
    bool reuse_ok = reused >= 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "reuse", "ok", reuse_ok ? 1 : 0, reuse_ok);
    if (reused >= 0) close(reused);

    bool passed = open_ok && dup_ok && before_ok && after_ok && independent_ok && reuse_ok;
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed, 6, 6);
}


static long errors_sync(int fd, int mode) {
    if (mode == 1) return fdatasync(fd);
    if (mode == 2) return syncfs(fd);
    return fsync(fd);
}

static void run_errors_sync_case(const char *run_id, const char *nonce, const char *manifest_hash,
                                 const char *payload_hash, int mode) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }

    const char *path = ADAPTER_MOUNT_POINT "/marker.txt";
    int fd1 = open(path, O_RDWR);
    int fd2 = open(path, O_RDWR);
    if (fd1 < 0 || fd2 < 0) {
        diagnostic("errors.fsync open failed: %s", strerror(errno));
        if (fd1 >= 0) close(fd1);
        if (fd2 >= 0) close(fd2);
        unmount_adapter_volume();
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }

    long first_write = write(fd1, "A", 1);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "first-write", "result", first_write, first_write == 1);

    errno = 0;
    long first_fsync_fd1 = errors_sync(fd1, mode);
    long first_fsync_fd1_errno = first_fsync_fd1 < 0 ? errno : 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "first-fsync-fd1", "result", first_fsync_fd1,
                       first_fsync_fd1 < 0 && first_fsync_fd1_errno == EIO);
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "first-fsync-fd1-errno", "errno", first_fsync_fd1_errno,
                     first_fsync_fd1_errno == EIO);

    errno = 0;
    long first_fsync_fd2 = errors_sync(fd2, mode);
    long first_fsync_fd2_errno = first_fsync_fd2 < 0 ? errno : 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "first-fsync-fd2", "result", first_fsync_fd2,
                       first_fsync_fd2 < 0 && first_fsync_fd2_errno == EIO);
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "first-fsync-fd2-errno", "errno", first_fsync_fd2_errno,
                     first_fsync_fd2_errno == EIO);

    errno = 0;
    long repeat_fsync_fd1 = errors_sync(fd1, mode);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "repeat-fsync-fd1", "result", repeat_fsync_fd1,
                       repeat_fsync_fd1 == 0);
    errno = 0;
    long repeat_fsync_fd2 = errors_sync(fd2, mode);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "repeat-fsync-fd2", "result", repeat_fsync_fd2,
                       repeat_fsync_fd2 == 0);

    long second_write = write(fd1, "B", 1);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "second-write", "result", second_write, second_write == 1);

    errno = 0;
    long second_fsync_fd1 = errors_sync(fd1, mode);
    long second_fsync_fd1_errno = second_fsync_fd1 < 0 ? errno : 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "second-fsync-fd1", "result", second_fsync_fd1,
                       second_fsync_fd1 < 0 && second_fsync_fd1_errno == EIO);
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "second-fsync-fd1-errno", "errno", second_fsync_fd1_errno,
                     second_fsync_fd1_errno == EIO);

    errno = 0;
    long second_fsync_fd2 = errors_sync(fd2, mode);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "second-fsync-fd2", "result", second_fsync_fd2,
                       second_fsync_fd2 < 0);

    errno = 0;
    long final_fsync_fd1 = errors_sync(fd1, mode);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "final-fsync-fd1", "result", final_fsync_fd1,
                       final_fsync_fd1 == 0);
    errno = 0;
    long final_fsync_fd2 = errors_sync(fd2, mode);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "final-fsync-fd2", "result", final_fsync_fd2,
                       final_fsync_fd2 == 0);

    close(fd1);
    close(fd2);
    unmount_adapter_volume();

    bool passed = first_write == 1 && first_fsync_fd1_errno == EIO && first_fsync_fd2_errno == EIO
                  && repeat_fsync_fd1 == 0 && repeat_fsync_fd2 == 0 && second_write == 1
                  && second_fsync_fd1_errno == EIO && second_fsync_fd2 < 0
                  && final_fsync_fd1 == 0 && final_fsync_fd2 == 0;
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed,
               SETUP_SUBTESTS + 13, SETUP_ASSERTIONS + 13);
    diagnostic("errors.fsync probe complete status=%s", passed ? "pass" : "fail");
}


static void run_errors_msync_case(const char *run_id, const char *nonce, const char *manifest_hash,
                                  const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }

    const char *path = ADAPTER_MOUNT_POINT "/marker.txt";
    int fd1 = open(path, O_RDWR);
    int fd2 = open(path, O_RDWR);
    if (fd1 < 0 || fd2 < 0) {
        if (fd1 >= 0) close(fd1);
        if (fd2 >= 0) close(fd2);
        unmount_adapter_volume();
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }

    void *map1 = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd1, 0);
    void *map2 = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd2, 0);
    bool maps_ok = map1 != MAP_FAILED && map2 != MAP_FAILED;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "mmap", "ok", maps_ok ? 1 : 0, maps_ok);
    if (!maps_ok) {
        if (map1 != MAP_FAILED) munmap(map1, 4096);
        if (map2 != MAP_FAILED) munmap(map2, 4096);
        close(fd1);
        close(fd2);
        unmount_adapter_volume();
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS + 1, SETUP_ASSERTIONS + 1);
        return;
    }

    ((char *)map1)[0] = 'A';
    errno = 0;
    long first_msync_fd1 = msync(map1, 4096, MS_SYNC);
    long first_msync_fd1_errno = first_msync_fd1 < 0 ? errno : 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "first-msync-fd1", "result", first_msync_fd1,
                       first_msync_fd1 < 0 && first_msync_fd1_errno == EIO);
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "first-msync-fd1-errno", "errno", first_msync_fd1_errno,
                     first_msync_fd1_errno == EIO);

    errno = 0;
    long first_msync_fd2 = msync(map2, 4096, MS_SYNC);
    long first_msync_fd2_errno = first_msync_fd2 < 0 ? errno : 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "first-msync-fd2", "result", first_msync_fd2,
                       first_msync_fd2 < 0 && first_msync_fd2_errno == EIO);
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "first-msync-fd2-errno", "errno", first_msync_fd2_errno,
                     first_msync_fd2_errno == EIO);

    errno = 0;
    long repeat_msync_fd1 = msync(map1, 4096, MS_SYNC);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "repeat-msync-fd1", "result", repeat_msync_fd1,
                       repeat_msync_fd1 == 0);
    errno = 0;
    long repeat_msync_fd2 = msync(map2, 4096, MS_SYNC);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "repeat-msync-fd2", "result", repeat_msync_fd2,
                       repeat_msync_fd2 == 0);

    ((char *)map1)[0] = 'B';
    errno = 0;
    long second_msync_fd1 = msync(map1, 4096, MS_SYNC);
    long second_msync_fd1_errno = second_msync_fd1 < 0 ? errno : 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "second-msync-fd1", "result", second_msync_fd1,
                       second_msync_fd1 < 0 && second_msync_fd1_errno == EIO);
    emit_errno_named(run_id, nonce, manifest_hash, payload_hash, "second-msync-fd1-errno", "errno", second_msync_fd1_errno,
                     second_msync_fd1_errno == EIO);

    errno = 0;
    long second_msync_fd2 = msync(map2, 4096, MS_SYNC);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "second-msync-fd2", "result", second_msync_fd2,
                       second_msync_fd2 < 0);

    errno = 0;
    long final_msync_fd1 = msync(map1, 4096, MS_SYNC);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "final-msync-fd1", "result", final_msync_fd1,
                       final_msync_fd1 == 0);
    errno = 0;
    long final_msync_fd2 = msync(map2, 4096, MS_SYNC);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "final-msync-fd2", "result", final_msync_fd2,
                       final_msync_fd2 == 0);

    munmap(map1, 4096);
    munmap(map2, 4096);
    close(fd1);
    close(fd2);
    unmount_adapter_volume();

    bool passed = first_msync_fd1_errno == EIO && first_msync_fd2_errno == EIO
                  && repeat_msync_fd1 == 0 && repeat_msync_fd2 == 0
                  && second_msync_fd1_errno == EIO && second_msync_fd2 < 0
                  && final_msync_fd1 == 0 && final_msync_fd2 == 0;
    emit_final(run_id, nonce, manifest_hash, payload_hash, passed,
               SETUP_SUBTESTS + 12, SETUP_ASSERTIONS + 12);
    diagnostic("errors.msync probe complete status=%s", passed ? "pass" : "fail");
}

static void run_persistence_case(const char *run_id, const char *nonce, const char *manifest_hash,
                                 const char *payload_hash, bool sync_file) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        return;
    }

    const char *path = ADAPTER_MOUNT_POINT "/marker.txt";
    int fd = open(path, O_WRONLY);
    long write_result = -1;
    long sync_result = 0;
    if (fd >= 0) {
        write_result = write(fd, "P", 1);
        if (sync_file) {
            sync_result = fsync(fd);
        }
        if (!omit_final_sync) {
            close(fd);
        }
    } else {
        diagnostic("persistence open failed: %s", strerror(errno));
    }

    bool write_ok = write_result == 1;
    bool sync_ok = sync_result == 0;
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "data-write", "result", write_result, write_ok);
    emit_integer_named(run_id, nonce, manifest_hash, payload_hash, "sync-result", "result", sync_result, sync_ok);
    if (!omit_final_sync) {
        unmount_adapter_volume();
    }
    emit_final(run_id, nonce, manifest_hash, payload_hash, write_ok && sync_ok,
               SETUP_SUBTESTS + 2, SETUP_ASSERTIONS + 2);
    diagnostic("persistence probe complete status=%s sync=%s", write_ok && sync_ok ? "pass" : "fail", sync_file ? "yes" : "no");
    if (omit_final_sync) {
        for (;;) {
            pause();
        }
    }
}

static bool effect_write(const char *path, const char *value) {
    int fd = open(path, O_WRONLY | O_CLOEXEC);
    if (fd < 0) {
        diagnostic("open %s failed errno=%d", path, errno);
        return false;
    }
    bool ok = write_all(fd, value, strlen(value));
    if (!ok) diagnostic("write %s failed errno=%d", path, errno);
    close(fd);
    return ok;
}

static bool effect_read(const char *path, char *buf, size_t size) {
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return false;
    ssize_t n = read(fd, buf, size - 1);
    close(fd);
    if (n < 0) return false;
    buf[n] = 0;
    return true;
}

static bool effect_cgroup_setup(void) {
    mkdir("/sys/fs", 0755);
    mkdir("/sys/fs/cgroup", 0755);
    if (mount("cgroup2", "/sys/fs/cgroup", "cgroup2", 0, NULL) && errno != EBUSY) {
        diagnostic("cgroup2 mount failed errno=%d", errno);
        return false;
    }
    if (mkdir("/sys/fs/cgroup/qual", 0755) != 0) {
        diagnostic("cgroup creation failed errno=%d", errno);
        return false;
    }
    return true;
}

static void effect_result(const char *run, const char *nonce, const char *manifest,
                          const char *payload, const char *name, bool value) {
    diagnostic("%s=%d errno=%d", name, value, errno);
    emit_integer_named(run, nonce, manifest, payload, name, "ok", value ? 1 : 0, value);
}

static void run_clone_effect(const char *run, const char *nonce, const char *manifest, const char *payload) {
    bool setup = effect_cgroup_setup();
    int group = setup ? open("/sys/fs/cgroup/qual", O_DIRECTORY | O_RDONLY) : -1;
    int signal_pipe[2] = {-1, -1};
    bool pipe_ok = pipe(signal_pipe) == 0;
    struct clone_args args = {0};
    args.flags = CLONE_INTO_CGROUP;
    args.exit_signal = SIGCHLD;
    args.cgroup = 999999;
    errno = 0;
    long invalid = syscall(SYS_clone3, &args, sizeof(args));
    int invalid_errno = errno;
    diagnostic("clone3 invalid result=%ld errno=%d", invalid, invalid_errno);
    if (invalid == 0) _exit(42);
    int status = 0;
    if (invalid > 0) waitpid((pid_t)invalid, &status, 0);
    bool rejected = invalid == -1 && invalid_errno == EBADF && waitpid(-1, &status, WNOHANG) == -1 && errno == ECHILD;
    effect_result(run, nonce, manifest, payload, "invalid-no-child", rejected);
    bool placed = false;
    if (group >= 0 && pipe_ok) {
        args.cgroup = (uint64_t)group;
        long child = syscall(SYS_clone3, &args, sizeof(args));
        if (child < 0) diagnostic("clone3 target result=%ld errno=%d", child, errno);
        if (child == 0) {
            char content[512];
            bool ok = effect_read("/proc/self/cgroup", content, sizeof(content)) && strstr(content, "0::/qual\n") != NULL;
            char byte = ok ? '1' : '0';
            write(signal_pipe[1], &byte, 1);
            _exit(ok ? 0 : 1);
        }
        if (child > 0) {
            close(signal_pipe[1]);
            signal_pipe[1] = -1;
            char byte = 0;
            struct pollfd ready = {.fd = signal_pipe[0], .events = POLLIN};
            bool reported = poll(&ready, 1, 2000) == 1 && read(signal_pipe[0], &byte, 1) == 1;
            if (!reported) kill((pid_t)child, SIGKILL);
            placed = reported && byte == '1';
            placed = waitpid((pid_t)child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0 && placed;
        }
    }
    effect_result(run, nonce, manifest, payload, "first-action-placement", placed);
    if (group >= 0) close(group);
    if (pipe_ok) {
        close(signal_pipe[0]);
        if (signal_pipe[1] >= 0) close(signal_pipe[1]);
    }
    emit_final(run, nonce, manifest, payload, rejected && placed, 2, 2);
}

static bool effect_move_child(pid_t child) {
    char pid[32];
    snprintf(pid, sizeof(pid), "%ld", (long)child);
    return effect_write("/sys/fs/cgroup/qual/cgroup.procs", pid);
}

static void run_memory_effect(const char *run, const char *nonce, const char *manifest, const char *payload) {
    bool setup = effect_cgroup_setup() && effect_write("/sys/fs/cgroup/cgroup.subtree_control", "+memory") &&
                 effect_write("/sys/fs/cgroup/qual/memory.max", "16777216");
    diagnostic("memory controller setup=%d errno=%d", setup, errno);
    int gate[2] = {-1, -1};
    bool killed = false, counted = false;
    if (setup && pipe(gate) == 0) {
        pid_t child = fork();
        if (child == 0) {
            close(gate[1]);
            char byte;
            if (read(gate[0], &byte, 1) != 1) _exit(2);
            volatile char *p = mmap(NULL, 64 * 1024 * 1024, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
            if (p == MAP_FAILED) _exit(3);
            for (size_t i = 0; i < 64 * 1024 * 1024; i += 4096) p[i] = 1;
            _exit(4);
        }
        close(gate[0]);
        if (child > 0) {
            bool moved = effect_move_child(child);
            if (moved) write(gate[1], "x", 1);
            close(gate[1]);
            int status = 0;
            if (!moved) kill(child, SIGKILL);
            killed = waitpid(child, &status, 0) == child && moved && WIFSIGNALED(status) && WTERMSIG(status) == SIGKILL;
            char events[512];
            counted = effect_read("/sys/fs/cgroup/qual/memory.events", events, sizeof(events)) && strstr(events, "oom_kill 1\n") != NULL;
        } else close(gate[1]);
    }
    effect_result(run, nonce, manifest, payload, "memory-oom-kill", killed);
    effect_result(run, nonce, manifest, payload, "memory-oom-accounted", counted);
    emit_final(run, nonce, manifest, payload, killed && counted, 2, 2);
}

static bool effect_frozen(void) {
    char events[512];
    for (int i = 0; i < 200; ++i) {
        if (effect_read("/sys/fs/cgroup/qual/cgroup.events", events, sizeof(events)) && strstr(events, "frozen 1\n")) return true;
        usleep(10000);
    }
    return false;
}

static void run_freezer_effect(const char *run, const char *nonce, const char *manifest, const char *payload) {
    bool setup = effect_cgroup_setup();
    int output[2] = {-1, -1}, gate[2] = {-1, -1};
    bool stopped = false, resumed = false;
    if (setup && pipe2(output, O_NONBLOCK) == 0 && pipe(gate) == 0) {
        pid_t child = fork();
        if (child == 0) {
            close(gate[1]); close(output[0]);
            char c;
            if (read(gate[0], &c, 1) != 1) _exit(2);
            for (;;) { write(output[1], "x", 1); usleep(1000); }
        }
        close(gate[0]); gate[0] = -1;
        close(output[1]); output[1] = -1;
        if (child > 0) {
            bool moved = effect_move_child(child);
            if (moved) write(gate[1], "x", 1);
            close(gate[1]); gate[1] = -1;
            struct pollfd pollfd = {.fd = output[0], .events = POLLIN};
            bool active = moved && poll(&pollfd, 1, 2000) == 1;
            bool frozen = active && effect_write("/sys/fs/cgroup/qual/cgroup.freeze", "1") && effect_frozen();
            char buf[8192];
            while (read(output[0], buf, sizeof(buf)) > 0) {}
            stopped = frozen && poll(&pollfd, 1, 200) == 0;
            resumed = effect_write("/sys/fs/cgroup/qual/cgroup.freeze", "0") && poll(&pollfd, 1, 2000) == 1;
            kill(child, SIGKILL);
            waitpid(child, NULL, 0);
        }
    }
    if (gate[0] >= 0) close(gate[0]);
    if (gate[1] >= 0) close(gate[1]);
    if (output[0] >= 0) close(output[0]);
    if (output[1] >= 0) close(output[1]);
    effect_result(run, nonce, manifest, payload, "freezer-stops", stopped);
    effect_result(run, nonce, manifest, payload, "freezer-resumes", resumed);
    emit_final(run, nonce, manifest, payload, stopped && resumed, 2, 2);
}

static void run_netns_effect(const char *run, const char *nonce, const char *manifest, const char *payload) {
    bool isolated = false, independent = false;
    int server = socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0);
    struct sockaddr_in addr = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    socklen_t len = sizeof(addr);
    int pair[2];
    if (server >= 0 && bind(server, (struct sockaddr *)&addr, sizeof(addr)) == 0 &&
        listen(server, 1) == 0 && getsockname(server, (struct sockaddr *)&addr, &len) == 0 && pipe(pair) == 0) {
        pid_t child = fork();
        if (child == 0) {
            close(pair[0]); close(server);
            char out[2] = {0, 0};
            if (unshare(CLONE_NEWNET) == 0) {
                int s = socket(AF_INET, SOCK_DGRAM, 0);
                struct ifreq ifr = {0};
                strcpy(ifr.ifr_name, "lo");
                if (s >= 0 && ioctl(s, SIOCGIFFLAGS, &ifr) == 0) {
                    ifr.ifr_flags |= IFF_UP;
                    if (ioctl(s, SIOCSIFFLAGS, &ifr) == 0) {
                        int c = socket(AF_INET, SOCK_STREAM, 0);
                        out[0] = c >= 0 && connect(c, (struct sockaddr *)&addr, sizeof(addr)) == -1 && errno == ECONNREFUSED;
                        if (c >= 0) close(c);
                        int other = socket(AF_INET, SOCK_STREAM, 0);
                        out[1] = other >= 0 && bind(other, (struct sockaddr *)&addr, sizeof(addr)) == 0 && listen(other, 1) == 0;
                        if (other >= 0) close(other);
                    }
                }
                if (s >= 0) close(s);
            } else diagnostic("netns unshare failed errno=%d", errno);
            write(pair[1], out, sizeof(out));
            _exit(0);
        }
        close(pair[1]);
        if (child > 0) {
            char out[2] = {0, 0};
            ssize_t n = read(pair[0], out, sizeof(out));
            int status = 0;
            bool exited = waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0;
            isolated = exited && n == 2 && out[0];
            independent = exited && n == 2 && out[1];
        }
        close(pair[0]);
    }
    if (server >= 0) close(server);
    effect_result(run, nonce, manifest, payload, "netns-refuses-host-listener", isolated);
    effect_result(run, nonce, manifest, payload, "netns-independent-bind", independent);
    emit_final(run, nonce, manifest, payload, isolated && independent, 2, 2);
}

struct effect_message {
    _Alignas(struct nlmsghdr) char data[2048];
    size_t length;
};

static void effect_nl_add(struct effect_message *batch, uint16_t type, uint16_t flags,
                          uint32_t seq, uint8_t family, const char *table, const char *chain) {
    struct nlmsghdr *h = (struct nlmsghdr *)(void *)(batch->data + batch->length);
    h->nlmsg_len = NLMSG_LENGTH(sizeof(struct nfgenmsg));
    h->nlmsg_type = type;
    h->nlmsg_flags = flags;
    h->nlmsg_seq = seq;
    struct nfgenmsg *gen = NLMSG_DATA(h);
    gen->nfgen_family = family;
    gen->version = NFNETLINK_V0;
    if (type == NFNL_MSG_BATCH_BEGIN || type == NFNL_MSG_BATCH_END) gen->res_id = htons(NFNL_SUBSYS_NFTABLES);
    if (table) {
        struct nlattr *a = (struct nlattr *)((char *)h + NLMSG_ALIGN(h->nlmsg_len));
        bool chain_message = type == ((NFNL_SUBSYS_NFTABLES << 8) | NFT_MSG_NEWCHAIN) ||
                             type == ((NFNL_SUBSYS_NFTABLES << 8) | NFT_MSG_GETCHAIN);
        a->nla_type = chain_message ? NFTA_CHAIN_TABLE : NFTA_TABLE_NAME;
        a->nla_len = (uint16_t)(NLA_HDRLEN + strlen(table) + 1);
        memcpy((char *)a + NLA_HDRLEN, table, strlen(table) + 1);
        h->nlmsg_len = NLMSG_ALIGN(h->nlmsg_len) + NLA_ALIGN(a->nla_len);
    }
    if (chain) {
        struct nlattr *a = (struct nlattr *)((char *)h + NLMSG_ALIGN(h->nlmsg_len));
        a->nla_type = NFTA_CHAIN_NAME;
        a->nla_len = (uint16_t)(NLA_HDRLEN + strlen(chain) + 1);
        memcpy((char *)a + NLA_HDRLEN, chain, strlen(chain) + 1);
        h->nlmsg_len = NLMSG_ALIGN(h->nlmsg_len) + NLA_ALIGN(a->nla_len);
    }
    batch->length += NLMSG_ALIGN(h->nlmsg_len);
}

struct effect_reply {
    uint32_t sequence;
    int expected_type;
    int result;
    bool received;
};

static void effect_nl_receive(int fd, struct effect_reply *replies, size_t count) {
    size_t remaining_replies = count;
    for (size_t i = 0; i < count; ++i) replies[i].result = -ETIMEDOUT;
    for (int tries = 0; tries < 8; ++tries) {
        struct pollfd pfd = {.fd = fd, .events = POLLIN};
        if (poll(&pfd, 1, 2000) != 1) return;
        _Alignas(struct nlmsghdr) char buf[8192];
        ssize_t length = recv(fd, buf, sizeof(buf), 0);
        if (length <= 0) return;
        int remaining = (int)length;
        for (struct nlmsghdr *h = (struct nlmsghdr *)(void *)buf; NLMSG_OK(h, remaining); h = NLMSG_NEXT(h, remaining)) {
            for (size_t i = 0; i < count; ++i) {
                struct effect_reply *reply = &replies[i];
                if (reply->received || h->nlmsg_seq != reply->sequence) continue;
                int result = 0;
                if (h->nlmsg_type == NLMSG_ERROR && h->nlmsg_len >= NLMSG_LENGTH(sizeof(struct nlmsgerr))) {
                    result = ((struct nlmsgerr *)NLMSG_DATA(h))->error;
                    if (result == 0 && reply->expected_type != NLMSG_ERROR) continue;
                } else if (h->nlmsg_type != reply->expected_type || h->nlmsg_type == NLMSG_ERROR) {
                    continue;
                }
                reply->result = result;
                reply->received = true;
                if (--remaining_replies == 0) return;
            }
        }
    }
}

static int effect_nl_send(int fd, struct effect_message *batch) {
    struct sockaddr_nl addr = {.nl_family = AF_NETLINK};
    return sendto(fd, batch->data, batch->length, 0, (struct sockaddr *)&addr, sizeof(addr)) == (ssize_t)batch->length ? 0 : -1;
}

static int effect_nl_query(int fd, uint32_t seq, const char *name) {
    struct effect_message b = {0};
    effect_nl_add(&b, (NFNL_SUBSYS_NFTABLES << 8) | NFT_MSG_GETTABLE, NLM_F_REQUEST, seq, NFPROTO_IPV4, name, NULL);
    if (effect_nl_send(fd, &b)) return -EIO;
    struct effect_reply reply = {.sequence = seq, .expected_type = (NFNL_SUBSYS_NFTABLES << 8) | NFT_MSG_NEWTABLE};
    effect_nl_receive(fd, &reply, 1);
    return reply.result;
}

static int effect_nl_query_chain(int fd, uint32_t seq, const char *table, const char *chain) {
    struct effect_message b = {0};
    effect_nl_add(&b, (NFNL_SUBSYS_NFTABLES << 8) | NFT_MSG_GETCHAIN, NLM_F_REQUEST, seq, NFPROTO_IPV4, table, chain);
    if (effect_nl_send(fd, &b)) return -EIO;
    struct effect_reply reply = {.sequence = seq, .expected_type = (NFNL_SUBSYS_NFTABLES << 8) | NFT_MSG_NEWCHAIN};
    effect_nl_receive(fd, &reply, 1);
    return reply.result;
}

static void run_nft_effect(const char *run, const char *nonce, const char *manifest, const char *payload) {
    int fd = socket(AF_NETLINK, SOCK_RAW | SOCK_CLOEXEC, NETLINK_NETFILTER);
    bool committed = false, refused = false, rolled_back = false;
    if (fd >= 0) {
        struct effect_message b = {0};
        effect_nl_add(&b, NFNL_MSG_BATCH_BEGIN, NLM_F_REQUEST, 1, AF_UNSPEC, NULL, NULL);
        effect_nl_add(&b, (NFNL_SUBSYS_NFTABLES << 8) | NFT_MSG_NEWTABLE, NLM_F_REQUEST | NLM_F_ACK | NLM_F_CREATE | NLM_F_EXCL, 2, NFPROTO_IPV4, "qual_anchor", NULL);
        effect_nl_add(&b, (NFNL_SUBSYS_NFTABLES << 8) | NFT_MSG_NEWCHAIN, NLM_F_REQUEST | NLM_F_ACK | NLM_F_CREATE | NLM_F_EXCL, 3, NFPROTO_IPV4, "qual_anchor", "forward");
        effect_nl_add(&b, NFNL_MSG_BATCH_END, NLM_F_REQUEST, 4, AF_UNSPEC, NULL, NULL);
        if (effect_nl_send(fd, &b) == 0) {
            struct effect_reply acks[] = {
                {.sequence = 2, .expected_type = NLMSG_ERROR},
                {.sequence = 3, .expected_type = NLMSG_ERROR}
            };
            effect_nl_receive(fd, acks, sizeof(acks) / sizeof(acks[0]));
            int first = acks[0].result, second = acks[1].result;
            int query = effect_nl_query(fd, 5, "qual_anchor");
            diagnostic("nft commit table=%d chain=%d query=%d", first, second, query);
            committed = first == 0 && second == 0 && query == 0;
        }
        memset(&b, 0, sizeof(b));
        effect_nl_add(&b, NFNL_MSG_BATCH_BEGIN, NLM_F_REQUEST, 6, AF_UNSPEC, NULL, NULL);
        effect_nl_add(&b, (NFNL_SUBSYS_NFTABLES << 8) | NFT_MSG_DELTABLE, NLM_F_REQUEST | NLM_F_ACK, 7, NFPROTO_IPV4, "qual_anchor", NULL);
        effect_nl_add(&b, (NFNL_SUBSYS_NFTABLES << 8) | NFT_MSG_NEWTABLE, NLM_F_REQUEST | NLM_F_ACK | NLM_F_CREATE | NLM_F_EXCL, 8, NFPROTO_IPV4, "qual_rollback", NULL);
        effect_nl_add(&b, (NFNL_SUBSYS_NFTABLES << 8) | NFT_MSG_DELTABLE, NLM_F_REQUEST | NLM_F_ACK, 9, NFPROTO_IPV4, "qual_missing", NULL);
        effect_nl_add(&b, NFNL_MSG_BATCH_END, NLM_F_REQUEST, 10, AF_UNSPEC, NULL, NULL);
        if (effect_nl_send(fd, &b) == 0) {
            struct effect_reply refusal = {.sequence = 9, .expected_type = NLMSG_ERROR};
            effect_nl_receive(fd, &refusal, 1);
            int missing = effect_nl_query(fd, 11, "qual_rollback");
            int anchor = effect_nl_query(fd, 12, "qual_anchor");
            int chain = effect_nl_query_chain(fd, 13, "qual_anchor", "forward");
            diagnostic("nft refused=%d rollback=%d anchor=%d chain=%d", refusal.result, missing, anchor, chain);
            refused = refusal.result == -ENOENT;
            rolled_back = missing == -ENOENT && anchor == 0 && chain == 0;
        }
        close(fd);
    } else diagnostic("NETLINK_NETFILTER socket failed errno=%d", errno);
    effect_result(run, nonce, manifest, payload, "nft-commit", committed);
    effect_result(run, nonce, manifest, payload, "nft-refused", refused);
    effect_result(run, nonce, manifest, payload, "nft-rollback", rolled_back);
    emit_final(run, nonce, manifest, payload, committed && refused && rolled_back, 3, 3);
}

static void terminate_vm(void) {
    if (!omit_final_sync) {
        sync();
    }
    if (serial_fd >= 0) {
        tcdrain(serial_fd);
    }
    diagnostic("requesting poweroff");
    reboot(RB_POWER_OFF);
    diagnostic("poweroff failed: %s; requesting restart", strerror(errno));
    reboot(RB_AUTOBOOT);
    diagnostic("restart failed: %s; exiting init", strerror(errno));
    _exit(0);
}

struct probe_stream {
    const char *run;
    const char *nonce;
    const char *manifest;
    const char *payload;
    bool passed;
    const char *integer_assertion;
};

static void emit_probe_observation(void *context, const struct probe_observation *observation) {
    struct probe_stream *stream = context;
    emit_integer_named(stream->run, stream->nonce, stream->manifest, stream->payload,
                       observation->name, stream->integer_assertion, observation->value, observation->passed);
    stream->passed &= observation->passed;
}

struct vfs_probe_stream {
    struct probe_stream stream;
    char subtest[64];
    char assertions[768];
    size_t length;
    bool subtest_passed;
    size_t assertion_count;
    size_t subtests_emitted;
    size_t assertions_emitted;
};

static void flush_vfs_path_observation(struct vfs_probe_stream *stream) {
    if (stream->assertion_count == 0) return;
    char fields[1024];
    char line[1800];
    common_fields(fields, sizeof(fields), stream->stream.run, stream->stream.nonce,
                  stream->stream.manifest, stream->stream.payload);
    snprintf(line, sizeof(line),
             "QUAL %s %s {%s,\"kind\":\"subtest\",\"subtest\":\"%s\",\"status\":\"%s\",\"assertions\":[%s]}\n",
             stream->stream.run, stream->stream.nonce, fields, stream->subtest,
             stream->subtest_passed ? "pass" : "fail", stream->assertions);
    emit_record(line);
    stream->stream.passed &= stream->subtest_passed;
    stream->subtests_emitted++;
    stream->assertions_emitted += stream->assertion_count;
    stream->assertion_count = 0;
}

static void emit_vfs_path_observation(void *context, const struct vfs_path_observation *observation) {
    struct vfs_probe_stream *stream = context;
    if (stream->assertion_count != 0 && strcmp(stream->subtest, observation->subtest) != 0)
        flush_vfs_path_observation(stream);
    if (stream->assertion_count == 0) {
        snprintf(stream->subtest, sizeof(stream->subtest), "%s", observation->subtest);
        stream->length = 0;
        stream->subtest_passed = true;
    }
    size_t remaining = sizeof(stream->assertions) - stream->length;
    int written = snprintf(stream->assertions + stream->length, remaining,
                           "%s{\"id\":\"%s\",\"value\":%ld}",
                           stream->assertion_count ? "," : "", observation->assertion, observation->value);
    if (written < 0 || (size_t)written >= remaining) {
        stream->assertions[stream->length] = '\0';
        diagnostic("VFS observation JSON overflow for %s", stream->subtest);
        stream->stream.passed = false;
        return;
    }
    stream->length += (size_t)written;
    stream->assertion_count++;
    stream->subtest_passed &= observation->passed;
}

typedef struct vfs_path_result (*mounted_workload_fn)(struct mounted_volume, vfs_path_emit_fn, void *);

static void run_mounted_case(mounted_workload_fn run, const char *run_id, const char *nonce, const char *manifest_hash,
                              const char *payload_hash) {
    struct storage_setup setup;
    if (!begin_storage_case(run_id, nonce, manifest_hash, payload_hash, &setup)) {
        emit_final(run_id, nonce, manifest_hash, payload_hash, false, SETUP_SUBTESTS, SETUP_ASSERTIONS);
        if (setup.mounted) unmount_adapter_volume();
        return;
    }

    struct vfs_probe_stream stream = {
        .stream = {run_id, nonce, manifest_hash, payload_hash, true, "value"},
    };
    struct mounted_volume volume = {.root = ADAPTER_MOUNT_POINT, .device_path = setup.device_path};
    struct vfs_path_result result = run(volume, emit_vfs_path_observation, &stream);
    flush_vfs_path_observation(&stream);
    if (result.error != VFS_PATH_OK) {
        diagnostic("%s infrastructure error %d after %zu observations", active_case_id,
                   result.error, result.emitted);
    } else {
        emit_final(run_id, nonce, manifest_hash, payload_hash, stream.stream.passed,
                   SETUP_SUBTESTS + stream.subtests_emitted,
                   SETUP_ASSERTIONS + stream.assertions_emitted);
    }
    unmount_adapter_volume();
}

static void emit_apps_observation(void *context, const struct apps_observation *observation) {
    struct probe_stream *stream = context;
    if (observation->type == APPS_TEXT) {
        emit_text_named(stream->run, stream->nonce, stream->manifest, stream->payload,
                        observation->name, observation->assertion, observation->text, observation->passed);
    } else {
        emit_integer_named(stream->run, stream->nonce, stream->manifest, stream->payload,
                           observation->name, observation->assertion, observation->integer, observation->passed);
    }
    stream->passed &= observation->passed;
}

int main(int argc, char **argv) {
    int helper = lifecycle_exec_helper(argc, argv);
    if (helper < 0) helper = locks_notify_exec_helper(argc, argv);
    if (helper < 0) helper = identity_exec_helper(argc, argv);
    if (helper >= 0) {
        return helper;
    }

    char cmdline[4096];
    char run_id[128];
    char nonce[128];
    char manifest_hash[128];
    char payload_hash[128];
    char control[64];
    char case_id[128];

    diagnostic("probe init started");
    serial_fd = open_result_serial();
    if (!read_cmdline(cmdline, sizeof(cmdline))) {
        terminate_vm();
    }
    parse_cmdline(cmdline, run_id, sizeof(run_id), nonce, sizeof(nonce), manifest_hash, sizeof(manifest_hash),
                  payload_hash, sizeof(payload_hash), control, sizeof(control), case_id, sizeof(case_id));
    copy_value(case_id, strlen(case_id), active_case_id, sizeof(active_case_id));
    diagnostic("run_id=%s control=%s case=%s", run_id, control, active_case_id);
    if (!run_id[0] || !nonce[0] || !manifest_hash[0] || !payload_hash[0]) {
        diagnostic("missing qualification cmdline parameters");
        terminate_vm();
    }

    emit_start(run_id, nonce, manifest_hash, payload_hash);
    omit_final_sync = strcmp(control, "persistence-cut") == 0;
    if (strcmp(control, "hang") == 0) {
        diagnostic("entering deliberate hang control");
        for (;;) {
            pause();
        }
    }
    if (strcmp(control, "panic") == 0) {
        diagnostic("entering deliberate panic control");
        int trigger = open("/proc/sysrq-trigger", O_WRONLY);
        if (trigger >= 0) {
            write(trigger, "c", 1);
            close(trigger);
        }
        _exit(1);
    }

    mount_sysfs();
    if (strcmp(control, "drop-sys-admin") == 0) {
        drop_sys_admin_capability();
    }
    if (strcmp(active_case_id, "effects.clone") == 0) {
        run_clone_effect(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, "effects.memory") == 0) {
        run_memory_effect(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, "effects.freezer") == 0) {
        run_freezer_effect(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, "effects.netns") == 0) {
        run_netns_effect(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, "effects.nft") == 0) {
        run_nft_effect(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, ADAPTER_CASE_ID) == 0) {
        run_adapter_probe(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, "xfs.recover-marker") == 0 ||
               strcmp(active_case_id, "xfs.recover-marker-cuts") == 0) {
        run_xfs_recovery_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, "xfs.recover-rmap-unmaps") == 0 ||
               strcmp(active_case_id, "xfs.recover-rmap-unmaps-cuts") == 0 ||
               strcmp(active_case_id, "xfs.recover-rui-first-home-sector") == 0) {
        run_xfs_rmap_recovery_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_JOURNAL_REFUSAL_CASE_ID) == 0) {
        run_xfs_journal_refusal_case(run_id, nonce, manifest_hash, payload_hash, control);
    } else if (strcmp(active_case_id, XFS_JOURNAL_ATTRIBUTES_CASE_ID) == 0) {
        run_xfs_journal_attributes_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_JOURNAL_ATTRIBUTES_READBACK_CASE_ID) == 0) {
        run_xfs_journal_attributes_readback_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_JOURNAL_FLUSH_ERROR_CASE_ID) == 0) {
        run_xfs_journal_flush_error_case(run_id, nonce, manifest_hash, payload_hash, control);
    } else if (strcmp(active_case_id, XFS_ALLOC_WRITE_CASE_ID) == 0) {
        run_xfs_alloc_write_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_ALLOC_ENOSPC_CASE_ID) == 0) {
        run_xfs_alloc_enospc_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_ALLOC_FLUSH_ERROR_CASE_ID) == 0) {
        run_xfs_alloc_flush_error_case(run_id, nonce, manifest_hash, payload_hash, control);
    } else if (strcmp(active_case_id, XFS_ALLOC_APPEND_CUT_CASE_ID) == 0) {
        run_xfs_alloc_append_cut_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_ALLOC_TRUNCATE_CASE_ID) == 0) {
        run_xfs_alloc_truncate_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_ALLOC_TRUNCATE_CUT_CASE_ID) == 0) {
        run_xfs_alloc_truncate_cut_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_ALLOC_FALLOC_CASE_ID) == 0) {
        run_xfs_alloc_falloc_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_ALLOC_FALLOC_CUT_CASE_ID) == 0) {
        run_xfs_alloc_falloc_cut_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_ALLOC_PUNCH_CASE_ID) == 0) {
        run_xfs_alloc_punch_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_ALLOC_PUNCH_CUT_CASE_ID) == 0) {
        run_xfs_alloc_punch_cut_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_ALLOC_EXTENTS_CASE_ID) == 0) {
        run_xfs_alloc_extents_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_ALLOC_EXTENTS_CUT_CASE_ID) == 0) {
        run_xfs_alloc_extents_cut_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_ALLOC_SHARED_CASE_ID) == 0) {
        run_xfs_alloc_shared_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_ALLOC_SHARED_CUT_CASE_ID) == 0) {
        run_xfs_alloc_shared_cut_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_REFLINK_CLONE_CASE_ID) == 0) {
        run_xfs_reflink_clone_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_REFLINK_CLONE_CUT_CASE_ID) == 0) {
        run_xfs_reflink_clone_cut_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_REFLINK_EXTENTS_CASE_ID) == 0) {
        run_xfs_reflink_extents_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strncmp(active_case_id, XFS_REFLINK_CLONE_CASE_ID "-", sizeof(XFS_REFLINK_CLONE_CASE_ID)) == 0) {
        run_xfs_reflink_reader_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_ALLOC_TREES_CASE_ID) == 0) {
        run_xfs_alloc_trees_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_ALLOC_TREES_CUT_CASE_ID) == 0) {
        run_xfs_alloc_trees_cut_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strncmp(active_case_id, "xfs.alloc-", 10) == 0) {
        run_xfs_alloc_reader_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_DIR_CREATE_CASE_ID) == 0) {
        run_xfs_dir_create_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_DIR_CREATE_CUT_CASE_ID) == 0) {
        run_xfs_dir_create_cut_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_DIR_NODES_CASE_ID) == 0) {
        run_xfs_dir_nodes_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_DIR_NODES_CUT_CASE_ID) == 0) {
        run_xfs_dir_nodes_cut_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_DIR_REMOVE_CASE_ID) == 0) {
        run_xfs_dir_remove_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_DIR_REMOVE_CUT_CASE_ID) == 0) {
        run_xfs_dir_remove_cut_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_DIR_RENAME_CASE_ID) == 0) {
        run_xfs_dir_rename_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_DIR_RENAME_CUT_CASE_ID) == 0) {
        run_xfs_dir_rename_cut_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_OPS_XATTR_CASE_ID) == 0) {
        run_xfs_ops_xattr_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_OPS_XATTR_CUT_CASE_ID) == 0) {
        run_xfs_ops_xattr_cut_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strncmp(active_case_id, XFS_OPS_XATTR_CASE_ID "-", sizeof(XFS_OPS_XATTR_CASE_ID)) == 0) {
        run_xfs_ops_xattr_reader_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_OPS_ACL_CASE_ID) == 0) {
        run_acl_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, XFS_OPS_CAPABILITY_CASE_ID) == 0) {
        run_capability_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (is_xfs_ops_readback_case()) {
        run_ops_readback_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strncmp(active_case_id, "xfs.dir-", 8) == 0 || strcmp(active_case_id, XFS_RECOVER_UNLINKED_CASE_ID) == 0) {
        run_xfs_dir_reader_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (is_xfs_journal_writer_case()) {
        run_xfs_journal_chmod_case(run_id, nonce, manifest_hash, payload_hash, control);
    } else if (is_xfs_journal_reader_case()) {
        run_xfs_journal_readback_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, "xfs.recover-attributes") == 0 ||
               strcmp(active_case_id, "xfs.recover-attributes-cuts") == 0) {
        run_xfs_attribute_recovery_case(run_id, nonce, manifest_hash, payload_hash);
    } else if ((strncmp(active_case_id, "xfs.read-", 9) == 0 && strcmp(active_case_id, "xfs.read-write") != 0) ||
               strncmp(active_case_id, "xfs.recover-copies", 18) == 0 || strncmp(active_case_id, "xfs.recover-workload", 20) == 0) {
        run_xfs_read_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strncmp(active_case_id, "xfs.", 4) == 0) {
        run_xfs_policy_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, EXT4_READ_CASE_ID) == 0 ||
               strcmp(active_case_id, EXT4_READ_CSUM_CASE_ID) == 0) {
        run_ext4_read_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, BLOCK_IO_CASE_ID) == 0 || strcmp(active_case_id, BLOCK_FLUSH_CASE_ID) == 0) {
        run_block_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, BLOCK_STALLED_CASE_ID) == 0) {
        run_block_stalled_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, EXT4_BAD_ROOT_CASE_ID) == 0 ||
               strcmp(active_case_id, EXT4_BAD_ROOT_CSUM_CASE_ID) == 0) {
        run_ext4_bad_root_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, EXT4_RECOVERY_CASE_ID) == 0) {
        run_ext4_recovery_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, EXT4_MULTIGROUP_CASE_ID) == 0) {
        run_ext4_multigroup_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, EXT4_SPARSE_CASE_ID) == 0) {
        run_ext4_sparse_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, EXT4_WRITE_CASE_ID) == 0) {
        run_ext4_write_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, EXT4_WRITE_READBACK_CASE_ID) == 0) {
        run_ext4_file_case(run_id, nonce, manifest_hash, payload_hash, "marker.txt", "bGMxOS1qb3VybmFsCg==", 13, false);
    } else if (strcmp(active_case_id, "ext4.readback-dir") == 0 || strcmp(active_case_id, "ext4.readback-xattr") == 0) {
        run_ext4_retained_readback(run_id, nonce, manifest_hash, payload_hash);
    } else if (is_ext4_ops_readback_case()) {
        run_ops_readback_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, "ext4.ops-inode-enospc") == 0 ||
               strcmp(active_case_id, "ext4.ops-xattr-enospc") == 0 ||
               strcmp(active_case_id, "ext4.ops-dir-enospc") == 0) {
        run_ext4_metadata_enospc_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, "ext4.ops-mmap") == 0) {
        run_ext4_mmap_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, "ext4.ops-direct") == 0) {
        run_ext4_direct_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, "ext4.ops-capability") == 0) {
        run_capability_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, "ext4.ops-acl") == 0) {
        run_acl_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, "ext4.ops-copy-fault") == 0) {
        run_ext4_copy_fault_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, EXT4_ALLOC_CASE_ID) == 0) {
        run_ext4_alloc_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (is_ext4_alloc_matrix_case()) {
        run_ext4_alloc_matrix_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (is_ext4_dir_matrix_case()) {
        run_ext4_dir_matrix_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, EXT4_DIR_CASE_ID) == 0) {
        run_ext4_dir_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, EXT4_ORPHAN_CASE_ID) == 0) {
        run_ext4_orphan_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, EXT4_XATTR_CASE_ID) == 0) {
        run_ext4_xattr_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, EXT4_DURABILITY_CASE_ID) == 0) {
        run_ext4_durability_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, EXT4_ERRORS_CASE_ID) == 0) {
        run_ext4_errors_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, EXT4_OVERSIZED_SPARSE_CASE_ID) == 0) {
        run_ext4_oversized_sparse_case(run_id, nonce, manifest_hash, payload_hash);

    } else if (strcmp(active_case_id, EXT2_CREATE_CASE_ID) == 0) {
        run_ext2_create_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, EXT2_SPARSE_CASE_ID) == 0) {
        run_ext2_sparse_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, EXT2_LINKS_CASE_ID) == 0) {
        run_ext2_links_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, EXT2_PERMISSIONS_CASE_ID) == 0) {
        run_ext2_permissions_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, EXT2_REMOUNT_CASE_ID) == 0) {
        run_ext2_remount_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, EXT2_ENOSPC_CASE_ID) == 0) {
        run_ext2_enospc_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (vfs_path_is_case(active_case_id)) {
        run_mounted_case(vfs_path_run, run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, DIRTY_WRITEBACK_CASE_ID) == 0) {
        run_mounted_case(dirty_writeback_run, run_id, nonce, manifest_hash, payload_hash);
    } else if (reclaim_is_case(active_case_id)) {
        run_mounted_case(reclaim_run, run_id, nonce, manifest_hash, payload_hash);
    } else if (locks_notify_is_case(active_case_id)) {
        run_mounted_case(locks_notify_run, run_id, nonce, manifest_hash, payload_hash);
    } else if (lifecycle_is_case(active_case_id) || sync_is_case(active_case_id) ||
               apps_is_case(active_case_id) || memory_is_case(active_case_id) ||
               inet_is_case(active_case_id) || clocks_is_case(active_case_id) ||
               diag_is_case(active_case_id) || unix_is_case(active_case_id) ||
               strcmp(active_case_id, IDENTITY_CASE_ID) == 0 || tty_is_case(active_case_id)) {
        struct probe_stream stream = {run_id, nonce, manifest_hash, payload_hash, true, "ok"};
        struct probe_result result;
        if (apps_is_case(active_case_id)) {
            result = apps_run(active_case_id, emit_apps_observation, &stream);
        } else if (strcmp(active_case_id, IDENTITY_CASE_ID) == 0) {
            result = identity_run("/init", emit_probe_observation, &stream);
        } else if (tty_is_case(active_case_id)) {
            stream.integer_assertion = "value";
            result = tty_run(active_case_id, emit_probe_observation, &stream);
        } else if (memory_is_case(active_case_id)) {
            stream.integer_assertion = "value";
            result = memory_run(active_case_id, emit_probe_observation, &stream);
        } else if (diag_is_case(active_case_id)) {
            stream.integer_assertion = "value";
            result = diag_run(active_case_id, emit_probe_observation, &stream);
        } else if (clocks_is_case(active_case_id)) {
            stream.integer_assertion = "value";
            result = clocks_run(active_case_id, emit_probe_observation, &stream);
        } else if (unix_is_case(active_case_id)) {
            stream.integer_assertion = "value";
            result = unix_run(active_case_id, emit_probe_observation, &stream);
        } else if (inet_is_case(active_case_id)) {
            stream.integer_assertion = "value";
            result = inet_run(active_case_id, emit_probe_observation, &stream);
        } else if (sync_is_case(active_case_id)) {
            result = sync_run(active_case_id, emit_probe_observation, &stream);
        } else {
            result = lifecycle_run(active_case_id, "/init", emit_probe_observation, &stream);
        }
        if (result.error != PROBE_OK) {
            diagnostic("%s infrastructure error %d after %zu observations", active_case_id,
                       result.error, result.emitted);
        } else {
            emit_final(run_id, nonce, manifest_hash, payload_hash, stream.passed, result.emitted, result.emitted);
        }
    } else if (strcmp(active_case_id, FD_EVENTFD_CASE_ID) == 0) {
        run_fd_eventfd_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, FD_EPOLL_CASE_ID) == 0) {
        run_fd_epoll_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, FD_PIPE_CASE_ID) == 0) {
        run_fd_pipe_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, FD_LIFETIME_CASE_ID) == 0) {
        run_fd_lifetime_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, ERRORS_FSYNC_CASE_ID) == 0) {
        run_errors_sync_case(run_id, nonce, manifest_hash, payload_hash, 0);
    } else if (strcmp(active_case_id, ERRORS_FDATASYNC_CASE_ID) == 0) {
        run_errors_sync_case(run_id, nonce, manifest_hash, payload_hash, 1);
    } else if (strcmp(active_case_id, ERRORS_SYNCFS_CASE_ID) == 0) {
        run_errors_sync_case(run_id, nonce, manifest_hash, payload_hash, 2);
    } else if (strcmp(active_case_id, ERRORS_MSYNC_CASE_ID) == 0) {
        run_errors_msync_case(run_id, nonce, manifest_hash, payload_hash);
    } else if (strcmp(active_case_id, PERSISTENCE_SYNCED_CASE_ID) == 0) {
        run_persistence_case(run_id, nonce, manifest_hash, payload_hash, true);
    } else if (strcmp(active_case_id, PERSISTENCE_OMITTED_CASE_ID) == 0) {
        run_persistence_case(run_id, nonce, manifest_hash, payload_hash, false);
    } else {
        run_selfcheck_probe(run_id, nonce, manifest_hash, payload_hash);
    }
    terminate_vm();
    return 0;
}
