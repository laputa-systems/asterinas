// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/fs.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

#include "dirty-writeback.h"

enum {
    BLOCK_BYTES = 4096,
    CHUNK_BLOCKS = 32,
    FILE_BLOCKS = 128,
    FILE_BYTES = FILE_BLOCKS * BLOCK_BYTES,
    DISK_BYTES = 48 * 1024 * 1024,
    WRITEBACK_WINDOW_MS = 45000,
    POLL_INTERVAL_SECONDS = 1,
};

enum data_pattern {
    ORIGINAL_BYTES,
    REPLACEMENT_BYTES,
};

enum comparison_result {
    BYTES_MATCH,
    BYTES_DIFFER,
    READ_FAILED,
};

static long long now_ms(void) {
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &now) != 0) return -1;
    return (long long)now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

static bool read_block_map(const char *path, uint64_t device_bytes,
                           unsigned int blocks[FILE_BLOCKS]) {
    FILE *manifest = fopen(path, "r");
    if (manifest == NULL) return false;

    bool seen[DISK_BYTES / BLOCK_BYTES] = {false};
    bool valid = true;
    for (size_t index = 0; index < FILE_BLOCKS; index++) {
        char line[32];
        if (fgets(line, sizeof(line), manifest) == NULL) {
            valid = false;
            break;
        }
        char *end;
        errno = 0;
        unsigned long block = strtoul(line, &end, 10);
        if (errno != 0 || end == line || strcmp(end, "\n") != 0 || block == 0 ||
            block >= device_bytes / BLOCK_BYTES || seen[block]) {
            valid = false;
            break;
        }
        seen[block] = true;
        blocks[index] = (unsigned int)block;
    }
    valid = valid && fgetc(manifest) == EOF && !ferror(manifest);
    return fclose(manifest) == 0 && valid;
}

static void fill_block(unsigned char *buffer, size_t logical_block, enum data_pattern pattern) {
    unsigned char fill = (unsigned char)(logical_block % 251 + 1);
    uint64_t encoded_block = logical_block;
    if (pattern == REPLACEMENT_BYTES) {
        fill ^= 0xff;
        encoded_block ^= UINT64_MAX;
    }
    memset(buffer, fill, BLOCK_BYTES);
    memcpy(buffer, &encoded_block, sizeof(encoded_block));
}

static bool write_chunks(int fd) {
    unsigned char buffer[CHUNK_BLOCKS * BLOCK_BYTES];
    for (size_t first = 0; first < FILE_BLOCKS; first += CHUNK_BLOCKS) {
        for (size_t page = 0; page < CHUNK_BLOCKS; page++) {
            fill_block(buffer + page * BLOCK_BYTES, first + page, REPLACEMENT_BYTES);
        }
        ssize_t written = pwrite(fd, buffer, sizeof(buffer), (off_t)first * BLOCK_BYTES);
        if (written != (ssize_t)sizeof(buffer)) {
            fprintf(stderr, "dirty-writeback: buffered write at block %zu returned %zd\n", first, written);
            return false;
        }
    }
    return true;
}

static enum comparison_result check_bytes(int fd, const unsigned int *blocks, size_t limit,
                                          enum data_pattern pattern) {
    _Alignas(BLOCK_BYTES) unsigned char actual[CHUNK_BLOCKS * BLOCK_BYTES];
    unsigned char expected[BLOCK_BYTES];
    for (size_t logical = 0; logical < limit;) {
        unsigned int physical = blocks[logical];
        size_t count = 1;
        while (logical + count < limit && count < CHUNK_BLOCKS &&
               blocks[logical + count] == physical + count) {
            count++;
        }
        size_t bytes = count * BLOCK_BYTES;
        ssize_t amount = pread(fd, actual, bytes, (off_t)physical * BLOCK_BYTES);
        if (amount != (ssize_t)bytes) return READ_FAILED;
        for (size_t page = 0; page < count; page++) {
            fill_block(expected, logical + page, pattern);
            if (memcmp(expected, actual + page * BLOCK_BYTES, BLOCK_BYTES) != 0) return BYTES_DIFFER;
        }
        logical += count;
    }
    return BYTES_MATCH;
}

static bool observe_writeback(int device, const unsigned int blocks[FILE_BLOCKS]) {
    long long start = now_ms();
    if (start < 0) return false;

    for (;;) {
        long long now = now_ms();
        if (now < start || now - start >= WRITEBACK_WINDOW_MS) {
            fputs("dirty-writeback: pre-sync observation window expired\n", stderr);
            return false;
        }
        enum comparison_result early = check_bytes(device, blocks, CHUNK_BLOCKS, REPLACEMENT_BYTES);
        if (early == BYTES_MATCH) {
            now = now_ms();
            if (now < start || now - start >= WRITEBACK_WINDOW_MS) return false;
            fprintf(stderr, "dirty-writeback: first %d blocks reached the device before sync (elapsed-ms=%lld)\n",
                    CHUNK_BLOCKS, now - start);
            return true;
        }
        if (early == READ_FAILED) {
            fputs("dirty-writeback: backing-device read failed before sync\n", stderr);
            return false;
        }
        const struct timespec delay = { .tv_sec = POLL_INTERVAL_SECONDS };
        if (nanosleep(&delay, NULL) != 0 && errno != EINTR) return false;
    }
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

struct vfs_path_result dirty_writeback_run(struct mounted_volume volume, vfs_path_emit_fn emit,
                                           void *context) {
    char file_path[512];
    char map_path[512];
    int file_length = snprintf(file_path, sizeof(file_path), "%s/writeback.bin", volume.root);
    int map_length = snprintf(map_path, sizeof(map_path), "%s/writeback-blocks.txt", volume.root);
    if (file_length < 0 || (size_t)file_length >= sizeof(file_path) ||
        map_length < 0 || (size_t)map_length >= sizeof(map_path)) {
        return (struct vfs_path_result){0, VFS_PATH_SETUP_FAILED};
    }

    int device = open(volume.device_path, O_RDONLY | O_DIRECT | O_CLOEXEC);
    if (device < 0) return (struct vfs_path_result){0, VFS_PATH_SETUP_FAILED};
    struct stat device_status;
    uint64_t device_bytes;
    unsigned int blocks[FILE_BLOCKS];
    if (fstat(device, &device_status) != 0 || !S_ISBLK(device_status.st_mode) ||
        ioctl(device, BLKGETSIZE64, &device_bytes) != 0 || device_bytes != DISK_BYTES ||
        !read_block_map(map_path, device_bytes, blocks)) {
        close(device);
        return (struct vfs_path_result){0, VFS_PATH_SETUP_FAILED};
    }

    int file = open(file_path, O_RDWR | O_CLOEXEC | O_NOFOLLOW);
    if (file < 0) {
        close(device);
        return (struct vfs_path_result){0, VFS_PATH_SETUP_FAILED};
    }
    struct stat file_status;
    unsigned int logical_blocks[FILE_BLOCKS];
    for (size_t block = 0; block < FILE_BLOCKS; block++) logical_blocks[block] = (unsigned int)block;
    bool original_valid = fstat(file, &file_status) == 0 &&
                          S_ISREG(file_status.st_mode) && file_status.st_size == FILE_BYTES &&
                          check_bytes(file, logical_blocks, FILE_BLOCKS, ORIGINAL_BYTES) == BYTES_MATCH &&
                          check_bytes(device, blocks, FILE_BLOCKS, ORIGINAL_BYTES) == BYTES_MATCH;
    bool wrote = original_valid && write_chunks(file);
    if (wrote) fputs("dirty-writeback: buffered writes complete; waiting for backing bytes without sync\n", stderr);
    bool observed_before_sync = wrote && observe_writeback(device, blocks);
    bool synced = wrote && fsync(file) == 0;
    bool verified_storage = synced &&
                            check_bytes(device, blocks, FILE_BLOCKS, REPLACEMENT_BYTES) == BYTES_MATCH;
    bool verified_file = synced && fstat(file, &file_status) == 0 && file_status.st_size == FILE_BYTES &&
                         check_bytes(file, logical_blocks, FILE_BLOCKS, REPLACEMENT_BYTES) == BYTES_MATCH;
    bool closed = close(file) == 0;
    closed = close(device) == 0 && closed;

    observe_check(emit, context, "original-bytes", original_valid);
    observe_check(emit, context, "buffered-writes-complete", wrote);
    observe_check(emit, context, "backing-bytes-before-sync", observed_before_sync);
    observe_check(emit, context, "file-sync-complete", synced);
    observe_check(emit, context, "backing-bytes-after-sync", verified_storage);
    observe_check(emit, context, "file-bytes-after-sync", verified_file);
    observe_check(emit, context, "descriptors-closed", closed);
    return (struct vfs_path_result){7, VFS_PATH_OK};
}
