// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include "rtnl_common.h"
#include <errno.h>
#include <linux/if_addr.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/ioctl.h>
#include <sys/time.h>
#include <time.h>

#define CHECK(expr) do { if (!(expr)) { fprintf(stderr, "line %d: %s errno=%d\n", __LINE__, #expr, errno); return 1; } } while (0)

static char fixture_name[IFNAMSIZ];
static short original_flags;
static int restore_flags;
static uint32_t sequence;
static struct rtnl_reply reply;
static unsigned fixture_index;
static int observed_tentative, observed_ready, observed_deprecated, observed_removed;
static int observed_route_add, observed_route_del;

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
    if (restore_flags && set_flags(original_flags))
        fprintf(stderr, "failed to restore interface flags: errno=%d\n", errno);
}

static int address_flags(struct nlmsghdr *header, unsigned *flags, unsigned *preferred, unsigned *valid)
{
    static const unsigned char prefix[8] = {0xfd, 0x35, 0x12, 0x34, 0, 0, 0, 0};
    if ((header->nlmsg_type != RTM_NEWADDR && header->nlmsg_type != RTM_DELADDR) ||
        header->nlmsg_len < NLMSG_LENGTH(sizeof(struct ifaddrmsg))) return 0;
    struct ifaddrmsg *body = NLMSG_DATA(header);
    if (body->ifa_family != AF_INET6 || body->ifa_index != fixture_index || body->ifa_prefixlen != 64) return 0;
    size_t remaining = IFA_PAYLOAD(header);
    struct rtattr *first = IFA_RTA(body);
    struct rtattr *address = rtnl_find(first, remaining, IFA_ADDRESS);
    if (!address || RTA_PAYLOAD(address) != 16 || memcmp(RTA_DATA(address), prefix, sizeof(prefix))) return 0;
    *flags = body->ifa_flags;
    *preferred = 0;
    *valid = 0;
    struct rtattr *attr = rtnl_find(first, remaining, IFA_FLAGS);
    if (attr && RTA_PAYLOAD(attr) == sizeof(*flags)) memcpy(flags, RTA_DATA(attr), sizeof(*flags));
    attr = rtnl_find(first, remaining, IFA_CACHEINFO);
    if (attr && RTA_PAYLOAD(attr) >= sizeof(struct ifa_cacheinfo)) {
        struct ifa_cacheinfo info;
        memcpy(&info, RTA_DATA(attr), sizeof(info));
        *preferred = info.ifa_prefered;
        *valid = info.ifa_valid;
    }
    return 1;
}

static int route_matches(struct nlmsghdr *header)
{
    if ((header->nlmsg_type != RTM_NEWROUTE && header->nlmsg_type != RTM_DELROUTE) ||
        header->nlmsg_len < NLMSG_LENGTH(sizeof(struct rtmsg))) return 0;
    struct rtmsg *body = NLMSG_DATA(header);
    if (body->rtm_family != AF_INET6 || body->rtm_dst_len != 0 || body->rtm_protocol != RTPROT_RA) return 0;
    size_t remaining = RTM_PAYLOAD(header);
    struct rtattr *attr = rtnl_find(RTM_RTA(body), remaining, RTA_OIF);
    unsigned index = 0;
    if (attr && RTA_PAYLOAD(attr) == sizeof(index)) memcpy(&index, RTA_DATA(attr), sizeof(index));
    return index == fixture_index;
}

static int dump(int fd, int type)
{
    struct rtgenmsg body = {.rtgen_family = AF_INET6};
    sequence++;
    if (rtnl_send(fd, type, NLM_F_REQUEST | NLM_F_DUMP, sequence, &body, sizeof(body)) ||
        rtnl_receive(fd, &reply, sequence) || !reply.saw_done) return -1;
    for (struct nlmsghdr *header = rtnl_first(&reply); header; header = rtnl_next(&reply, header)) {
        unsigned flags, preferred, valid;
        if (type == RTM_GETADDR && address_flags(header, &flags, &preferred, &valid) &&
            !(flags & (IFA_F_TENTATIVE | IFA_F_DADFAILED))) {
            if (preferred > valid || valid > 8) return -1;
            if (valid == 0) return 3;
            return (flags & IFA_F_DEPRECATED) ? 2 : 1;
        }
        if (type == RTM_GETROUTE && route_matches(header)) return 1;
    }
    return 0;
}

static int drain_events(int fd)
{
    unsigned char buffer[16384];
    for (;;) {
        int length = recv(fd, buffer, sizeof(buffer), MSG_DONTWAIT);
        if (length < 0 && errno == EINTR) continue;
        if (length < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) return 0;
        if (length <= 0) return -1;
        for (struct nlmsghdr *header = (void *)buffer; NLMSG_OK(header, (size_t)length); header = NLMSG_NEXT(header, length)) {
            unsigned flags, preferred, valid;
            if (address_flags(header, &flags, &preferred, &valid)) {
                if (header->nlmsg_type == RTM_DELADDR) observed_removed = 1;
                else if (flags & IFA_F_DADFAILED) return -1;
                else if (flags & IFA_F_TENTATIVE) observed_tentative = 1;
                else if (flags & IFA_F_DEPRECATED) observed_deprecated = 1;
                else observed_ready = 1;
            }
            if (route_matches(header)) {
                if (header->nlmsg_type == RTM_DELROUTE) observed_route_del = 1;
                else observed_route_add = 1;
            }
        }
    }
}

static int prefix_present(int fd)
{
    struct rtgenmsg body = {.rtgen_family = AF_INET6};
    sequence++;
    if (rtnl_send(fd, RTM_GETADDR, NLM_F_REQUEST | NLM_F_DUMP, sequence, &body, sizeof(body)) ||
        rtnl_receive(fd, &reply, sequence) || !reply.saw_done) return -1;
    for (struct nlmsghdr *header = rtnl_first(&reply); header; header = rtnl_next(&reply, header)) {
        unsigned flags, preferred, valid;
        if (address_flags(header, &flags, &preferred, &valid)) return 1;
    }
    return 0;
}

static int duplicate_check(int fd, int observer)
{
    int notified = 0;
    struct in6_addr duplicate = IN6ADDR_ANY_INIT;
    for (int attempt = 0; attempt < 120 && !notified; attempt++) {
        struct rtgenmsg body = {.rtgen_family = AF_INET6};
        sequence++;
        CHECK(rtnl_send(fd, RTM_GETADDR, NLM_F_REQUEST | NLM_F_DUMP, sequence, &body, sizeof(body)) == 0);
        CHECK(rtnl_receive(fd, &reply, sequence) == 0 && reply.saw_done);
        for (struct nlmsghdr *header = rtnl_first(&reply); header; header = rtnl_next(&reply, header)) {
            unsigned flags, preferred, valid;
            if (address_flags(header, &flags, &preferred, &valid) && !(flags & (IFA_F_TENTATIVE | IFA_F_DADFAILED))) {
                fprintf(stderr, "duplicate address became usable\n");
                return 1;
            }
        }
        unsigned char buffer[16384];
        for (;;) {
            int length = recv(observer, buffer, sizeof(buffer), MSG_DONTWAIT);
            if (length < 0 && errno == EINTR) continue;
            if (length < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) break;
            CHECK(length > 0);
            for (struct nlmsghdr *header = (void *)buffer; NLMSG_OK(header, (size_t)length); header = NLMSG_NEXT(header, length)) {
                unsigned flags, preferred, valid;
                if (header->nlmsg_type == RTM_DELADDR && address_flags(header, &flags, &preferred, &valid) &&
                    (flags & IFA_F_DADFAILED)) {
                    struct ifaddrmsg *address = NLMSG_DATA(header);
                    struct rtattr *attr = rtnl_find(IFA_RTA(address), IFA_PAYLOAD(header), IFA_ADDRESS);
                    memcpy(&duplicate, RTA_DATA(attr), sizeof(duplicate));
                    notified = 1;
                }
            }
        }
        struct timespec delay = {.tv_nsec = 100000000};
        nanosleep(&delay, NULL);
    }
    CHECK(notified && prefix_present(fd) == 0);
    int socket_fd = socket(AF_INET6, SOCK_DGRAM, 0);
    CHECK(socket_fd >= 0);
    struct sockaddr_in6 target = {.sin6_family = AF_INET6, .sin6_addr = duplicate};
    errno = 0;
    CHECK(bind(socket_fd, (struct sockaddr *)&target, sizeof(target)) == -1 && errno == EADDRNOTAVAIL);
    CHECK(close(socket_fd) == 0);
    return 0;
}

int main(int argc, char **argv)
{
    CHECK(argc == 1 || (argc == 2 && !strcmp(argv[1], "--duplicate")));
    int duplicate = argc == 2;
    int control = socket(AF_INET, SOCK_DGRAM, 0);
    CHECK(control >= 0 && select_fixture(control));
    fixture_index = if_nametoindex(fixture_name);
    CHECK(fixture_index != 0);
    struct ifreq request = {0};
    memcpy(request.ifr_name, fixture_name, sizeof(fixture_name));
    CHECK(ioctl(control, SIOCGIFFLAGS, &request) == 0);
    original_flags = request.ifr_flags;
    CHECK(!(original_flags & IFF_UP) && atexit(restore) == 0);
    int fd = rtnl_open(0);
    int observer = rtnl_open(RTMGRP_IPV6_IFADDR | RTMGRP_IPV6_ROUTE);
    CHECK(fd >= 0 && observer >= 0);
    struct timeval timeout = {.tv_sec = 2};
    CHECK(setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof(timeout)) == 0);
    restore_flags = 1;
    CHECK(set_flags(original_flags | IFF_UP) == 0);
    if (duplicate) {
        CHECK(duplicate_check(fd, observer) == 0);
        CHECK(set_flags(original_flags) == 0);
        restore_flags = 0;
        CHECK(close(fd) == 0 && close(observer) == 0 && close(control) == 0);
        return 0;
    }
    int ready = 0, deprecated = 0, removed = 0, route = 0, route_removed = 0;
    struct timespec start, now;
    CHECK(clock_gettime(CLOCK_MONOTONIC, &start) == 0);
    for (;;) {
        CHECK(clock_gettime(CLOCK_MONOTONIC, &now) == 0);
        if (now.tv_sec - start.tv_sec >= 75 || (!ready && now.tv_sec - start.tv_sec >= 12)) break;
        int address = dump(fd, RTM_GETADDR);
        int gateway = dump(fd, RTM_GETROUTE);
        CHECK(address >= 0 && gateway >= 0);
        if (address == 1) ready = 1;
        if (address == 2) deprecated = 1;
        if (ready && address == 0) removed = 1;
        if (gateway == 1) route = 1;
        if (route && gateway == 0) route_removed = 1;
        CHECK(drain_events(observer) == 0);
        if (ready && deprecated && removed && route && route_removed && observed_ready &&
            observed_deprecated && observed_removed && observed_route_add && observed_route_del) break;
        struct timespec delay = {.tv_nsec = 100000000};
        nanosleep(&delay, NULL);
    }
    fprintf(stderr, "RA_OBS ready=%d deprecated=%d removed=%d route=%d route_removed=%d events=%d%d%d%d%d%d\n",
            ready, deprecated, removed, route, route_removed, observed_tentative, observed_ready,
            observed_deprecated, observed_removed, observed_route_add, observed_route_del);
    CHECK(ready && deprecated && removed && route && route_removed && observed_ready &&
          observed_deprecated && observed_removed && observed_route_add && observed_route_del);
    CHECK(set_flags(original_flags) == 0);
    restore_flags = 0;
    CHECK(close(fd) == 0 && close(observer) == 0 && close(control) == 0);
    return 0;
}
