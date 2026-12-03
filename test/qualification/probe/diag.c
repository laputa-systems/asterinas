// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include "diag.h"

#include <errno.h>
#include <fcntl.h>
#include <linux/netlink.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <unistd.h>

static void observe(struct probe_result *result, probe_emit_fn emit, void *context,
                    const char *name, long value, long expected) {
    struct probe_observation observation = {name, value, value == expected};
    emit(context, &observation);
    result->emitted++;
}

static ssize_t read_file(const char *path, char *buffer, size_t capacity) {
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return -1;
    ssize_t n = read(fd, buffer, capacity - 1);
    int saved = errno;
    if (close(fd) && n >= 0) return -1;
    errno = saved;
    if (n >= 0) buffer[n] = '\0';
    return n;
}

static int write_file(const char *path, const char *text) {
    int fd = open(path, O_WRONLY | O_CLOEXEC);
    if (fd < 0) return -1;
    size_t length = strlen(text);
    ssize_t n = write(fd, text, length);
    int saved = errno;
    if (close(fd) && n == (ssize_t)length) return -1;
    errno = saved;
    return n == (ssize_t)length ? 0 : -1;
}

static bool field(const char *buffer, ssize_t length, const char *expected) {
    size_t offset = 0;
    while (offset < (size_t)length) {
        size_t remaining = (size_t)length - offset;
        size_t size = strnlen(buffer + offset, remaining);
        if (size == remaining) return false;
        if (!strcmp(buffer + offset, expected)) return true;
        offset += size + 1;
    }
    return false;
}

static unsigned long event_seq(int fd) {
    struct pollfd pfd = {.fd = fd, .events = POLLIN};
    for (int attempt = 0; attempt < 10; attempt++) {
        if (poll(&pfd, 1, 200) <= 0) return 0;
        char buffer[8192];
        ssize_t n = recv(fd, buffer, sizeof(buffer), 0);
        if (n <= 0) return 0;
        if (!field(buffer, n, "ACTION=add") || !field(buffer, n, "SUBSYSTEM=mem") ||
            !field(buffer, n, "DEVNAME=null")) continue;
        size_t offset = 0;
        while (offset < (size_t)n) {
            size_t size = strnlen(buffer + offset, (size_t)n - offset);
            if (size == (size_t)n - offset) return 0;
            if (!strncmp(buffer + offset, "SEQNUM=", 7)) {
                char *end;
                unsigned long seq = strtoul(buffer + offset + 7, &end, 10);
                if (*end == '\0') return seq;
            }
            offset += size + 1;
        }
    }
    return 0;
}

static bool mount_devices(struct probe_result *result, probe_emit_fn emit, void *context) {
    int parent = mkdir("/mnt", 0755);
    int directory = (parent == 0 || errno == EEXIST) ? mkdir("/mnt/qual-lc37-dev", 0755) : -1;
    bool ready = (directory == 0 || errno == EEXIST) &&
                 mount("devtmpfs", "/mnt/qual-lc37-dev", "devtmpfs", 0, NULL) == 0;
    observe(result, emit, context, "devtmpfs-mounted", ready, 1);
    return ready;
}

static void unmount_devices(struct probe_result *result, bool mounted) {
    if ((mounted && umount("/mnt/qual-lc37-dev")) || rmdir("/mnt/qual-lc37-dev"))
        result->error = PROBE_WORKER_FAILED;
}

static void devices(struct probe_result *result, probe_emit_fn emit, void *context) {
    bool mounted = mount_devices(result, emit, context);
    struct stat st;
    int present = stat("/mnt/qual-lc37-dev/null", &st) == 0 && S_ISCHR(st.st_mode) &&
                  major(st.st_rdev) == 1 && minor(st.st_rdev) == 3;
    observe(result, emit, context, "coldplug-node", present, 1);
    char buffer[4096];
    ssize_t n = read_file("/sys/class/mem/null/uevent", buffer, sizeof(buffer));
    int environment = n > 0 && strstr(buffer, "MAJOR=1\n") && strstr(buffer, "MINOR=3\n") &&
                      strstr(buffer, "DEVNAME=null\n");
    observe(result, emit, context, "coldplug-environment", environment, 1);

    int fd = socket(AF_NETLINK, SOCK_DGRAM | SOCK_CLOEXEC, NETLINK_KOBJECT_UEVENT);
    struct sockaddr_nl address = {.nl_family = AF_NETLINK, .nl_groups = 1};
    int bound = fd >= 0 && bind(fd, (struct sockaddr *)&address, sizeof(address)) == 0;
    observe(result, emit, context, "uevent-listener", bound, 1);
    int first_write = bound && write_file("/sys/class/mem/null/uevent", "add\n") == 0;
    unsigned long first = first_write ? event_seq(fd) : 0;
    int second_write = first && write_file("/sys/class/mem/null/uevent", "add\n") == 0;
    unsigned long second = second_write ? event_seq(fd) : 0;
    observe(result, emit, context, "uevent-first", first != 0, 1);
    observe(result, emit, context, "uevent-second", second != 0, 1);
    observe(result, emit, context, "uevent-order", first && second > first, 1);
    if (fd >= 0 && close(fd)) result->error = PROBE_WORKER_FAILED;
    unmount_devices(result, mounted);
}

static void sysctls(struct probe_result *result, probe_emit_fn emit, void *context) {
    char buffer[4096], hostname[256];
    ssize_t n = read_file("/proc/sys/kernel/hostname", buffer, sizeof(buffer));
    int hostname_ok = n > 0 && gethostname(hostname, sizeof(hostname)) == 0;
    if (hostname_ok && buffer[n - 1] == '\n') buffer[--n] = '\0';
    observe(result, emit, context, "hostname-matches", hostname_ok && !strcmp(buffer, hostname), 1);
    n = read_file("/proc/sys/kernel/pid_max", buffer, sizeof(buffer));
    char *end = buffer;
    long pid_max = n > 0 ? strtol(buffer, &end, 10) : 0;
    observe(result, emit, context, "pid-max-valid", n > 0 && end != buffer && *end == '\n' && end[1] == '\0' && pid_max > 0, 1);
    n = read_file("/proc/sys/kernel/dmesg_restrict", buffer, sizeof(buffer));
    observe(result, emit, context, "supported-zero", n == 2 && !strcmp(buffer, "0\n"), 1);
    errno = 0;
    int fd = open("/proc/sys/kernel/qualification_missing_sysctl", O_RDONLY | O_CLOEXEC);
    int error = fd < 0 ? errno : 0;
    observe(result, emit, context, "unsupported-errno", error, ENOENT);
    if (fd >= 0 && close(fd)) result->error = PROBE_WORKER_FAILED;
}

static void kmsg(struct probe_result *result, probe_emit_fn emit, void *context) {
    bool mounted = mount_devices(result, emit, context);
    int reader = open("/mnt/qual-lc37-dev/kmsg", O_RDONLY | O_NONBLOCK | O_CLOEXEC);
    int seeked = reader >= 0 && lseek(reader, 0, SEEK_END) == 0;
    observe(result, emit, context, "reader-seek-end", seeked, 1);
    int written = write_file("/mnt/qual-lc37-dev/kmsg", "<14>qualification-lc37-marker\n") == 0;
    observe(result, emit, context, "write", written, 1);
    bool found = false;
    if (seeked && written) {
        for (int i = 0; i < 100; i++) {
            char buffer[4096];
            ssize_t n = read(reader, buffer, sizeof(buffer) - 1);
            if (n < 0 && errno == EPIPE) continue;
            if (n <= 0) break;
            buffer[n] = '\0';
            if (!strncmp(buffer, "14,", 3) && strstr(buffer, ";qualification-lc37-marker\n")) { found = true; break; }
        }
    }
    observe(result, emit, context, "read-record", found, 1);
    if (reader >= 0 && close(reader)) result->error = PROBE_WORKER_FAILED;
    unmount_devices(result, mounted);
}

bool diag_is_case(const char *id) {
    return !strcmp(id, "diag.devices") || !strcmp(id, "diag.sysctls") || !strcmp(id, "diag.kmsg");
}

struct probe_result diag_run(const char *id, probe_emit_fn emit, void *context) {
    struct probe_result result = {0, PROBE_OK};
    if (!strcmp(id, "diag.devices")) devices(&result, emit, context);
    else if (!strcmp(id, "diag.sysctls")) sysctls(&result, emit, context);
    else if (!strcmp(id, "diag.kmsg")) kmsg(&result, emit, context);
    else result.error = PROBE_UNKNOWN_CASE;
    return result;
}
