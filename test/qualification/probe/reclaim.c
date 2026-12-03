// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stdio.h>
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
    FILE_BYTES = 4 * MIB,
    FILE_PAGES = FILE_BYTES / PAGE_BYTES,
    PRESSURE_FILE_BYTES = 32 * MIB,
    BATCH_BYTES = 256 * KIB,
    BATCH_PAGES = BATCH_BYTES / PAGE_BYTES,
    LOW_FREE_READ_BYTES = 64 * KIB,
    FAST_BATCHES = 16,
    MAX_BATCHES = 192 * MIB / BATCH_BYTES,
    LOW_FREE_KIB = 32 * KIB,
    ANONYMOUS_RESERVE_KIB = 14 * KIB,
    LOW_FREE_READ_KIB = 12 * KIB,
    CACHE_READ_RESERVE_KIB = 2 * KIB,
    MIN_EVICTED_PAGES = 16,
    MIN_RECOVERED_KIB = 2 * BATCH_BYTES / KIB,
    LOG_PROGRESS_BYTES = 8 * MIB,
    WORKER_REPLY_MS = 2500,
    SUPERVISOR_SECONDS = 35,
};

static long long monotonic_milliseconds(void) {
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &now) != 0) return -1;
    return (long long)now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

static bool read_all(int fd, void *buffer, size_t length) {
    char *cursor = buffer;
    while (length != 0) {
        ssize_t amount = read(fd, cursor, length);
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

static bool check_file(int fd) {
    unsigned char expected[PAGE_BYTES];
    unsigned char actual[BATCH_BYTES];
    if (lseek(fd, 0, SEEK_SET) != 0) return false;
    for (size_t start_page = 0; start_page < FILE_PAGES; start_page += BATCH_PAGES) {
        if (!read_all(fd, actual, sizeof(actual))) return false;
        for (size_t page = 0; page < BATCH_PAGES; page++) {
            fill_page(expected, start_page + page);
            if (memcmp(expected, actual + page * PAGE_BYTES, PAGE_BYTES) != 0) return false;
        }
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
    int status;
    for (int attempt = 0; attempt < checks; attempt++) {
        pid_t result = waitpid(child, &status, WNOHANG);
        if (result == child) return WIFEXITED(status) && WEXITSTATUS(status) == 0;
        if (result < 0 && errno != EINTR) {
            perror("reclaim-pressure: waitpid");
            return false;
        }
        usleep(10000);
    }
    if (kill(child, SIGKILL) < 0 && errno != ESRCH) perror("reclaim-pressure: kill");
    while (waitpid(child, &status, 0) < 0) {
        if (errno == EINTR) continue;
        perror("reclaim-pressure: waitpid after deadline");
        break;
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
        long available_batches = (free_kib - ANONYMOUS_RESERVE_KIB) / (BATCH_BYTES / KIB);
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
        !read_all(pressure_fd, buffer, BATCH_BYTES)) return false;
    return resident_file_pages(pressure_fd, offset, BATCH_BYTES) == BATCH_PAGES;
}

static void drive_pressure(int victim_fd, int pressure_fd, int control, struct pressure_outcome *outcome) {
    if (!grow_anonymous_pressure(control, outcome)) return;
    fprintf(stderr, "reclaim-pressure: t-ms=%lld held-anon-mib=%d starting pressure reads\n",
            monotonic_milliseconds(), outcome->batches * BATCH_BYTES / MIB);

    struct timespec start;
    if (clock_gettime(CLOCK_MONOTONIC, &start) != 0) return;

    unsigned char buffer[BATCH_BYTES];
    while (outcome->pressure_bytes < PRESSURE_FILE_BYTES - MIB) {
        struct timespec now;
        if (clock_gettime(CLOCK_MONOTONIC, &now) != 0 ||
            now.tv_sec - start.tv_sec >= SUPERVISOR_SECONDS) return;

        long free_kib = free_memory_kib();
        size_t read_bytes = free_kib <= LOW_FREE_READ_KIB ? LOW_FREE_READ_BYTES : sizeof(buffer);
        if (free_kib < CACHE_READ_RESERVE_KIB + (long)(read_bytes / KIB)) return;
        if (read_bytes > PRESSURE_FILE_BYTES - MIB - outcome->pressure_bytes) {
            read_bytes = PRESSURE_FILE_BYTES - MIB - outcome->pressure_bytes;
        }
        if (!read_all(pressure_fd, buffer, read_bytes)) return;
        outcome->pressure_bytes += read_bytes;
        free_kib = free_memory_kib();
        if (free_kib < 0) return;
        if (outcome->pressure_bytes == read_bytes ||
            outcome->pressure_bytes % LOG_PROGRESS_BYTES == 0) {
            fprintf(stderr, "reclaim-pressure: t-ms=%lld pressure-file-kib=%zu free-kib=%ld\n",
                    monotonic_milliseconds(), outcome->pressure_bytes / KIB, free_kib);
        }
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
    if (outcome.initial_free_kib < 2 * ANONYMOUS_RESERVE_KIB) return outcome;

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
        fprintf(stderr, "reclaim-pressure: t-ms=%lld stopping worker pressure-file-kib=%zu\n",
                monotonic_milliseconds(), outcome.pressure_bytes / KIB);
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

struct vfs_path_result reclaim_run(struct mounted_volume volume, vfs_path_emit_fn emit, void *context) {
    char path[512];
    char pressure_path[512];
    int path_length = snprintf(path, sizeof(path), "%s/victim.bin", volume.root);
    int pressure_path_length = snprintf(pressure_path, sizeof(pressure_path), "%s/pressure.bin", volume.root);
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
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) {
        close(pressure_fd);
        return (struct vfs_path_result){0, VFS_PATH_SETUP_FAILED};
    }

    fprintf(stderr, "reclaim-pressure: t-ms=%lld warming and checking victim\n",
            monotonic_milliseconds());
    bool victim_bytes_valid = fstat(fd, &status) == 0 && status.st_size == FILE_BYTES && check_file(fd);
    int warm_pages = victim_bytes_valid ? resident_file_pages(fd, 0, FILE_BYTES) : -1;
    fprintf(stderr, "reclaim-pressure: t-ms=%lld initially resident victim pages=%d\n",
            monotonic_milliseconds(), warm_pages);
    bool cache_warmed = warm_pages == FILE_PAGES;
    struct pressure_outcome outcome = { .resident_under_pressure = -1 };
    if (cache_warmed) outcome = run_pressure(fd, pressure_fd);

    bool pressure_reached = outcome.batches > 0 && outcome.pressure_bytes > 0 && outcome.lowest_free_kib > 0;
    bool clean_pages_evicted = pressure_reached && outcome.resident_under_pressure >= 0 &&
                               warm_pages - outcome.resident_under_pressure >= MIN_EVICTED_PAGES;
    fprintf(stderr, "reclaim-pressure: t-ms=%lld worker reaped successfully=%d\n",
            monotonic_milliseconds(), outcome.worker_reaped_successfully);
    if (outcome.worker_reaped_successfully) fputs("reclaim-pressure: checking victim after pressure\n", stderr);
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
