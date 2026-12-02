// SPDX-License-Identifier: MPL-2.0
// Run without arguments on /ext2, or pass an ext2 mountpoint.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

static int fresh_advice(const char *dir, long page, int64_t offset, int64_t length,
                        int expected_error, unsigned int expected_residency)
{
    char path[1024];
    if (snprintf(path, sizeof(path), "%s/fadvise-fresh-XXXXXX", dir) >= (int)sizeof(path)) return 2;
    int fd = mkstemp(path);
    if (fd < 0) return 2;
    char *data = malloc((size_t)page * 3);
    int status = 2;
    if (!data) goto out;
    memset(data, 'z', (size_t)page * 3);
    if (write(fd, data, (size_t)page * 3) != page * 3 || fsync(fd)) goto out;
    errno = 0;
    int error = posix_fadvise(fd, offset, length, POSIX_FADV_DONTNEED);
    if (error == -1) error = errno;
    if (error != expected_error) {
        printf("advice-error=%d expected=%d\n", error, expected_error);
        goto out;
    }
    void *mapping = mmap(NULL, (size_t)page * 3, PROT_READ, MAP_SHARED, fd, 0);
    if (mapping == MAP_FAILED) goto out;
    unsigned char resident[3];
    if (!mincore(mapping, (size_t)page * 3, resident)) {
        unsigned int mask = (resident[0] & 1) | ((resident[1] & 1) << 1) |
                            ((resident[2] & 1) << 2);
        printf("fresh-advice offset=%lld length=%lld error=%d resident=%u,%u,%u\n",
               (long long)offset, (long long)length, error,
               resident[0] & 1, resident[1] & 1, resident[2] & 1);
        if (mask == expected_residency && !memcmp(mapping, data, (size_t)page * 3)) status = 0;
    }
    if (munmap(mapping, (size_t)page * 3)) status = 2;
out:
    free(data);
    if (close(fd)) status = 2;
    if (unlink(path)) status = 2;
    return status;
}

int main(int argc, char **argv)
{
    if (argc > 2) return 2;
    const char *mountpoint = argc == 2 ? argv[1] : "/ext2";
    long page = sysconf(_SC_PAGESIZE);
    if (page <= 0) return 2;
    if (fresh_advice(mountpoint, page, page, 0, 0, 1) ||
        fresh_advice(mountpoint, page, 0, -1, EINVAL, 7) ||
        fresh_advice(mountpoint, page, -1, 0, 0, 0) ||
        fresh_advice(mountpoint, page, 1 - page, 0, 0, 0) ||
        fresh_advice(mountpoint, page, -page, 0, 0, 7) ||
        fresh_advice(mountpoint, page, INT64_MAX, 0, 0, 7)) return 2;
    char path[1024];
    if (snprintf(path, sizeof(path), "%s/fadvise-XXXXXX", mountpoint) >= (int)sizeof(path)) return 2;
    int fd = mkstemp(path);
    if (fd < 0) { perror("mkstemp"); return 2; }
    char *data = NULL;
    int status = 2;
    int residency_matches = 1;
    int path_fd = open(path, O_PATH);
    if (path_fd < 0) { perror("open O_PATH"); goto out; }
    errno = 0;
    int path_result = posix_fadvise(path_fd, 0, 0, POSIX_FADV_DONTNEED);
    if (path_result == -1) path_result = errno;
    errno = 0;
    int path_invalid = posix_fadvise(path_fd, 0, 0, 999);
    if (path_invalid == -1) path_invalid = errno;
    errno = 0;
    int bad_fd_invalid = posix_fadvise(-1, 0, 0, 999);
    if (bad_fd_invalid == -1) bad_fd_invalid = errno;
    errno = 0;
    int bad_fd_negative = posix_fadvise(-1, 0, -1, POSIX_FADV_DONTNEED);
    if (bad_fd_negative == -1) bad_fd_negative = errno;
    errno = 0;
    int path_negative = posix_fadvise(path_fd, 0, -1, POSIX_FADV_DONTNEED);
    if (path_negative == -1) path_negative = errno;
    errno = 0;
    int normal_negative = posix_fadvise(fd, 0, -1, POSIX_FADV_NORMAL);
    if (normal_negative == -1) normal_negative = errno;
    printf("signed-errors=%d,%d,%d\n", bad_fd_negative, path_negative, normal_negative);
    residency_matches &= bad_fd_negative == EBADF && path_negative == EBADF && normal_negative == EINVAL;
    printf("fd-errors=%d,%d,%d\n", path_result, path_invalid, bad_fd_invalid);
    residency_matches &= path_result == EBADF && path_invalid == EBADF && bad_fd_invalid == EBADF;
    if (close(path_fd)) goto out;
    data = malloc((size_t)page * 3);
    if (!data) goto out;
    memset(data, 'a', (size_t)page);
    memset(data + page, 'b', (size_t)page);
    memset(data + 2 * page, 'c', (size_t)page);
    if (write(fd, data, (size_t)page * 3) != page * 3 || fsync(fd)) goto out;
    int result = posix_fadvise(fd, 1, page * 2, POSIX_FADV_DONTNEED);
    if (result) { errno = result; perror("posix_fadvise"); goto out; }
    void *mapping = mmap(NULL, (size_t)page * 3, PROT_READ, MAP_SHARED, fd, 0);
    if (mapping == MAP_FAILED) goto out;
    unsigned char resident[3];
    if (mincore(mapping, (size_t)page * 3, resident)) {
        munmap(mapping, (size_t)page * 3);
        goto out;
    }
    printf("partial-range-resident=%u,%u,%u\n", resident[0] & 1, resident[1] & 1, resident[2] & 1);
    residency_matches &= (resident[0] & 1) && !(resident[1] & 1) && (resident[2] & 1);
    if (memcmp(mapping, data, (size_t)page * 3) != 0) {
        munmap(mapping, (size_t)page * 3);
        goto out;
    }
    if (munmap(mapping, (size_t)page * 3)) goto out;
    result = posix_fadvise(fd, page, 0, POSIX_FADV_DONTNEED);
    if (result) { errno = result; perror("posix_fadvise to EOF"); goto out; }
    mapping = mmap(NULL, (size_t)page * 3, PROT_READ, MAP_SHARED, fd, 0);
    if (mapping == MAP_FAILED) goto out;
    if (mincore(mapping, (size_t)page * 3, resident)) {
        munmap(mapping, (size_t)page * 3);
        goto out;
    }
    // An unmapped page may retain references until an RCU grace period ends.
    // Retry briefly for observation, without imposing a grace-period deadline.
    unsigned int attempts = 0;
    while (((resident[1] | resident[2]) & 1) && attempts < 100) {
        if (munmap(mapping, (size_t)page * 3)) goto out;
        usleep(10000);
        result = posix_fadvise(fd, page, 0, POSIX_FADV_DONTNEED);
        if (result) goto out;
        mapping = mmap(NULL, (size_t)page * 3, PROT_READ, MAP_SHARED, fd, 0);
        if (mapping == MAP_FAILED) goto out;
        if (mincore(mapping, (size_t)page * 3, resident)) {
            munmap(mapping, (size_t)page * 3);
            goto out;
        }
        attempts++;
    }
    printf("post-unmap-resident=%u,%u,%u attempts=%u\n",
           resident[0] & 1, resident[1] & 1, resident[2] & 1, attempts);
    if (memcmp(mapping, data, (size_t)page * 3) != 0) {
        munmap(mapping, (size_t)page * 3);
        goto out;
    }
    result = posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED);
    if (result || mincore(mapping, (size_t)page * 3, resident)) {
        munmap(mapping, (size_t)page * 3);
        goto out;
    }
    printf("mapped-resident=%u,%u,%u\n", resident[0] & 1, resident[1] & 1, resident[2] & 1);
    if (residency_matches && (resident[0] & resident[1] & resident[2] & 1) &&
        memcmp(mapping, data, (size_t)page * 3) == 0) status = 0;
    if (munmap(mapping, (size_t)page * 3)) status = 2;
out:
    free(data);
    if (close(fd)) status = 2;
    if (unlink(path)) status = 2;
    return status;
}
