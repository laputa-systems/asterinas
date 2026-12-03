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
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#include "reclaim.h"

enum {
    KIB = 1024,
    MIB = KIB * KIB,
    PAGE_BYTES = 4 * KIB,
    FILE_BYTES = 32 * MIB,
    FILE_PAGES = FILE_BYTES / PAGE_BYTES,
    PRESSURE_FILE_BYTES = 128 * MIB,
    BATCH_BYTES = 256 * KIB,
    FAST_BATCHES = 16,
    MAX_BATCHES = 96 * MIB / BATCH_BYTES,
    LOW_FREE_KIB = 32 * KIB,
    FREE_RESERVE_KIB = 6 * KIB,
    CACHE_READ_RESERVE_KIB = 2 * KIB,
    MIN_EVICTED_PAGES = 16,
    MIN_RECOVERED_KIB = 2 * BATCH_BYTES / KIB,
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
        if ((page + 1) % (FILE_PAGES / 4) == 0) {
            fprintf(stderr, "reclaim-pressure: victim written %zu MiB\n", (page + 1) * PAGE_BYTES / MIB);
        }
    }
    fputs("reclaim-pressure: syncing victim\n", stderr);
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

static int resident_file_pages(int fd, off_t offset, size_t length) {
    void *mapping = mmap(NULL, length, PROT_READ, MAP_SHARED, fd, offset);
    if (mapping == MAP_FAILED) return -1;

    unsigned char residency[FILE_PAGES];
    int result = mincore(mapping, length, residency);
    if (munmap(mapping, length) != 0 || result != 0) return -1;

    int resident = 0;
    for (size_t page = 0; page < length / PAGE_BYTES; page++) resident += residency[page] & 1;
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
    long lowest_free_kib;
    long recovered_free_kib;
    int batches;
    size_t pressure_bytes;
    int resident_under_pressure;
    bool refilled_recovered_capacity;
    bool worker_reaped_successfully;
};

static bool grow_anonymous_pressure(int control, struct pressure_outcome *outcome) {
    while (outcome->batches < MAX_BATCHES) {
        long free_kib = free_memory_kib();
        if (free_kib < 0) return false;
        long available_batches = (free_kib - LOW_FREE_KIB - FREE_RESERVE_KIB) / (BATCH_BYTES / KIB);
        if (available_batches < 1) break;
        int batches = FAST_BATCHES;
        if (batches > available_batches) batches = (int)available_batches;
        if (batches > MAX_BATCHES - outcome->batches) batches = MAX_BATCHES - outcome->batches;
        if (!grow_pressure(control, (unsigned char)batches)) return false;
        outcome->batches += batches;
    }
    return outcome->batches > 0;
}

static bool refill_recovered_capacity(int pressure_fd, unsigned char *buffer) {
    const off_t offset = PRESSURE_FILE_BYTES - BATCH_BYTES;
    if (resident_file_pages(pressure_fd, offset, BATCH_BYTES) != 0) return false;
    if (lseek(pressure_fd, offset, SEEK_SET) != offset ||
        !transfer_data(pressure_fd, buffer, BATCH_BYTES, false)) return false;
    return resident_file_pages(pressure_fd, offset, BATCH_BYTES) == BATCH_BYTES / PAGE_BYTES;
}

static void drive_pressure(int victim_fd, int pressure_fd, int control, struct pressure_outcome *outcome) {
    if (!grow_anonymous_pressure(control, outcome)) return;
    fprintf(stderr, "reclaim-pressure: held anonymous memory %d MiB, reading pressure file\n",
            outcome->batches * BATCH_BYTES / MIB);

    struct timespec start;
    if (clock_gettime(CLOCK_MONOTONIC, &start) != 0) return;

    unsigned char buffer[BATCH_BYTES];
    while (outcome->pressure_bytes < PRESSURE_FILE_BYTES - MIB) {
        struct timespec now;
        if (clock_gettime(CLOCK_MONOTONIC, &now) != 0 ||
            now.tv_sec - start.tv_sec >= SUPERVISOR_SECONDS) return;

        long free_kib = free_memory_kib();
        if (free_kib < CACHE_READ_RESERVE_KIB + BATCH_BYTES / KIB) return;
        if (!transfer_data(pressure_fd, buffer, sizeof(buffer), false)) return;
        outcome->pressure_bytes += sizeof(buffer);
        free_kib = free_memory_kib();
        if (free_kib < 0) return;
        if (free_kib <= LOW_FREE_KIB) {
            if (outcome->lowest_free_kib == 0) {
                fprintf(stderr, "reclaim-pressure: first low sample free-kib=%ld pressure-file-mib=%zu\n",
                        free_kib, outcome->pressure_bytes / MIB);
            }
            if (outcome->lowest_free_kib == 0 || free_kib < outcome->lowest_free_kib) {
                outcome->lowest_free_kib = free_kib;
            }
            usleep(10000);
            outcome->resident_under_pressure = resident_file_pages(victim_fd, 0, FILE_BYTES);
            if (outcome->resident_under_pressure < 0) return;
            free_kib = free_memory_kib();
            if (free_kib < 0) return;
        }
        if (outcome->lowest_free_kib == 0 || outcome->resident_under_pressure < 0 ||
            FILE_PAGES - outcome->resident_under_pressure < MIN_EVICTED_PAGES ||
            free_kib < CACHE_READ_RESERVE_KIB + BATCH_BYTES / KIB ||
            free_kib - outcome->lowest_free_kib < MIN_RECOVERED_KIB) continue;
        outcome->recovered_free_kib = free_kib - outcome->lowest_free_kib;
        outcome->refilled_recovered_capacity = refill_recovered_capacity(pressure_fd, buffer);
        return;
    }
}

static struct pressure_outcome run_pressure(int victim_fd, int pressure_fd) {
    struct pressure_outcome outcome = {
        .initial_free_kib = free_memory_kib(),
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
        close(victim_fd);
        close(pressure_fd);
        _exit(pressure_worker(control[1]));
    }
    close(control[1]);
    if (child > 0) {
        drive_pressure(victim_fd, pressure_fd, control[0], &outcome);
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
    char pressure_path[512];
    int path_length = snprintf(path, sizeof(path), "%s/reclaim-pressure-XXXXXX", mount_root);
    int pressure_path_length = snprintf(pressure_path, sizeof(pressure_path), "%s/pressure.bin", mount_root);
    if (path_length < 0 || (size_t)path_length >= sizeof(path) ||
        pressure_path_length < 0 || (size_t)pressure_path_length >= sizeof(pressure_path) ||
        sysconf(_SC_PAGESIZE) != PAGE_BYTES) {
        return (struct vfs_path_result){0, VFS_PATH_SETUP_FAILED};
    }
    int pressure_fd = open(pressure_path, O_RDONLY | O_CLOEXEC);
    if (pressure_fd < 0) return (struct vfs_path_result){0, VFS_PATH_SETUP_FAILED};
    struct stat status;
    if (fstat(pressure_fd, &status) != 0 || status.st_size != PRESSURE_FILE_BYTES) {
        close(pressure_fd);
        return (struct vfs_path_result){0, VFS_PATH_SETUP_FAILED};
    }
    int fd = mkstemp(path);
    if (fd < 0) {
        close(pressure_fd);
        return (struct vfs_path_result){0, VFS_PATH_SETUP_FAILED};
    }

    fputs("reclaim-pressure: writing victim\n", stderr);
    bool seeded = seed_cache(fd);
    fprintf(stderr, "reclaim-pressure: victim sync completed=%d\n", seeded);
    int warm_pages = seeded ? resident_file_pages(fd, 0, FILE_BYTES) : -1;
    fprintf(stderr, "reclaim-pressure: initially resident victim pages=%d\n", warm_pages);
    bool cache_warmed = warm_pages == FILE_PAGES;
    struct pressure_outcome outcome = { .resident_under_pressure = -1 };
    if (cache_warmed) outcome = run_pressure(fd, pressure_fd);

    bool pressure_reached = outcome.batches > 0 && outcome.pressure_bytes > 0 && outcome.lowest_free_kib > 0;
    bool clean_pages_evicted = pressure_reached && outcome.resident_under_pressure >= 0 &&
                               warm_pages - outcome.resident_under_pressure >= MIN_EVICTED_PAGES;
    fprintf(stderr, "reclaim-pressure: worker reaped successfully=%d\n", outcome.worker_reaped_successfully);
    bool file_preserved = outcome.worker_reaped_successfully && check_file(fd);
    bool cleaned_up = close(pressure_fd) == 0;
    cleaned_up = close(fd) == 0 && cleaned_up;
    cleaned_up = unlink(path) == 0 && cleaned_up;
    fprintf(stderr,
            "reclaim-pressure: warm-pages=%d resident-under-pressure=%d touched-mib=%d "
            "pressure-file-mib=%zu initial-free-kib=%ld lowest-free-kib=%ld recovered-free-kib=%ld\n",
            warm_pages, outcome.resident_under_pressure, outcome.batches * BATCH_BYTES / MIB,
            outcome.pressure_bytes / MIB, outcome.initial_free_kib, outcome.lowest_free_kib,
            outcome.recovered_free_kib);

    observe_check(emit, context, "clean-cache-warmed", cache_warmed);
    observe_check(emit, context, "bounded-pressure-reached", pressure_reached);
    observe_check(emit, context, "clean-pages-evicted", clean_pages_evicted);
    observe_check(emit, context, "recovered-capacity-refilled", outcome.refilled_recovered_capacity);
    observe_check(emit, context, "pressure-worker-reaped", outcome.worker_reaped_successfully);
    observe_check(emit, context, "file-bytes-preserved", file_preserved);
    observe_check(emit, context, "file-cleaned-up", cleaned_up);
    return (struct vfs_path_result){7, VFS_PATH_OK};
}
