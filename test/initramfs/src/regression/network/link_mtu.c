// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include "rtnl_common.h"
#include <errno.h>
#include <poll.h>
#include <linux/if_packet.h>
#include <linux/if_ether.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/ioctl.h>
#include <sys/time.h>

#define CHECK(expr) do { if (!(expr)) { fprintf(stderr, "line %d: %s errno=%d\n", __LINE__, #expr, errno); return 1; } } while (0)

static char device_name[IFNAMSIZ];
static int original_mtu;
static int restore_needed;
static short original_flags;
static int restore_flags;
static uint32_t sequence;
static struct rtnl_reply reply;

static int ioctl_mtu(unsigned long command, int *mtu)
{
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    if (fd < 0) return -1;
    struct ifreq request = {0};
    memcpy(request.ifr_name, device_name, sizeof(request.ifr_name));
    request.ifr_mtu = *mtu;
    int result = ioctl(fd, command, &request);
    *mtu = request.ifr_mtu;
    close(fd);
    return result;
}

static int flags_ioctl(unsigned long command, short *flags)
{
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    if (fd < 0) return -1;
    struct ifreq request = {0};
    memcpy(request.ifr_name, device_name, sizeof(request.ifr_name));
    request.ifr_flags = *flags;
    int result = ioctl(fd, command, &request);
    *flags = request.ifr_flags;
    close(fd);
    return result;
}

static void restore(void)
{
    if (restore_needed && ioctl_mtu(SIOCSIFMTU, &original_mtu))
        fprintf(stderr, "failed to restore MTU: errno=%d\n", errno);
    if (restore_flags && flags_ioctl(SIOCSIFFLAGS, &original_flags))
        fprintf(stderr, "failed to restore interface flags: errno=%d\n", errno);
}

static int set_link(int fd, unsigned index, uint32_t mtu)
{
    unsigned char payload[128] = {0};
    struct ifinfomsg *body = (struct ifinfomsg *)payload;
    body->ifi_family = AF_UNSPEC;
    body->ifi_index = index;
    size_t length = rtnl_put(payload, NLMSG_ALIGN(sizeof(*body)), IFLA_MTU, &mtu, sizeof(mtu));
    sequence++;
    if (rtnl_send(fd, RTM_NEWLINK, NLM_F_REQUEST | NLM_F_ACK, sequence, payload, length) ||
        rtnl_receive(fd, &reply, sequence) || !reply.saw_error) return -9999;
    return reply.error;
}

static int link_mtu(struct nlmsghdr *header, unsigned index)
{
    if (header->nlmsg_type != RTM_NEWLINK || header->nlmsg_len < NLMSG_LENGTH(sizeof(struct ifinfomsg))) return -1;
    struct ifinfomsg *body = NLMSG_DATA(header);
    if ((unsigned)body->ifi_index != index) return -1;
    size_t remaining = IFLA_PAYLOAD(header);
    struct rtattr *attr = rtnl_find(IFLA_RTA(body), remaining, IFLA_MTU);
    uint32_t mtu;
    if (!attr || RTA_PAYLOAD(attr) != sizeof(mtu)) return -1;
    memcpy(&mtu, RTA_DATA(attr), sizeof(mtu));
    return (int)mtu;
}

static int dump_mtu(int fd, unsigned index)
{
    struct ifinfomsg body = {.ifi_family = AF_UNSPEC};
    sequence++;
    if (rtnl_send(fd, RTM_GETLINK, NLM_F_REQUEST | NLM_F_DUMP, sequence, &body, sizeof(body)) ||
        rtnl_receive(fd, &reply, sequence) || !reply.saw_done) return -1;
    for (struct nlmsghdr *header = rtnl_first(&reply); header; header = rtnl_next(&reply, header)) {
        int mtu = link_mtu(header, index);
        if (mtu >= 0) return mtu;
    }
    return -1;
}

static int notified_mtu(int fd, unsigned index, int expected)
{
    for (int packet = 0; packet < 8; packet++) {
        struct pollfd pollfd = {.fd = fd, .events = POLLIN};
        if (poll(&pollfd, 1, 2000) != 1) return 0;
        unsigned char buffer[8192];
        int length = recv(fd, buffer, sizeof(buffer), 0);
        if (length < 0) return 0;
        for (struct nlmsghdr *header = (struct nlmsghdr *)buffer; NLMSG_OK(header, (size_t)length); header = NLMSG_NEXT(header, length)) {
            if (link_mtu(header, index) == expected) return 1;
        }
    }
    return 0;
}

static int select_fixture(void)
{
    static const unsigned char mac[6] = {0x52, 0x54, 0x00, 0x6c, 0x06, 0x01};
    struct if_nameindex *interfaces = if_nameindex();
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    int found = 0;
    if (interfaces && fd >= 0) {
        for (struct if_nameindex *item = interfaces; item->if_index; item++) {
            struct ifreq request = {0};
            if (strlen(item->if_name) >= sizeof(request.ifr_name)) continue;
            memcpy(request.ifr_name, item->if_name, strlen(item->if_name) + 1);
            if (!ioctl(fd, SIOCGIFHWADDR, &request) &&
                !memcmp(request.ifr_hwaddr.sa_data, mac, sizeof(mac))) {
                memcpy(device_name, request.ifr_name, sizeof(device_name));
                found = 1;
                break;
            }
        }
    }
    if (interfaces) if_freenameindex(interfaces);
    if (fd >= 0) close(fd);
    return found;
}

int main(int argc, char **argv)
{
    CHECK(argc == 2 && strlen(argv[1]) < sizeof(device_name));
    memcpy(device_name, "lo", sizeof("lo"));
    int loopback_mtu = 0;
    CHECK(ioctl_mtu(SIOCGIFMTU, &loopback_mtu) == 0 && loopback_mtu == 65536);
    memset(device_name, 0, sizeof(device_name));
    if (!strcmp(argv[1], "--fixture")) {
        CHECK(select_fixture());
    } else {
        memcpy(device_name, argv[1], strlen(argv[1]) + 1);
    }
    unsigned index = if_nametoindex(device_name);
    CHECK(index != 0 && ioctl_mtu(SIOCGIFMTU, &original_mtu) == 0 && original_mtu > 1400);
    CHECK(atexit(restore) == 0);
    CHECK(flags_ioctl(SIOCGIFFLAGS, &original_flags) == 0);
    short flags = original_flags | IFF_UP;
    restore_flags = !(original_flags & IFF_UP);
    CHECK(flags_ioctl(SIOCSIFFLAGS, &flags) == 0);
    int fd = rtnl_open(0), observer = rtnl_open(RTMGRP_LINK);
    CHECK(fd >= 0 && observer >= 0);
    struct timeval timeout = {.tv_sec = 2};
    CHECK(setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof(timeout)) == 0);
    CHECK(dump_mtu(fd, index) == original_mtu);
    restore_needed = 1;
    CHECK(set_link(fd, index, 1400) == 0);
    CHECK(notified_mtu(observer, index, 1400));
    int mtu = 0;
    CHECK(ioctl_mtu(SIOCGIFMTU, &mtu) == 0 && mtu == 1400);
    CHECK(dump_mtu(fd, index) == 1400);
    int packet = socket(AF_PACKET, SOCK_RAW, htons(ETH_P_IP));
    CHECK(packet >= 0);
    struct sockaddr_ll destination = {.sll_family = AF_PACKET, .sll_ifindex = (int)index, .sll_protocol = htons(ETH_P_IP), .sll_halen = ETH_ALEN};
    memset(destination.sll_addr, 0xff, ETH_ALEN);
    char frame[1415] = {0};
    errno = 0;
    CHECK(sendto(packet, frame, sizeof(frame), 0, (struct sockaddr *)&destination, sizeof(destination)) == -1 && errno == EMSGSIZE);
    CHECK(close(packet) == 0);
    CHECK(set_link(fd, index, 67) == -EINVAL);
    CHECK(dump_mtu(fd, index) == 1400);
    mtu = original_mtu;
    CHECK(ioctl_mtu(SIOCSIFMTU, &mtu) == 0);
    CHECK(notified_mtu(observer, index, original_mtu));
    CHECK(dump_mtu(fd, index) == original_mtu);
    mtu = 0;
    CHECK(ioctl_mtu(SIOCGIFMTU, &mtu) == 0 && mtu == original_mtu);
    mtu = 1400;
    CHECK(ioctl_mtu(SIOCSIFMTU, &mtu) == 0);
    CHECK(notified_mtu(observer, index, 1400));
    mtu = 0;
    CHECK(ioctl_mtu(SIOCGIFMTU, &mtu) == 0 && mtu == 1400);
    CHECK(set_link(fd, index, original_mtu) == 0);
    CHECK(notified_mtu(observer, index, original_mtu));
    CHECK(dump_mtu(fd, index) == original_mtu);
    restore_needed = 0;
    if (restore_flags) {
        CHECK(flags_ioctl(SIOCSIFFLAGS, &original_flags) == 0);
        restore_flags = 0;
    }
    close(observer);
    close(fd);
    return 0;
}
