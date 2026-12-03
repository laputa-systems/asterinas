// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include "rtnl_common.h"
#include <errno.h>
#include <linux/if_addr.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>
#include <sys/time.h>

#define CHECK(condition) do { if (!(condition)) { fprintf(stderr, "line %d: %s errno=%d\n", __LINE__, #condition, errno); return 1; } } while (0)

static uint32_t sequence;
static struct rtnl_reply reply;
static unsigned cleanup_index;
static struct in6_addr cleanup_addresses[3];
static int cleanup_needed[3];

static int change(int fd, int type, unsigned index, const struct in6_addr *address, uint32_t preferred, uint32_t valid)
{
    unsigned char payload[256] = {0};
    struct ifaddrmsg *body = (struct ifaddrmsg *)payload;
    body->ifa_family = AF_INET6; body->ifa_prefixlen = 128; body->ifa_index = index; body->ifa_flags = IFA_F_NODAD;
    size_t length = NLMSG_ALIGN(sizeof(*body));
    length = rtnl_put(payload, length, IFA_LOCAL, address, sizeof(*address));
    length = rtnl_put(payload, length, IFA_ADDRESS, address, sizeof(*address));
    if (type == RTM_NEWADDR) {
        struct ifa_cacheinfo lifetime = {.ifa_prefered = preferred, .ifa_valid = valid};
        length = rtnl_put(payload, length, IFA_CACHEINFO, &lifetime, sizeof(lifetime));
    }
    uint16_t flags = NLM_F_REQUEST | NLM_F_ACK | (type == RTM_NEWADDR ? NLM_F_CREATE | NLM_F_EXCL : 0);
    sequence++;
    if (rtnl_send(fd, type, flags, sequence, payload, length) || rtnl_receive(fd, &reply, sequence) || !reply.saw_error) return -9999;
    return reply.error;
}

static int cannot_bind(const struct in6_addr *address)
{
    int fd = socket(AF_INET6, SOCK_DGRAM, 0);
    if (fd < 0) return 0;
    struct sockaddr_in6 target = {.sin6_family = AF_INET6, .sin6_addr = *address};
    errno = 0;
    int result = bind(fd, (struct sockaddr *)&target, sizeof(target));
    int error = errno;
    close(fd);
    return result == -1 && error == EADDRNOTAVAIL;
}

static int present(int fd, unsigned index, const struct in6_addr *wanted)
{
    struct ifaddrmsg request = {.ifa_family = AF_INET6};
    sequence++;
    if (rtnl_send(fd, RTM_GETADDR, NLM_F_REQUEST | NLM_F_DUMP, sequence, &request, sizeof(request)) ||
        rtnl_receive(fd, &reply, sequence) || !reply.saw_done) return -1;
    for (struct nlmsghdr *header = rtnl_first(&reply); header; header = rtnl_next(&reply, header)) {
        if (header->nlmsg_type != RTM_NEWADDR || header->nlmsg_len < NLMSG_LENGTH(sizeof(struct ifaddrmsg))) continue;
        struct ifaddrmsg *body = NLMSG_DATA(header);
        if (body->ifa_family != AF_INET6 || body->ifa_index != index) continue;
        int remaining = IFA_PAYLOAD(header);
        for (struct rtattr *attr = IFA_RTA(body); RTA_OK(attr, remaining); attr = RTA_NEXT(attr, remaining))
            if (attr->rta_type == IFA_ADDRESS && RTA_PAYLOAD(attr) == sizeof(*wanted) && !memcmp(RTA_DATA(attr), wanted, sizeof(*wanted))) return (body->ifa_flags & IFA_F_DEPRECATED) ? 2 : 1;
    }
    return 0;
}

/* These aliases belong exclusively to this test in its isolated guest fixture. */
static int add_owned(int fd, unsigned index, size_t slot, uint32_t preferred, uint32_t valid)
{
    int found = present(fd, index, &cleanup_addresses[slot]);
    if (found != 0) {
        fprintf(stderr, "IPv6 fixture address %zu is %s before add\n", slot,
                found < 0 ? "unconfirmed" : "already present");
        return -9999;
    }
    cleanup_needed[slot] = 1;
    int result = change(fd, RTM_NEWADDR, index, &cleanup_addresses[slot], preferred, valid);
    if (result == -9999)
        fprintf(stderr, "IPv6 add %zu: ACK unavailable; cleanup assumes exclusive isolated fixture ownership\n", slot);
    else if (result != 0)
        cleanup_needed[slot] = 0;
    return result;
}

static void cleanup(void)
{
    int needed = 0;
    for (size_t i = 0; i < 3; i++) needed |= cleanup_needed[i];
    if (!needed) return;
    int fd = rtnl_open(0);
    if (fd < 0) {
        for (size_t i = 0; i < 3; i++)
            if (cleanup_needed[i]) fprintf(stderr, "IPv6 cleanup %zu: ownership and release unconfirmed (socket)\n", i);
        return;
    }
    struct timeval timeout = {.tv_sec = 2};
    if (setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof(timeout)) != 0) {
        fprintf(stderr, "IPv6 cleanup: release unconfirmed, cannot set receive timeout errno=%d\n", errno);
        close(fd);
        return;
    }
    for (size_t i = 0; i < 3; i++) {
        if (!cleanup_needed[i]) continue;
        int found = present(fd, cleanup_index, &cleanup_addresses[i]);
        if (found < 0) {
            fprintf(stderr, "IPv6 cleanup %zu: ownership and release unconfirmed (dump)\n", i);
            continue;
        }
        if (found) {
            int result = change(fd, RTM_DELADDR, cleanup_index, &cleanup_addresses[i], 0, 0);
            if (result != 0) fprintf(stderr, "IPv6 cleanup %zu: delete result=%d\n", i, result);
        }
        found = present(fd, cleanup_index, &cleanup_addresses[i]);
        if (found != 0)
            fprintf(stderr, "IPv6 cleanup %zu: release %s\n", i, found < 0 ? "unconfirmed" : "failed");
        else
            cleanup_needed[i] = 0;
    }
    close(fd);
}

static int event(int fd, int type, unsigned index, const struct in6_addr *wanted)
{
    struct pollfd ready = {.fd = fd, .events = POLLIN};
    if (poll(&ready, 1, 2000) != 1 || !(ready.revents & POLLIN)) return 0;
    unsigned char buffer[4096]; int length = recv(fd, buffer, sizeof(buffer), MSG_DONTWAIT);
    if (length <= 0) return 0;
    for (struct nlmsghdr *header = (struct nlmsghdr *)buffer; NLMSG_OK(header, (size_t)length); header = NLMSG_NEXT(header, length)) {
        if (header->nlmsg_type != type || header->nlmsg_len < NLMSG_LENGTH(sizeof(struct ifaddrmsg))) continue;
        struct ifaddrmsg *body = NLMSG_DATA(header);
        if (body->ifa_family != AF_INET6 || body->ifa_index != index) continue;
        int remaining = IFA_PAYLOAD(header);
        for (struct rtattr *attr = IFA_RTA(body); RTA_OK(attr, remaining); attr = RTA_NEXT(attr, remaining))
            if (attr->rta_type == IFA_ADDRESS && RTA_PAYLOAD(attr) == sizeof(*wanted) && !memcmp(RTA_DATA(attr), wanted, sizeof(*wanted))) return 1;
    }
    return 0;
}

static int route_event(int fd, int type, const struct in6_addr *wanted)
{
    for (int packet = 0; packet < 8; packet++) {
        struct pollfd ready = {.fd = fd, .events = POLLIN};
        if (poll(&ready, 1, 2000) != 1 || !(ready.revents & POLLIN)) return 0;
        unsigned char buffer[4096]; int length = recv(fd, buffer, sizeof(buffer), MSG_DONTWAIT);
        if (length <= 0) return 0;
        for (struct nlmsghdr *header = (struct nlmsghdr *)buffer; NLMSG_OK(header, (size_t)length); header = NLMSG_NEXT(header, length)) {
            if (header->nlmsg_type != type || header->nlmsg_len < NLMSG_LENGTH(sizeof(struct rtmsg))) continue;
            struct rtmsg *body = NLMSG_DATA(header);
            if (body->rtm_family != AF_INET6 || body->rtm_dst_len != 128) continue;
            int remaining = RTM_PAYLOAD(header);
            for (struct rtattr *attr = RTM_RTA(body); RTA_OK(attr, remaining); attr = RTA_NEXT(attr, remaining))
                if (attr->rta_type == RTA_DST && RTA_PAYLOAD(attr) == sizeof(*wanted) && !memcmp(RTA_DATA(attr), wanted, sizeof(*wanted))) return 1;
        }
    }
    return 0;
}

int main(void)
{
    unsigned index = if_nametoindex("lo"); CHECK(index != 0);
    int fd = rtnl_open(0), observer = rtnl_open(RTMGRP_IPV6_IFADDR), routes = rtnl_open(RTMGRP_IPV6_ROUTE);
    CHECK(fd >= 0 && observer >= 0 && routes >= 0);
    struct timeval timeout = {.tv_sec = 2};
    CHECK(setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof(timeout)) == 0);
    struct in6_addr address, expiring, scoped;
    CHECK(inet_pton(AF_INET6, "fd37:35::4", &address) == 1);
    CHECK(inet_pton(AF_INET6, "fd37:35::5", &expiring) == 1);
    CHECK(inet_pton(AF_INET6, "fe80::1234", &scoped) == 1);
    cleanup_index = index;
    cleanup_addresses[0] = address; cleanup_addresses[1] = scoped; cleanup_addresses[2] = expiring;
    CHECK(atexit(cleanup) == 0);
    CHECK(add_owned(fd, index, 2, 3, 2) == -EINVAL);
    CHECK(add_owned(fd, index, 0, 120, 240) == 0);
    CHECK(event(observer, RTM_NEWADDR, index, &address));
    CHECK(route_event(routes, RTM_NEWROUTE, &address));
    CHECK(change(fd, RTM_NEWADDR, index, &address, 120, 240) == -EEXIST);
    CHECK(present(fd, index, &address) == 1);
    int loopback = socket(AF_INET6, SOCK_DGRAM, 0); CHECK(loopback >= 0);
    struct sockaddr_in6 original = {.sin6_family = AF_INET6, .sin6_addr = IN6ADDR_LOOPBACK_INIT};
    CHECK(bind(loopback, (struct sockaddr *)&original, sizeof(original)) == 0);
    CHECK(close(loopback) == 0);
    int receiver = socket(AF_INET6, SOCK_DGRAM, 0), sender = socket(AF_INET6, SOCK_DGRAM, 0);
    CHECK(receiver >= 0 && sender >= 0);
    struct sockaddr_in6 target = {.sin6_family = AF_INET6, .sin6_addr = address};
    CHECK(bind(receiver, (struct sockaddr *)&target, sizeof(target)) == 0);
    socklen_t length = sizeof(target); CHECK(getsockname(receiver, (struct sockaddr *)&target, &length) == 0);
    CHECK(sendto(sender, "a", 1, 0, (struct sockaddr *)&target, sizeof(target)) == 1);
    struct pollfd ready = {.fd = receiver, .events = POLLIN}; CHECK(poll(&ready, 1, 2000) == 1 && (ready.revents & POLLIN));
    char byte = 0; CHECK(recv(receiver, &byte, 1, MSG_DONTWAIT) == 1 && byte == 'a');
    CHECK(close(sender) == 0 && close(receiver) == 0);
    CHECK(change(fd, RTM_DELADDR, index, &address, 0, 0) == 0);
    CHECK(cannot_bind(&address));
    CHECK(event(observer, RTM_DELADDR, index, &address));
    CHECK(route_event(routes, RTM_DELROUTE, &address));
    CHECK(present(fd, index, &address) == 0);
    cleanup_needed[0] = 0;
    CHECK(add_owned(fd, index, 1, 120, 240) == 0);
    CHECK(event(observer, RTM_NEWADDR, index, &scoped));
    receiver = socket(AF_INET6, SOCK_DGRAM, 0); sender = socket(AF_INET6, SOCK_DGRAM, 0);
    CHECK(receiver >= 0 && sender >= 0);
    target = (struct sockaddr_in6){.sin6_family = AF_INET6, .sin6_addr = scoped, .sin6_scope_id = index};
    CHECK(bind(receiver, (struct sockaddr *)&target, sizeof(target)) == 0);
    length = sizeof(target); CHECK(getsockname(receiver, (struct sockaddr *)&target, &length) == 0 && target.sin6_scope_id == index);
    CHECK(connect(sender, (struct sockaddr *)&target, sizeof(target)) == 0);
    struct sockaddr_in6 peer = {0}; length = sizeof(peer);
    CHECK(getpeername(sender, (struct sockaddr *)&peer, &length) == 0 && peer.sin6_scope_id == index);
    CHECK(send(sender, "s", 1, 0) == 1);
    ready = (struct pollfd){.fd = receiver, .events = POLLIN}; CHECK(poll(&ready, 1, 2000) == 1 && (ready.revents & POLLIN));
    length = sizeof(peer); CHECK(recvfrom(receiver, &byte, 1, MSG_DONTWAIT, (struct sockaddr *)&peer, &length) == 1 && byte == 's' && peer.sin6_scope_id == index);
    CHECK(close(sender) == 0 && close(receiver) == 0);
    CHECK(change(fd, RTM_DELADDR, index, &scoped, 0, 0) == 0);
    CHECK(event(observer, RTM_DELADDR, index, &scoped));
    CHECK(present(fd, index, &scoped) == 0);
    cleanup_needed[1] = 0;
    CHECK(add_owned(fd, index, 2, 1, 2) == 0);
    CHECK(event(observer, RTM_NEWADDR, index, &expiring));
    CHECK(present(fd, index, &expiring) == 1);
    int deprecated = 0;
    for (int attempt = 0; attempt < 60; attempt++) {
        int found = present(fd, index, &expiring); CHECK(found >= 0);
        if (found == 2 && !deprecated) {
            deprecated = 1;
            int source = socket(AF_INET6, SOCK_DGRAM, 0); CHECK(source >= 0);
            struct sockaddr_in6 destination = {.sin6_family = AF_INET6, .sin6_addr = expiring, .sin6_port = htons(7)};
            CHECK(connect(source, (struct sockaddr *)&destination, sizeof(destination)) == 0);
            struct sockaddr_in6 local = {0}; length = sizeof(local);
            CHECK(getsockname(source, (struct sockaddr *)&local, &length) == 0 && !memcmp(&local.sin6_addr, &expiring, sizeof(expiring)));
            CHECK(close(source) == 0);
        }
        if (!found) {
            cleanup_needed[2] = 0;
            CHECK(deprecated && cannot_bind(&expiring));
            int source = socket(AF_INET6, SOCK_DGRAM, 0); CHECK(source >= 0);
            struct sockaddr_in6 destination = {.sin6_family = AF_INET6, .sin6_addr = expiring, .sin6_port = htons(7)};
            errno = 0;
            int connected = connect(source, (struct sockaddr *)&destination, sizeof(destination));
            int connect_error = errno;
            if (connected == 0) {
                struct sockaddr_in6 local = {0}; length = sizeof(local);
                CHECK(getsockname(source, (struct sockaddr *)&local, &length) == 0 && memcmp(&local.sin6_addr, &expiring, sizeof(expiring)));
                char selected[INET6_ADDRSTRLEN];
                CHECK(inet_ntop(AF_INET6, &local.sin6_addr, selected, sizeof(selected)) != NULL);
                fprintf(stderr, "IPV6_EXPIRED_CONNECT result=%d errno=%d source=%s\n", connected, connect_error, selected);
            } else {
                fprintf(stderr, "IPV6_EXPIRED_CONNECT result=%d errno=%d source=none\n", connected, connect_error);
                CHECK(connect_error == ENETUNREACH);
            }
            CHECK(close(source) == 0);
            CHECK(close(routes) == 0 && close(observer) == 0 && close(fd) == 0);
            return 0;
        }
        struct timespec delay = {.tv_nsec = 100000000}; nanosleep(&delay, NULL);
    }
    fprintf(stderr, "IPv6 address did not expire\n");
    return 1;
}
