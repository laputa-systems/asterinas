// SPDX-License-Identifier: MPL-2.0
#ifndef ASTERINAS_TEST_ISOLATED_NIC_H
#define ASTERINAS_TEST_ISOLATED_NIC_H

#include <net/if.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <unistd.h>

#define CHECK(expr) do { if (!(expr)) { fprintf(stderr, "line %d: %s\n", __LINE__, #expr); return 1; } } while (0)

static char fixture_name[IFNAMSIZ];
static short original_flags;
static int restore_flags;

static int select_fixture(int fd)
{
    static const unsigned char mac[6] = {0x52, 0x54, 0, 0x6c, 6, 1};
    struct if_nameindex *interfaces = if_nameindex();
    if (!interfaces) return 0;
    int found = 0;
    for (struct if_nameindex *entry = interfaces; entry->if_index; entry++) {
        struct ifreq request = {0};
        if (strlen(entry->if_name) >= sizeof(request.ifr_name)) continue;
        memcpy(request.ifr_name, entry->if_name, strlen(entry->if_name) + 1);
        if (!ioctl(fd, SIOCGIFHWADDR, &request) && !memcmp(request.ifr_hwaddr.sa_data, mac, sizeof(mac))) {
            memcpy(fixture_name, request.ifr_name, sizeof(fixture_name));
            found = 1;
            break;
        }
    }
    if_freenameindex(interfaces);
    return found;
}

static int set_flags(short flags)
{
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    if (fd < 0) return -1;
    struct ifreq request = {0};
    memcpy(request.ifr_name, fixture_name, sizeof(fixture_name));
    request.ifr_flags = flags;
    int result = ioctl(fd, SIOCSIFFLAGS, &request);
    close(fd);
    return result;
}

static void restore(void)
{
    if (restore_flags && set_flags(original_flags)) fprintf(stderr, "failed to restore interface flags\n");
}

#endif
