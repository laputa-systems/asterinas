// SPDX-License-Identifier: MPL-2.0

/* Makes many random changes of every kind and stops without an unmount, so that the log holds updates of most metadata, a part of
   which Linux already wrote to its place. Build it as a static init program. */

#define _GNU_SOURCE
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/xattr.h>
#include <unistd.h>

#define CHANGES 900
#define DIRECTORIES 6
#define OPEN_FILES 8
#define CLONE _IOW(0x94, 9, int)

static uint64_t state = 0x9E3779B97F4A7C15ull * 11 | 1;
static char data[200000];
static char paths[2][128];
static int open_files[OPEN_FILES];

static uint32_t below(uint32_t limit) {
    state ^= state << 13;
    state ^= state >> 7;
    state ^= state << 17;
    return (uint32_t)(state >> 11) % limit;
}

static const char *pick(int slot) {
    const char *name = below(12) == 0 ? "directory" : below(5) == 0 ? "a-rather-long-file-name-to-fill-directory-blocks" : "f";
    snprintf(paths[slot], sizeof(paths[slot]), "/mnt/d%u/%s-%u", below(DIRECTORIES), name, below(*name == 'd' ? 4 : 80));
    return paths[slot];
}

/* Opens a regular file. A FIFO or device would block or do something else. */
static int open_file(const char *path, int flags) {
    struct stat status;
    if (stat(path, &status) == 0 && !S_ISREG(status.st_mode)) return -1;
    return open(path, flags | O_NONBLOCK, 0644);
}

static void write_some(int fd, uint32_t offset, uint32_t length) {
    memset(data, 1 + (int)below(255), length);
    if (pwrite(fd, data, length, offset) < 0) return;
}

static void change_many(int remove) {
    uint32_t directory = below(4), kind = below(3);
    for (uint32_t left = below(200); left > 0; left--) {
        char path[128];
        snprintf(path, sizeof(path), "/mnt/d%u/one-of-many-%u-%u", directory, kind, below(400));
        if (remove) {
            unlink(path);
        } else {
            close(open(path, O_CREAT | O_WRONLY, 0644));
        }
    }
}

static void clone_file(const char *from, const char *to) {
    int source = open_file(from, O_RDONLY), copy = open_file(to, O_RDWR | O_CREAT);
    if (source >= 0 && copy >= 0 && ioctl(copy, CLONE, source) == 0 && below(2)) write_some(copy, below(20) * 4096, below(9000) + 1);
    close(source);
    close(copy);
}

static void change(void) {
    static const mode_t special[] = {S_IFCHR, S_IFBLK, S_IFIFO, S_IFSOCK};
    const char *path = pick(0), *other = pick(1);
    char attribute[16], target[1024];
    snprintf(attribute, sizeof(attribute), "user.k%u", below(12));
    int fd = -1;
    switch (below(19)) {
    case 0: case 1: case 2: if ((fd = open_file(path, O_RDWR | O_CREAT)) >= 0) write_some(fd, below(3) ? 0 : below(1000) * 4096, below(100000)); break;
    case 3: truncate(path, below(400000)); break;
    case 4: if ((fd = open_file(path, O_RDWR)) >= 0) fallocate(fd, FALLOC_FL_KEEP_SIZE | FALLOC_FL_PUNCH_HOLE, below(200000), 1 + below(100000)); break;
    case 5: if ((fd = open_file(path, O_RDWR | O_CREAT)) >= 0) fallocate(fd, below(2) ? FALLOC_FL_KEEP_SIZE : 0, below(400000), 1 + below(400000)); break;
    case 6: case 7: rename(path, other); break;
    case 8: link(path, other); break;
    case 9:
        memset(target, 's', sizeof(target));
        target[below(3) ? 1 + below(90) : 20 + below(1000)] = 0;
        symlink(target, path);
        break;
    case 10: unlink(path); break;
    case 11: mkdir(path, 0700); break;
    case 12: rmdir(path); break;
    case 13: setxattr(path, attribute, target, 1 + below(below(2) ? 60 : 1000), 0); break;
    case 14: if (removexattr(path, attribute) != 0) chmod(path, below(0777)); break;
    case 15: clone_file(path, other); break;
    case 16: mknod(path, special[below(4)] | 0600, makedev(below(500), below(5000))); break;
    case 17: change_many(below(2)); break;
    case 18:
        fd = below(OPEN_FILES);
        close(open_files[fd]);
        /* This file has no name any more, but stays in use. */
        if ((open_files[fd] = open_file(path, O_RDWR)) >= 0) unlink(path);
        return;
    }
    if (fd >= 0 && below(3) == 0) fsync(fd);
    if (fd >= 0) close(fd);
}

int main(void) {
    mount("devtmpfs", "/dev", "devtmpfs", 0, 0);
    int console = open("/dev/console", O_RDWR);
    int failed = mount("/dev/vda", "/mnt", "xfs", 0, "");
    int root = open("/mnt", O_RDONLY);
    memset(open_files, -1, sizeof(open_files));
    for (int i = 0; i < DIRECTORIES; i++) {
        char path[16];
        snprintf(path, sizeof(path), "/mnt/d%d", i);
        failed |= mkdir(path, 0755);
    }
    for (int i = 0; i < CHANGES; i++) {
        change();
        if (below(60) == 0) below(4) ? fsync(root) : syncfs(root);
    }
    failed |= fsync(root);
    dprintf(console, failed ? "WORKLOAD_FAILED\n" : "WORKLOAD_READY\n");
    reboot(RB_AUTOBOOT);
}
