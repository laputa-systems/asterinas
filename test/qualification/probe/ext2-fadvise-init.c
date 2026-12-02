// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <unistd.h>
#define main fadvise_smoke_main
#include "../../initramfs/src/regression/fs/ext2/fadvise.c"
#undef main

int main(void)
{
    mkdir("/sys", 0755);
    if (mount("sysfs", "/sys", "sysfs", 0, NULL) && errno != EBUSY) {
        perror("mount sysfs");
        return 1;
    }
    const char *root = access("/sys/block", F_OK) == 0 ? "/sys/block" : "/sys/class/block";
    DIR *directory = opendir(root);
    if (!directory) { perror("open block sysfs"); return 1; }
    char devnode[512] = "";
    struct dirent *entry;
    while ((entry = readdir(directory))) {
        if (strcmp(entry->d_name, "vda")) continue;
        char path[512];
        unsigned int major_number, minor_number;
        snprintf(path, sizeof(path), "%s/%s/dev", root, entry->d_name);
        FILE *file = fopen(path, "r");
        if (!file) continue;
        int valid = fscanf(file, "%u:%u", &major_number, &minor_number) == 2;
        fclose(file);
        if (!valid) continue;
        snprintf(devnode, sizeof(devnode), "/dev/%s", entry->d_name);
        mkdir("/dev", 0755);
        if (mknod(devnode, S_IFBLK | 0600, makedev(major_number, minor_number)) && errno != EEXIST) {
            perror("mknod");
            return 1;
        }
        break;
    }
    closedir(directory);
    if (!devnode[0]) { fprintf(stderr, "no virtio disk\n"); return 1; }
    mkdir("/mnt", 0755);
    if (mount(devnode, "/mnt", "ext2", 0, NULL)) { perror("mount ext2"); return 1; }
    char *args[] = { "ext2-fadvise-smoke", "/mnt", NULL };
    int status = fadvise_smoke_main(2, args);
    printf("FADVISE_EXIT=%d\n", status);
    fflush(stdout);
    for (;;) pause();
}
