// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#include "reclaim.h"

enum {
    KIB = 1024,
    MIB = KIB * KIB,
    PAGE_BYTES = 4 * KIB,
    FILE_BYTES = 12 * MIB,
    FILE_PAGES = FILE_BYTES / PAGE_BYTES,
    BATCH_BYTES = 256 * KIB,
    FAST_BATCHES = 64,
    MAX_BATCHES = 1024 * MIB / BATCH_BYTES,
    LOW_FREE_KIB = 32 * KIB,
    FREE_RESERVE_KIB = 6 * KIB,
    MIN_EVICTED_PAGES = 16,
    WORKER_REPLY_MS = 2500,
    SUPERVISOR_SECONDS = 35,
};

static bool transfer_data(int fd, void *buffer, size_t length, bool writing) {
    char *cursor = buffer;
    while (length != 0) {
        ssize_t amount = writing ? write(fd, cursor, length) : read(fd, cursor, length);
        if (amount < 0 && errno == EINTR) continue;
        if (amount <= 0) return false;
        cursor += amount;
        length -= (size_t)amount;
    }
    return true;
}

static void fill_page(unsigned char *buffer, size_t page) {
    memset(buffer, (unsigned char)(page % 251), PAGE_BYTES);
    memcpy(buffer, &page, sizeof(page));
}

static bool seed_cache(int fd) {
    unsigned char buffer[PAGE_BYTES];
    for (size_t page = 0; page < FILE_PAGES; page++) {
        fill_page(buffer, page);
        if (!transfer_data(fd, buffer, sizeof(buffer), true)) return false;
    }
    return fsync(fd) == 0;
}

static bool check_file(int fd) {
    unsigned char expected[PAGE_BYTES];
    unsigned char actual[PAGE_BYTES];
    if (lseek(fd, 0, SEEK_SET) != 0) return false;
    for (size_t page = 0; page < FILE_PAGES; page++) {
        fill_page(expected, page);
        if (!transfer_data(fd, actual, sizeof(actual), false) ||
            memcmp(expected, actual, sizeof(actual)) != 0) return false;
    }
    return true;
}

static int resident_file_pages(int fd) {
    void *mapping = mmap(NULL, FILE_BYTES, PROT_READ, MAP_SHARED, fd, 0);
    if (mapping == MAP_FAILED) return -1;

    unsigned char residency[FILE_PAGES];
    int result = mincore(mapping, FILE_BYTES, residency);
    if (munmap(mapping, FILE_BYTES) != 0 || result != 0) return -1;

    int resident = 0;
    for (size_t page = 0; page < FILE_PAGES; page++) resident += residency[page] & 1;
    return resident;
}

static long free_memory_kib(void) {
    char buffer[256];
    int fd = open("/proc/meminfo", O_RDONLY | O_CLOEXEC);
    if (fd < 0) return -1;
    ssize_t length = read(fd, buffer, sizeof(buffer) - 1);
    close(fd);
    if (length <= 0) return -1;
    buffer[length] = '\0';

    const char *line = strstr(buffer, "\nMemFree:");
    long free_kib;
    if (line == NULL || sscanf(line, "\nMemFree: %ld kB", &free_kib) != 1) return -1;
    return free_kib;
}

static bool send_byte(int fd, unsigned char byte) {
    return write(fd, &byte, sizeof(byte)) == sizeof(byte);
}

static unsigned char page_tag(size_t offset) {
    return (unsigned char)((offset / PAGE_BYTES) % 251 + 1);
}

struct pressure_mapping {
    volatile unsigned char *pages;
    size_t length;
};

static int pressure_worker(int control) {
    struct pressure_mapping mappings[MAX_BATCHES];
    size_t mapping_count = 0;
    int total_batches = 0;
    bool passed = false;
    for (;;) {
        unsigned char batches;
        if (read(control, &batches, sizeof(batches)) != sizeof(batches)) break;
        if (batches == 0) {
            passed = true;
            break;
        }
        if (batches > MAX_BATCHES - total_batches) break;
        size_t length = (size_t)batches * BATCH_BYTES;
        void *memory = mmap(NULL, length, PROT_READ | PROT_WRITE,
                            MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (memory == MAP_FAILED) {
            fprintf(stderr, "reclaim-pressure: worker mmap of %zu bytes failed: %s\n",
                    length, strerror(errno));
            break;
        }
        volatile unsigned char *pages = memory;
        mappings[mapping_count++] = (struct pressure_mapping){pages, length};
        total_batches += batches;
        for (size_t offset = 0; offset < length; offset += PAGE_BYTES) {
            pages[offset] = page_tag(offset);
        }
        if (!send_byte(control, batches)) break;
    }

    for (size_t i = 0; i < mapping_count; i++) {
        struct pressure_mapping mapping = mappings[i];
        for (size_t offset = 0; passed && offset < mapping.length; offset += PAGE_BYTES) {
            passed = mapping.pages[offset] == page_tag(offset);
        }
        if (munmap((void *)mapping.pages, mapping.length) != 0) passed = false;
    }
    return !passed;
}

static bool grow_pressure(int control, unsigned char batches) {
    if (!send_byte(control, batches)) return false;

    struct pollfd reply = { .fd = control, .events = POLLIN };
    unsigned char acknowledgment;
    return poll(&reply, 1, WORKER_REPLY_MS) == 1 && (reply.revents & POLLIN) != 0 &&
           read(control, &acknowledgment, sizeof(acknowledgment)) == sizeof(acknowledgment) &&
           acknowledgment == batches;
}

static bool reap_worker(pid_t child) {
    const int checks = WORKER_REPLY_MS / 10;
    for (int attempt = 0; attempt < 2 * checks; attempt++) {
        int status;
        pid_t result = waitpid(child, &status, WNOHANG);
        if (result == child) return attempt < checks && WIFEXITED(status) && WEXITSTATUS(status) == 0;
        if (result < 0 && errno != EINTR) return false;
        if (attempt == checks - 1) kill(child, SIGKILL);
        usleep(10000);
    }
    return false;
}

struct pressure_outcome {
    long initial_free_kib;
    long free_before_probe_kib;
    int batches;
    int resident_under_pressure;
    bool worker_reaped_successfully;
};

static void drive_pressure(int fd, int control, struct pressure_outcome *outcome) {
    struct timespec start;
    if (clock_gettime(CLOCK_MONOTONIC, &start) != 0) return;

    for (;;) {
        struct timespec now;
        if (clock_gettime(CLOCK_MONOTONIC, &now) != 0 ||
            now.tv_sec - start.tv_sec >= SUPERVISOR_SECONDS) return;

        long free_kib = free_memory_kib();
        if (free_kib < 0) return;
        if (free_kib <= LOW_FREE_KIB) {
            usleep(30000);
            outcome->free_before_probe_kib = free_kib;
            outcome->resident_under_pressure = resident_file_pages(fd);
            if (outcome->resident_under_pressure < 0 ||
                FILE_PAGES - outcome->resident_under_pressure >= MIN_EVICTED_PAGES) return;
            free_kib = free_memory_kib();
            if (free_kib < 0) return;
        }

        long available_batches = (free_kib - FREE_RESERVE_KIB) / (BATCH_BYTES / KIB);
        if (available_batches < 1 || outcome->batches == MAX_BATCHES) return;
        int batches = free_kib >= 2 * LOW_FREE_KIB ? FAST_BATCHES : 1;
        if (batches > available_batches) batches = (int)available_batches;
        if (batches > MAX_BATCHES - outcome->batches) batches = MAX_BATCHES - outcome->batches;
        if (!grow_pressure(control, (unsigned char)batches)) return;
        outcome->batches += batches;
    }
}

static struct pressure_outcome run_pressure(int fd) {
    struct pressure_outcome outcome = {
        .initial_free_kib = free_memory_kib(),
        .free_before_probe_kib = -1,
        .resident_under_pressure = -1,
    };
    if (outcome.initial_free_kib < 2 * LOW_FREE_KIB) return outcome;

    int control[2];
    if (socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, control) != 0) return outcome;
    struct sigaction ignore_pipe = { .sa_handler = SIG_IGN };
    struct sigaction previous_pipe;
    sigemptyset(&ignore_pipe.sa_mask);
    if (sigaction(SIGPIPE, &ignore_pipe, &previous_pipe) != 0) {
        close(control[0]);
        close(control[1]);
        return outcome;
    }
    pid_t child = fork();
    if (child == 0) {
        close(control[0]);
        close(fd);
        _exit(pressure_worker(control[1]));
    }
    close(control[1]);
    if (child > 0) {
        drive_pressure(fd, control[0], &outcome);
        bool stop_sent = send_byte(control[0], 0);
        close(control[0]);
        outcome.worker_reaped_successfully = reap_worker(child) && stop_sent;
    } else {
        close(control[0]);
    }
    if (sigaction(SIGPIPE, &previous_pipe, NULL) != 0) outcome.worker_reaped_successfully = false;
    return outcome;
}

static void observe_check(vfs_path_emit_fn emit, void *context, const char *name, bool passed) {
    const struct vfs_path_observation value = {
        .subtest = name,
        .assertion = "value",
        .value = passed,
        .passed = passed,
    };
    emit(context, &value);
}

bool reclaim_is_case(const char *case_id) {
    return strcmp(case_id, "memory.ext2-clean-page-pressure") == 0;
}

struct vfs_path_result reclaim_run(const char *mount_root, vfs_path_emit_fn emit, void *context) {
    char path[512];
    int path_length = snprintf(path, sizeof(path), "%s/reclaim-pressure-XXXXXX", mount_root);
    if (path_length < 0 || (size_t)path_length >= sizeof(path) ||
        sysconf(_SC_PAGESIZE) != PAGE_BYTES) {
        return (struct vfs_path_result){0, VFS_PATH_SETUP_FAILED};
    }
    int fd = mkstemp(path);
    if (fd < 0) return (struct vfs_path_result){0, VFS_PATH_SETUP_FAILED};

    int warm_pages = seed_cache(fd) ? resident_file_pages(fd) : -1;
    bool cache_warmed = warm_pages == FILE_PAGES;
    struct pressure_outcome outcome = { .resident_under_pressure = -1 };
    if (cache_warmed) outcome = run_pressure(fd);

    bool pressure_reached = outcome.batches > 0 && outcome.free_before_probe_kib > 0;
    bool clean_pages_evicted = pressure_reached && outcome.resident_under_pressure >= 0 &&
                               warm_pages - outcome.resident_under_pressure >= MIN_EVICTED_PAGES;
    bool file_preserved = outcome.worker_reaped_successfully && check_file(fd);
    bool cleaned_up = close(fd) == 0;
    cleaned_up = unlink(path) == 0 && cleaned_up;
    fprintf(stderr,
            "reclaim-pressure: warm-pages=%d resident-under-pressure=%d touched-mib=%d "
            "initial-free-kib=%ld free-before-probe-kib=%ld\n",
            warm_pages, outcome.resident_under_pressure, outcome.batches * BATCH_BYTES / MIB,
            outcome.initial_free_kib, outcome.free_before_probe_kib);

    observe_check(emit, context, "clean-cache-warmed", cache_warmed);
    observe_check(emit, context, "bounded-pressure-reached", pressure_reached);
    observe_check(emit, context, "clean-pages-evicted", clean_pages_evicted);
    observe_check(emit, context, "pressure-worker-reaped", outcome.worker_reaped_successfully);
    observe_check(emit, context, "file-bytes-preserved", file_preserved);
    observe_check(emit, context, "file-cleaned-up", cleaned_up);
    return (struct vfs_path_result){6, VFS_PATH_OK};
}
