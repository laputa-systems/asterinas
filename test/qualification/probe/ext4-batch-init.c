// SPDX-License-Identifier: MPL-2.0

// Build with the static x86-64 musl compiler, optionally defining TEST_IDLE or TEST_FAULT.
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <unistd.h>
#define main batch_smoke_main
#include "ext4-batch-smoke.c"
#undef main
int main(void) {
    mkdir("/sys", 0755);
    if (mount("sysfs", "/sys", "sysfs", 0, NULL) && errno != EBUSY) { perror("mount sysfs"); return 1; }
    const char *root = access("/sys/block", F_OK) == 0 ? "/sys/block" : "/sys/class/block";
    DIR *directory = opendir(root);
    if (!directory) { perror("open block sysfs"); return 1; }
    char devnode[512] = "";
    struct dirent *entry;
    while ((entry = readdir(directory))) {
        if (strncmp(entry->d_name, "nvme", 4)) continue;
        char path[512]; unsigned int major_number, minor_number;
        snprintf(path, sizeof(path), "%s/%s/dev", root, entry->d_name);
        FILE *file = fopen(path, "r");
        if (!file) continue;
        int valid = fscanf(file, "%u:%u", &major_number, &minor_number) == 2;
        fclose(file);
        if (!valid) continue;
        snprintf(devnode, sizeof(devnode), "/dev/%s", entry->d_name);
        mkdir("/dev", 0755);
        if (mknod(devnode, S_IFBLK | 0600, makedev(major_number, minor_number)) && errno != EEXIST) { perror("mknod"); return 1; }
        break;
    }
    closedir(directory);
    if (!devnode[0]) { fprintf(stderr, "no nvme disk\n"); return 1; }
    mkdir("/mnt", 0755);
    if (mount(devnode, "/mnt", "ext4", 0, NULL)) { perror("initial mount"); return 1; }
#ifdef TEST_IDLE
    char *args[] = { "ext4-batch-smoke", devnode, "/mnt", "idle", NULL };
    return batch_smoke_main(4, args);
#elif defined(TEST_FAULT)
    char *args[] = { "ext4-batch-smoke", devnode, "/mnt", "fault", NULL };
    return batch_smoke_main(4, args);
#else
    char *args[] = { "ext4-batch-smoke", devnode, "/mnt", NULL };
    return batch_smoke_main(3, args);
#endif
}
