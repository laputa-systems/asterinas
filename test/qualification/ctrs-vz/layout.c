// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <dirent.h>
#include <fcntl.h>
#include <ftw.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/klog.h>
#include <sys/mount.h>
#include <sys/random.h>
#include <sys/reboot.h>
#include <time.h>
#include <unistd.h>

static int print_property(const char *path, const struct stat *st, int type, struct FTW *info)
{
    (void)st;
    if (type != FTW_F) return 0;
    const char *name = path + info->base;
    int strings = !strcmp(name, "compatible") || !strcmp(name, "device_type") || !strcmp(name, "stdout-path") ||
                  !strcmp(name, "method") || !strcmp(name, "model");
    if (!strings && strcmp(name, "reg") && strcmp(name, "interrupts") &&
        strcmp(name, "linux,initrd-start") && strcmp(name, "linux,initrd-end")) return 0;
    int fd = open(path, O_RDONLY);
    if (fd < 0) return 0;
    unsigned char buf[512];
    ssize_t n = read(fd, buf, sizeof(buf));
    close(fd);
    if (n < 0) return 0;
    printf("DT %s ", path + strlen("/sys/firmware/devicetree/base"));
    for (ssize_t i = 0; i < n; ++i) {
        if (strings) putchar(buf[i] ? buf[i] : ' ');
        else printf("%02x", buf[i]);
    }
    putchar('\n');
    return 0;
}

static void print_file(const char *path)
{
    FILE *file = fopen(path, "r");
    if (!file) return;
    char *line = NULL;
    size_t size = 0;
    while (getline(&line, &size, file) > 0) printf("%s %s", path, line);
    free(line);
    fclose(file);
}

static void print_device_names(const char *path)
{
    DIR *devices = opendir(path);
    if (!devices) return;
    struct dirent *entry;
    while ((entry = readdir(devices))) {
        if (entry->d_name[0] == '.') continue;
        char device[PATH_MAX];
        int n = snprintf(device, sizeof(device), "%s/%s/device", path, entry->d_name);
        if (n >= 0 && (size_t)n < sizeof(device)) print_file(device);
        n = snprintf(device, sizeof(device), "%s/%s", path, entry->d_name);
        if (n < 0 || (size_t)n >= sizeof(device)) continue;
        char target[PATH_MAX];
        ssize_t length = readlink(device, target, sizeof(target) - 1);
        if (length < 0) continue;
        target[length] = '\0';
        printf("%s %s\n", device, target);
    }
    closedir(devices);
}

static void print_boot_messages(void)
{
    char *buffer = malloc(128 * 1024);
    if (!buffer) return;
    int length = klogctl(3, buffer, 128 * 1024 - 1);
    if (length > 0) {
        buffer[length] = '\0';
        for (char *line = strtok(buffer, "\n"); line; line = strtok(NULL, "\n")) {
            if (strstr(line, "started at EL") || strstr(line, "GICv3") ||
                strstr(line, "arch_timer")) printf("dmesg %s\n", line);
        }
    }
    free(buffer);
}

static void print_clock_and_entropy(void)
{
    struct timespec before, after, delay = {.tv_nsec = 20000000};
    if (clock_gettime(CLOCK_MONOTONIC, &before) == 0 && nanosleep(&delay, NULL) == 0 &&
        clock_gettime(CLOCK_MONOTONIC, &after) == 0) {
        long long elapsed = (after.tv_sec - before.tv_sec) * 1000000000LL + after.tv_nsec - before.tv_nsec;
        printf("monotonic advanced=%d\n", elapsed >= delay.tv_nsec);
    }
    unsigned char sample[8];
    ssize_t size = getrandom(sample, sizeof(sample), 0);
    printf("getrandom bytes=%zd\n", size);
}

int main(void)
{
    mount("devtmpfs", "/dev", "devtmpfs", 0, NULL);
    mount("sysfs", "/sys", "sysfs", 0, NULL);
    mount("proc", "/proc", "proc", 0, NULL);
    int console = open("/dev/console", O_RDWR);
    if (console >= 0) {
        dup2(console, 1);
        dup2(console, 2);
    }
    setvbuf(stdout, NULL, _IONBF, 0);
    printf("VZ layout start\n");
    nftw("/sys/firmware/devicetree/base", print_property, 16, FTW_PHYS);
    print_file("/proc/cmdline");
    print_file("/proc/iomem");
    print_device_names("/sys/bus/pci/devices");
    print_device_names("/sys/bus/virtio/devices");
    print_boot_messages();
    print_clock_and_entropy();
    printf("VZ layout end\n");
    reboot(RB_POWER_OFF);
    for (;;) pause();
}
