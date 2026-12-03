// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <linux/if_ether.h>
#include <linux/if_packet.h>
#include <net/if.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <time.h>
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

static unsigned sum_bytes(unsigned sum, const unsigned char *bytes, size_t length)
{
    while (length >= 2) {
        sum += ((unsigned)bytes[0] << 8) | bytes[1];
        bytes += 2;
        length -= 2;
    }
    if (length) sum += (unsigned)bytes[0] << 8;
    return sum;
}

static int valid_router_message(const unsigned char *frame, size_t length, unsigned char type)
{
    unsigned char group = type == 133 ? 2 : 1;
    unsigned char destination_mac[6] = {0x33, 0x33, 0, 0, 0, group};
    unsigned char destination_ip[16] = {0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, group};
    if (length < 62 || memcmp(frame, destination_mac, 6) || frame[12] != 0x86 || frame[13] != 0xdd) return 0;
    const unsigned char *ip = frame + 14;
    size_t payload_len = ((size_t)ip[4] << 8) | ip[5];
    size_t minimum = type == 133 ? 8 : 16;
    if (ip[0] >> 4 != 6 || ip[6] != 58 || ip[7] != 255 || payload_len < minimum || payload_len > length - 54 ||
        memcmp(ip + 24, destination_ip, 16) || ip[40] != type || ip[41] != 0) return 0;
    static const unsigned char unspecified[16] = {0};
    int link_local = ip[8] == 0xfe && (ip[9] & 0xc0) == 0x80;
    if (!link_local && (type != 133 || memcmp(ip + 8, unspecified, sizeof(unspecified)))) return 0;
    const unsigned char pseudo[] = {0, 0, (unsigned char)(payload_len >> 8), (unsigned char)payload_len, 0, 0, 0, 58};
    unsigned sum = sum_bytes(0, ip + 8, 32);
    sum = sum_bytes(sum, pseudo, sizeof(pseudo));
    sum = sum_bytes(sum, ip + 40, payload_len);
    while (sum >> 16) sum = (sum & 65535) + (sum >> 16);
    return sum == 65535;
}

static int wait_router_message(int raw, int seconds, unsigned char type)
{
    struct timespec start, now;
    if (clock_gettime(CLOCK_MONOTONIC, &start)) return -1;
    for (;;) {
        if (clock_gettime(CLOCK_MONOTONIC, &now)) return -1;
        long long elapsed_ns = (long long)(now.tv_sec - start.tv_sec) * 1000000000LL + now.tv_nsec - start.tv_nsec;
        if (elapsed_ns >= (long long)seconds * 1000000000LL) return 0;
        struct pollfd ready = {.fd = raw, .events = POLLIN};
        int result = poll(&ready, 1, 500);
        if (result < 0 && errno == EINTR) continue;
        if (result < 0) return -1;
        if (result == 0) continue;
        if (!(ready.revents & POLLIN)) {
            int error = 0;
            socklen_t length = sizeof(error);
            if (getsockopt(raw, SOL_SOCKET, SO_ERROR, &error, &length) || (error && error != ENETDOWN)) return -1;
            struct timespec pause = {.tv_nsec = 100000000};
            nanosleep(&pause, NULL);
            continue;
        }
        unsigned char frame[2048];
        int length = recv(raw, frame, sizeof(frame), MSG_DONTWAIT);
        if (length < 0 && (errno == EAGAIN || errno == EINTR || errno == ENETDOWN)) continue;
        if (length < 0) return -1;
        if (valid_router_message(frame, (size_t)length, type)) return 1;
    }
}

int main(int argc, char **argv)
{
    int duplicate = argc == 2 && strcmp(argv[1], "--duplicate-linklocal") == 0;
    CHECK(argc == 1 || duplicate);
    int control = socket(AF_INET, SOCK_DGRAM, 0);
    CHECK(control >= 0 && select_fixture(control));
    unsigned index = if_nametoindex(fixture_name);
    CHECK(index != 0);
    struct ifreq request = {0};
    memcpy(request.ifr_name, fixture_name, sizeof(fixture_name));
    CHECK(ioctl(control, SIOCGIFFLAGS, &request) == 0);
    original_flags = request.ifr_flags;
    CHECK(!(original_flags & IFF_UP));
    CHECK(atexit(restore) == 0);
    int raw = socket(AF_PACKET, SOCK_RAW, htons(ETH_P_ALL));
    CHECK(raw >= 0);
    struct sockaddr_ll binding = {.sll_family = AF_PACKET, .sll_ifindex = (int)index, .sll_protocol = htons(ETH_P_ALL)};
    CHECK(bind(raw, (struct sockaddr *)&binding, sizeof(binding)) == 0);
    restore_flags = 1;
    CHECK(set_flags(original_flags | IFF_UP) == 0);
    if (duplicate) {
        CHECK(wait_router_message(raw, 8, 133) == 0);
        CHECK(set_flags(original_flags) == 0);
        restore_flags = 0;
        CHECK(close(raw) == 0 && close(control) == 0);
        return 0;
    }
    CHECK(wait_router_message(raw, 12, 133) == 1);
    CHECK(wait_router_message(raw, 8, 134) == 1);
    CHECK(set_flags(original_flags) == 0);
    CHECK(wait_router_message(raw, 5, 133) == 0);
    CHECK(set_flags(original_flags | IFF_UP) == 0);
    CHECK(wait_router_message(raw, 12, 133) == 1);
    CHECK(set_flags(original_flags) == 0);
    restore_flags = 0;
    CHECK(close(raw) == 0 && close(control) == 0);
    return 0;
}
