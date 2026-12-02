// SPDX-License-Identifier: MPL-2.0

/* Standalone guest smoke test; arguments are the mounted device and mountpoint. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <unistd.h>

static void check(int ok, const char *what)
{
    if (!ok) {
        perror(what);
        exit(1);
    }
}

static int create_file(int dir, const char *name)
{
    int fd = openat(dir, name, O_CREAT | O_EXCL | O_RDWR, 0600);
    check(fd >= 0, name);
    return fd;
}

int main(int argc, char **argv)
{
    if (argc < 3 || argc > 4) {
        fprintf(stderr, "usage: %s DEVICE MOUNTPOINT [idle|fault]\n", argv[0]);
        return 2;
    }
    if (argc == 4) {
        if (strcmp(argv[3], "idle") != 0 && strcmp(argv[3], "fault") != 0) {
            fprintf(stderr, "unknown mode: %s\n", argv[3]);
            return 2;
        }
        char path[PATH_MAX];
        int n = snprintf(path, sizeof(path), "%s/%s", argv[2],
                         strcmp(argv[3], "idle") == 0 ? "idle-writeback" : "fault-stage");
        check(n > 0 && (size_t)n < sizeof(path), "file path");
        int fd = open(path, O_CREAT | O_EXCL | O_RDWR, 0600);
        check(fd >= 0, "create staged file");
        if (strcmp(argv[3], "idle") == 0) {
            check(close(fd) == 0, "close idle file");
            sleep(12);
            puts("EXT4_IDLE_READY");
        } else if (strcmp(argv[3], "fault") == 0) {
            errno = 0;
            check(fsync(fd) == -1 && errno == EIO, "first fsync EIO");
            errno = 0;
            check(fsync(fd) == -1 && errno == EIO, "sticky fsync EIO");
            errno = 0;
            check(syncfs(fd) == -1 && errno == EIO, "sticky syncfs EIO");
            n = snprintf(path, sizeof(path), "%s/fault-after", argv[2]);
            check(n > 0 && (size_t)n < sizeof(path), "second file path");
            errno = 0;
            check(open(path, O_CREAT | O_EXCL | O_RDWR, 0600) == -1 && errno == EIO,
                  "sticky create EIO");
            puts("EXT4_STICKY_EIO_PASS");
        }
        fflush(NULL);
        for (;;) pause();
    }
    char path[PATH_MAX];
    int n = snprintf(path, sizeof(path), "%s/batch-smoke", argv[2]);
    check(n > 0 && (size_t)n < sizeof(path), "directory path");
    check(mkdir(path, 0700) == 0, "mkdir");
    int dir = open(path, O_RDONLY | O_DIRECTORY);
    check(dir >= 0, "open directory");

    int first = create_file(dir, "file-sync");
    check(fsync(first) == 0, "file fsync");
    check(close(first) == 0, "close first");
    int second = create_file(dir, "dir-sync");
    check(close(second) == 0, "close second");
    check(fsync(dir) == 0, "directory fsync");
    int third = create_file(dir, "syncfs");
    check(syncfs(third) == 0, "syncfs");
    check(close(third) == 0, "close third");
    int fourth = create_file(dir, "rename-source");
    check(close(fourth) == 0, "close fourth");
    check(renameat(dir, "rename-source", dir, "renamed") == 0, "rename");
    int fifth = create_file(dir, "unlink-pending");
    check(close(fifth) == 0, "close fifth");
    check(unlinkat(dir, "dir-sync", 0) == 0, "unlink");
    int last = create_file(dir, "last");
    check(fsync(last) == 0, "last fsync");
    check(close(last) == 0 && close(dir) == 0, "close");

    check(umount(argv[2]) == 0, "unmount");
    check(mount(argv[1], argv[2], "ext4", 0, NULL) == 0, "remount");
    dir = open(path, O_RDONLY | O_DIRECTORY);
    check(dir >= 0, "open remounted directory");
    struct stat st;
    for (const char *const *name = (const char *const[]){
             "file-sync", "syncfs", "renamed", "unlink-pending", "last", NULL}; *name; ++name)
        check(fstatat(dir, *name, &st, 0) == 0 && S_ISREG(st.st_mode), *name);
    errno = 0;
    check(fstatat(dir, "dir-sync", &st, 0) == -1 && errno == ENOENT, "unlinked name");
    errno = 0;
    check(fstatat(dir, "rename-source", &st, 0) == -1 && errno == ENOENT, "renamed source");
    check(close(dir) == 0, "close remounted directory");
    puts("ext4 batch sync and namespace smoke passed");
    return 0;
}
