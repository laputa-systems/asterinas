// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include "netconfig.h"

#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/if_addr.h>
#include <linux/if_ether.h>
#include <linux/neighbour.h>
#include <linux/netlink.h>
#include <linux/rtnetlink.h>
#include <net/if.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

#define TIMEOUT_MS 2000
#define BUFFER_SIZE 16384
#define TEST_SEQUENCE 635

struct request {
    struct nlmsghdr header;
    unsigned char body[512];
};
struct netconfig_case {
    const char *id;
    const char *names[15];
    void (*run)(long *);
};

static int netlink_open(unsigned groups) {
    int fd = socket(AF_NETLINK, SOCK_RAW, NETLINK_ROUTE);
    if (fd < 0) return -1;
    struct sockaddr_nl address = {.nl_family = AF_NETLINK, .nl_groups = groups};
    if (bind(fd, (struct sockaddr *)&address, sizeof(address))) { close(fd); return -1; }
    return fd;
}

static void init_request(struct request *request, unsigned short type, unsigned short flags,
                         const void *body, size_t length) {
    memset(request, 0, sizeof(*request));
    request->header.nlmsg_len = NLMSG_LENGTH(length);
    request->header.nlmsg_type = type;
    request->header.nlmsg_flags = NLM_F_REQUEST | flags;
    request->header.nlmsg_seq = TEST_SEQUENCE;
    memcpy(NLMSG_DATA(&request->header), body, length);
}

static void add_attribute(struct request *request, unsigned short type, const void *data, size_t length) {
    size_t offset = NLMSG_ALIGN(request->header.nlmsg_len);
    struct rtattr *attribute = (struct rtattr *)((char *)request + offset);
    attribute->rta_type = type;
    attribute->rta_len = RTA_LENGTH(length);
    memcpy(RTA_DATA(attribute), data, length);
    request->header.nlmsg_len = offset + RTA_ALIGN(attribute->rta_len);
}

static int send_request(int fd, struct request *request) {
    struct sockaddr_nl kernel = {.nl_family = AF_NETLINK};
    return sendto(fd, request, request->header.nlmsg_len, 0,
                  (struct sockaddr *)&kernel, sizeof(kernel)) == (ssize_t)request->header.nlmsg_len ? 0 : -1;
}

static int receive_packet(int fd, void *buffer, size_t size) {
    struct pollfd pollfd = {.fd = fd, .events = POLLIN};
    if (poll(&pollfd, 1, TIMEOUT_MS) != 1 || !(pollfd.revents & POLLIN)) return -1;
    return (int)recv(fd, buffer, size, MSG_DONTWAIT);
}

static int request_ack(int fd, struct request *request) {
    if (send_request(fd, request)) return -9999;
    unsigned char buffer[BUFFER_SIZE];
    int length = receive_packet(fd, buffer, sizeof(buffer));
    if (length < 0) return -9999;
    for (struct nlmsghdr *header = (struct nlmsghdr *)buffer; NLMSG_OK(header, length); header = NLMSG_NEXT(header, length)) {
        if (header->nlmsg_seq == TEST_SEQUENCE && header->nlmsg_type == NLMSG_ERROR &&
            header->nlmsg_len >= NLMSG_LENGTH(sizeof(struct nlmsgerr)))
            return ((struct nlmsgerr *)NLMSG_DATA(header))->error;
    }
    return -9999;
}

typedef bool (*match_fn)(struct nlmsghdr *, const void *);
static int dump_find(int fd, unsigned short type, unsigned char family, match_fn match, const void *wanted) {
    struct rtgenmsg body = {.rtgen_family = family};
    struct request request;
    init_request(&request, type, NLM_F_DUMP, &body, sizeof(body));
    if (send_request(fd, &request)) return -1;
    bool found = false, done = false;
    for (int packet = 0; packet < 32 && !done; packet++) {
        unsigned char buffer[BUFFER_SIZE];
        int length = receive_packet(fd, buffer, sizeof(buffer));
        if (length < 0) return -1;
        for (struct nlmsghdr *header = (struct nlmsghdr *)buffer; NLMSG_OK(header, length); header = NLMSG_NEXT(header, length)) {
            if (header->nlmsg_seq != TEST_SEQUENCE) continue;
            if (header->nlmsg_flags & NLM_F_DUMP_INTR) return -1;
            if (header->nlmsg_type == NLMSG_DONE) {
                size_t payload = NLMSG_PAYLOAD(header, 0);
                if (payload) {
                    int status;
                    if (payload < sizeof(status)) return -1;
                    memcpy(&status, NLMSG_DATA(header), sizeof(status));
                    if (status != 0) return -1;
                }
                done = true;
                break;
            }
            if (header->nlmsg_type == NLMSG_ERROR) return -1;
            if (match(header, wanted)) found = true;
        }
    }
    return done ? (int)found : -1;
}

struct fixture_interface { unsigned index; char name[IFNAMSIZ]; };

static bool match_fixture_interface(struct nlmsghdr *header, const void *argument) {
    struct fixture_interface *fixture = (struct fixture_interface *)argument;
    const unsigned char expected_mac[] = {0x52, 0x54, 0, 0x6c, 0x06, 0x01};
    if (header->nlmsg_type != RTM_NEWLINK || header->nlmsg_len < NLMSG_LENGTH(sizeof(struct ifinfomsg))) return false;
    struct ifinfomsg *link = NLMSG_DATA(header);
    bool mac_matches = false, name_found = false;
    char name[IFNAMSIZ] = {0};
    int length = IFLA_PAYLOAD(header);
    for (struct rtattr *attr = IFLA_RTA(link); RTA_OK(attr, length); attr = RTA_NEXT(attr, length)) {
        if (attr->rta_type == IFLA_ADDRESS && RTA_PAYLOAD(attr) == sizeof(expected_mac) && !memcmp(RTA_DATA(attr), expected_mac, sizeof(expected_mac))) mac_matches = true;
        if (attr->rta_type == IFLA_IFNAME && RTA_PAYLOAD(attr) > 0 && RTA_PAYLOAD(attr) <= sizeof(name) &&
            ((const char *)RTA_DATA(attr))[RTA_PAYLOAD(attr) - 1] == 0) {
            memcpy(name, RTA_DATA(attr), RTA_PAYLOAD(attr));
            name_found = true;
        }
    }
    if (!mac_matches || !name_found || link->ifi_index <= 0) return false;
    fixture->index = (unsigned)link->ifi_index;
    memcpy(fixture->name, name, sizeof(name));
    return true;
}

static bool fixture_interface(struct fixture_interface *fixture) {
    memset(fixture, 0, sizeof(*fixture));
    int fd = netlink_open(0);
    if (fd < 0) { fprintf(stderr, "netconfig: open link dump: %d\n", errno); return false; }
    int found = dump_find(fd, RTM_GETLINK, AF_UNSPEC, match_fixture_interface, fixture);
    close(fd);
    if (found != 1) fprintf(stderr, "netconfig: fixture MAC link dump result: %d\n", found);
    return found == 1;
}

static bool match_link(struct nlmsghdr *header, const void *wanted) {
    if (header->nlmsg_type != RTM_NEWLINK || header->nlmsg_len < NLMSG_LENGTH(sizeof(struct ifinfomsg))) return false;
    return ((struct ifinfomsg *)NLMSG_DATA(header))->ifi_index == *(const int *)wanted;
}

static void link_dump(long *values) {
    int loopback = (int)if_nametoindex("lo");
    values[0] = loopback > 0;
    int fd = netlink_open(0);
    if (fd < 0) return;
    values[1] = dump_find(fd, RTM_GETLINK, AF_UNSPEC, match_link, &loopback) == 1;
    close(fd);
}

struct loopback_state {
    int fd;
    short flags;
};

static bool loopback_up(struct loopback_state *state) {
    state->fd = socket(AF_INET, SOCK_DGRAM, 0);
    if (state->fd < 0) return false;
    struct ifreq request = {0};
    memcpy(request.ifr_name, "lo", sizeof("lo"));
    if (ioctl(state->fd, SIOCGIFFLAGS, &request)) { close(state->fd); state->fd = -1; return false; }
    state->flags = request.ifr_flags;
    request.ifr_flags |= IFF_UP;
    if (ioctl(state->fd, SIOCSIFFLAGS, &request)) { close(state->fd); state->fd = -1; return false; }
    return true;
}

static bool loopback_restore(struct loopback_state *state) {
    struct ifreq request = {0};
    memcpy(request.ifr_name, "lo", sizeof("lo"));
    request.ifr_flags = state->flags;
    int result = ioctl(state->fd, SIOCSIFFLAGS, &request);
    int closed = close(state->fd);
    return result == 0 && closed == 0;
}

static void dual_stack(long *values) {
    struct loopback_state loopback;
    if (!loopback_up(&loopback)) return;
    int server = socket(AF_INET6, SOCK_DGRAM, 0);
    int client = socket(AF_INET, SOCK_DGRAM, 0);
    if (server < 0 || client < 0) goto cleanup;
    int only = 0;
    values[0] = setsockopt(server, IPPROTO_IPV6, IPV6_V6ONLY, &only, sizeof(only)) == 0;
    struct sockaddr_in6 address = {.sin6_family = AF_INET6, .sin6_addr = IN6ADDR_ANY_INIT};
    if (bind(server, (struct sockaddr *)&address, sizeof(address))) goto cleanup;
    socklen_t length = sizeof(address);
    if (getsockname(server, (struct sockaddr *)&address, &length)) goto cleanup;
    struct sockaddr_in target = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK), .sin_port = address.sin6_port};
    values[1] = sendto(client, "v", 1, 0, (struct sockaddr *)&target, sizeof(target)) == 1;
    struct pollfd ready = {.fd = server, .events = POLLIN};
    if (poll(&ready, 1, TIMEOUT_MS) == 1 && (ready.revents & POLLIN)) {
        char byte = 0;
        struct sockaddr_in6 peer = {0}; socklen_t peer_length = sizeof(peer);
        values[2] = recvfrom(server, &byte, 1, MSG_DONTWAIT, (struct sockaddr *)&peer, &peer_length) == 1 && byte == 'v';
        values[3] = peer.sin6_family == AF_INET6 && IN6_IS_ADDR_V4MAPPED(&peer.sin6_addr);
    }
cleanup:
    if (server >= 0) close(server);
    if (client >= 0) close(client);
    if (!loopback_restore(&loopback)) values[3] = 0;
}

struct address_match { unsigned index; int family; unsigned char bytes[16]; size_t length; bool lifetime; };
static bool match_address(struct nlmsghdr *header, const void *argument) {
    const struct address_match *wanted = argument;
    if (header->nlmsg_type != RTM_NEWADDR || header->nlmsg_len < NLMSG_LENGTH(sizeof(struct ifaddrmsg))) return false;
    struct ifaddrmsg *address = NLMSG_DATA(header);
    if (address->ifa_index != wanted->index || address->ifa_family != wanted->family) return false;
    int length = IFA_PAYLOAD(header); bool found = false, lifetime = !wanted->lifetime;
    for (struct rtattr *attr = IFA_RTA(address); RTA_OK(attr, length); attr = RTA_NEXT(attr, length)) {
        if (attr->rta_type == IFA_ADDRESS && RTA_PAYLOAD(attr) == wanted->length && !memcmp(RTA_DATA(attr), wanted->bytes, wanted->length)) found = true;
        if (attr->rta_type == IFA_CACHEINFO && RTA_PAYLOAD(attr) >= sizeof(struct ifa_cacheinfo)) {
            struct ifa_cacheinfo info; memcpy(&info, RTA_DATA(attr), sizeof(info));
            if (info.ifa_prefered <= 120 && info.ifa_prefered > 0 && info.ifa_valid <= 240 && info.ifa_valid > 0) lifetime = true;
        }
    }
    return found && lifetime;
}

static bool address_notification(int fd, const struct address_match *wanted) {
    unsigned char buffer[BUFFER_SIZE];
    int length = receive_packet(fd, buffer, sizeof(buffer));
    if (length < 0) return false;
    for (struct nlmsghdr *header = (struct nlmsghdr *)buffer; NLMSG_OK(header, length); header = NLMSG_NEXT(header, length))
        if (match_address(header, wanted)) return true;
    return false;
}

static void address_case(long *values) {
    int fd = netlink_open(0), observer = netlink_open(RTMGRP_IPV4_IFADDR | RTMGRP_IPV6_IFADDR);
    unsigned index = if_nametoindex("lo");
    if (fd < 0 || observer < 0 || !index) goto cleanup;
    struct address_match addresses[2] = {{.index = index, .family = AF_INET, .length = 4}, {.index = index, .family = AF_INET6, .length = 16, .lifetime = true}};
    if (inet_pton(AF_INET, "198.18.37.4", addresses[0].bytes) != 1 || inet_pton(AF_INET6, "fd37:35::4", addresses[1].bytes) != 1) goto cleanup;
    for (int i = 0; i < 2; i++) {
        struct ifaddrmsg body = {.ifa_family = addresses[i].family, .ifa_prefixlen = i ? 128 : 32, .ifa_index = index};
        struct request request;
        init_request(&request, RTM_NEWADDR, NLM_F_ACK | NLM_F_CREATE | NLM_F_EXCL, &body, sizeof(body));
        add_attribute(&request, IFA_LOCAL, addresses[i].bytes, addresses[i].length);
        add_attribute(&request, IFA_ADDRESS, addresses[i].bytes, addresses[i].length);
        if (i) {
            struct ifa_cacheinfo info = {.ifa_prefered = 120, .ifa_valid = 240};
            add_attribute(&request, IFA_CACHEINFO, &info, sizeof(info));
        }
        int ack = request_ack(fd, &request);
        values[i * 3] = ack == 0;
        if (ack) continue;
        struct address_match event = addresses[i];
        event.lifetime = false;
        values[i * 3 + 1] = address_notification(observer, &event);
        values[i * 3 + 2] = dump_find(fd, RTM_GETADDR, addresses[i].family, match_address, &addresses[i]) == 1;
        init_request(&request, RTM_DELADDR, NLM_F_ACK, &body, sizeof(body));
        add_attribute(&request, IFA_LOCAL, addresses[i].bytes, addresses[i].length);
        add_attribute(&request, IFA_ADDRESS, addresses[i].bytes, addresses[i].length);
        if (request_ack(fd, &request)) values[6] = -1;
        unsigned char discarded[BUFFER_SIZE];
        receive_packet(observer, discarded, sizeof(discarded));
    }
    if (!values[6]) values[6] = 1;
cleanup:
    if (fd >= 0) close(fd);
    if (observer >= 0) close(observer);
}

static bool match_route(struct nlmsghdr *header, const void *argument) {
    const uint32_t *destination = argument;
    if (header->nlmsg_type != RTM_NEWROUTE || header->nlmsg_len < NLMSG_LENGTH(sizeof(struct rtmsg))) return false;
    struct rtmsg *route = NLMSG_DATA(header);
    if (route->rtm_family != AF_INET || route->rtm_dst_len != 24 || route->rtm_table != RT_TABLE_MAIN) return false;
    int length = RTM_PAYLOAD(header);
    for (struct rtattr *attr = RTM_RTA(route); RTA_OK(attr, length); attr = RTA_NEXT(attr, length))
        if (attr->rta_type == RTA_DST && RTA_PAYLOAD(attr) == sizeof(*destination) && !memcmp(RTA_DATA(attr), destination, sizeof(*destination))) return true;
    return false;
}

static void route_case(long *values) {
    struct loopback_state loopback;
    if (!loopback_up(&loopback)) return;
    int fd = netlink_open(0);
    unsigned index = if_nametoindex("lo");
    if (fd < 0 || !index) goto cleanup;
    struct in_addr destination;
    if (inet_pton(AF_INET, "198.18.35.0", &destination) != 1) goto cleanup;
    struct rtmsg body = {.rtm_family = AF_INET, .rtm_dst_len = 24, .rtm_table = RT_TABLE_MAIN,
                         .rtm_protocol = RTPROT_STATIC, .rtm_scope = RT_SCOPE_LINK, .rtm_type = RTN_UNICAST};
    struct request request;
    init_request(&request, RTM_NEWROUTE, NLM_F_ACK | NLM_F_CREATE | NLM_F_EXCL, &body, sizeof(body));
    add_attribute(&request, RTA_DST, &destination, sizeof(destination));
    add_attribute(&request, RTA_OIF, &index, sizeof(index));
    int ack = request_ack(fd, &request);
    values[0] = ack == 0;
    if (ack) goto cleanup;
    values[1] = dump_find(fd, RTM_GETROUTE, AF_INET, match_route, &destination) == 1;
    init_request(&request, RTM_DELROUTE, NLM_F_ACK, &body, sizeof(body));
    add_attribute(&request, RTA_DST, &destination, sizeof(destination));
    add_attribute(&request, RTA_OIF, &index, sizeof(index));
    values[2] = request_ack(fd, &request) == 0;
    values[3] = dump_find(fd, RTM_GETROUTE, AF_INET, match_route, &destination) == 0;
cleanup:
    if (fd >= 0) close(fd);
    if (!loopback_restore(&loopback)) values[3] = 0;
}

struct neighbor_match { unsigned index; struct in_addr address; const unsigned char *mac; };
struct neighbor_dump { const struct neighbor_match *entry; unsigned *records; };
static bool match_neighbor(struct nlmsghdr *header, const void *argument) {
    const struct neighbor_dump *dump = argument;
    const struct neighbor_match *wanted = dump->entry;
    if (header->nlmsg_type != RTM_NEWNEIGH || header->nlmsg_len < NLMSG_LENGTH(sizeof(struct ndmsg))) return false;
    struct ndmsg *neighbor = NLMSG_DATA(header);
    if (neighbor->ndm_family != AF_INET || neighbor->ndm_ifindex != (int)wanted->index) return false;
    int length = NLMSG_PAYLOAD(header, sizeof(*neighbor));
    bool address = false, mac = false;
    for (struct rtattr *attr = (struct rtattr *)((char *)neighbor + NLMSG_ALIGN(sizeof(*neighbor))); RTA_OK(attr, length); attr = RTA_NEXT(attr, length)) {
        if (attr->rta_type == NDA_DST && RTA_PAYLOAD(attr) == sizeof(wanted->address) && !memcmp(RTA_DATA(attr), &wanted->address, sizeof(wanted->address))) address = true;
        if (wanted->mac && attr->rta_type == NDA_LLADDR && RTA_PAYLOAD(attr) == ETH_ALEN && !memcmp(RTA_DATA(attr), wanted->mac, ETH_ALEN)) mac = true;
    }
    if (!address) return false;
    ++*dump->records;
    return !wanted->mac || (mac && neighbor->ndm_state == NUD_PERMANENT);
}

static bool neighbor_dump_matches(int fd, const struct neighbor_match *entry) {
    unsigned records = 0;
    const struct neighbor_dump dump = {.entry = entry, .records = &records};
    int found = dump_find(fd, RTM_GETNEIGH, AF_INET, match_neighbor, &dump);
    if (entry->mac) return found == 1 && records == 1;
    return found == 0 && records == 0;
}

static int change_neighbor(int fd, unsigned short type, unsigned short flags, const struct neighbor_match *entry) {
    struct ndmsg body = {.ndm_family = AF_INET, .ndm_ifindex = (int)entry->index, .ndm_state = NUD_PERMANENT};
    struct request request;
    init_request(&request, type, NLM_F_ACK | flags, &body, sizeof(body));
    add_attribute(&request, NDA_DST, &entry->address, sizeof(entry->address));
    if (entry->mac) add_attribute(&request, NDA_LLADDR, entry->mac, ETH_ALEN);
    return request_ack(fd, &request);
}

static void neighbor_case(long *values) {
    int fd = netlink_open(0);
    struct fixture_interface fixture;
    if (fd < 0 || !fixture_interface(&fixture)) goto cleanup;
    const unsigned char initial_mac[] = {2, 0, 0, 0, 35, 4};
    const unsigned char replacement_mac[] = {2, 0, 0, 0, 35, 5};
    struct neighbor_match entry = {.index = fixture.index, .mac = initial_mac};
    if (inet_pton(AF_INET, "198.18.35.4", &entry.address) != 1) goto cleanup;
    values[0] = change_neighbor(fd, RTM_NEWNEIGH, NLM_F_CREATE | NLM_F_EXCL, &entry) == 0;
    if (!values[0]) goto cleanup;
    values[1] = neighbor_dump_matches(fd, &entry);
    entry.mac = replacement_mac;
    values[2] = change_neighbor(fd, RTM_NEWNEIGH, NLM_F_CREATE | NLM_F_EXCL, &entry) == -EEXIST;
    entry.mac = initial_mac;
    values[3] = neighbor_dump_matches(fd, &entry);
    entry.mac = replacement_mac;
    values[4] = change_neighbor(fd, RTM_NEWNEIGH, NLM_F_REPLACE, &entry) == 0;
    values[5] = neighbor_dump_matches(fd, &entry);
    entry.mac = NULL;
    values[6] = change_neighbor(fd, RTM_DELNEIGH, 0, &entry) == 0;
    values[7] = neighbor_dump_matches(fd, &entry);
    if (!values[6] || !values[7]) goto cleanup;
    entry.mac = initial_mac;
    int missing = change_neighbor(fd, RTM_NEWNEIGH, NLM_F_REPLACE, &entry);
    entry.mac = NULL;
    values[8] = missing == -ENOENT && neighbor_dump_matches(fd, &entry);
    entry.mac = initial_mac;
    values[9] = change_neighbor(fd, RTM_NEWNEIGH, NLM_F_CREATE, &entry) == 0 &&
                neighbor_dump_matches(fd, &entry);
    entry.mac = replacement_mac;
    int create_existing = change_neighbor(fd, RTM_NEWNEIGH, NLM_F_CREATE, &entry);
    entry.mac = initial_mac;
    values[10] = create_existing == 0 && neighbor_dump_matches(fd, &entry);
    entry.mac = NULL;
    values[11] = change_neighbor(fd, RTM_DELNEIGH, 0, &entry) == 0 && neighbor_dump_matches(fd, &entry);
    if (!values[11]) goto cleanup;
    entry.mac = initial_mac;
    values[12] = change_neighbor(fd, RTM_NEWNEIGH, NLM_F_CREATE | NLM_F_REPLACE, &entry) == 0 &&
                 neighbor_dump_matches(fd, &entry);
    entry.mac = replacement_mac;
    values[13] = change_neighbor(fd, RTM_NEWNEIGH, NLM_F_CREATE | NLM_F_REPLACE, &entry) == 0 &&
                 neighbor_dump_matches(fd, &entry);
    entry.mac = NULL;
    values[14] = change_neighbor(fd, RTM_DELNEIGH, 0, &entry) == 0 && neighbor_dump_matches(fd, &entry);
cleanup:
    if (fd >= 0) close(fd);
}

static void mtu_case(long *values) {
    struct fixture_interface fixture;
    if (!fixture_interface(&fixture)) return;
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    if (fd < 0) return;
    struct ifreq request = {0};
    memcpy(request.ifr_name, fixture.name, sizeof(request.ifr_name));
    if (ioctl(fd, SIOCGIFMTU, &request)) { close(fd); return; }
    int original = request.ifr_mtu;
    request.ifr_mtu = 1400;
    values[0] = ioctl(fd, SIOCSIFMTU, &request) == 0;
    if (values[0]) {
        request.ifr_mtu = 0;
        values[1] = ioctl(fd, SIOCGIFMTU, &request) == 0 && request.ifr_mtu == 1400;
        request.ifr_mtu = original;
        values[2] = ioctl(fd, SIOCSIFMTU, &request) == 0;
        request.ifr_mtu = 0;
        values[3] = ioctl(fd, SIOCGIFMTU, &request) == 0 && request.ifr_mtu == original;
    }
    close(fd);
}

static bool match_autoconfigured_address(struct nlmsghdr *header, const void *argument) {
    unsigned index = *(const unsigned *)argument;
    if (header->nlmsg_type != RTM_NEWADDR || header->nlmsg_len < NLMSG_LENGTH(sizeof(struct ifaddrmsg))) return false;
    struct ifaddrmsg *address = NLMSG_DATA(header);
    if (address->ifa_family != AF_INET6 || address->ifa_index != index || address->ifa_prefixlen != 64 ||
        (address->ifa_flags & (IFA_F_TENTATIVE | IFA_F_DADFAILED))) return false;
    const unsigned char prefix[8] = {0xfe, 0xc0, 0, 0, 0, 0, 0, 0};
    bool matches = false, lifetime = false;
    int length = IFA_PAYLOAD(header);
    for (struct rtattr *attr = IFA_RTA(address); RTA_OK(attr, length); attr = RTA_NEXT(attr, length)) {
        if (attr->rta_type == IFA_ADDRESS && RTA_PAYLOAD(attr) == 16 && !memcmp(RTA_DATA(attr), prefix, sizeof(prefix))) matches = true;
        if (attr->rta_type == IFA_CACHEINFO && RTA_PAYLOAD(attr) >= sizeof(struct ifa_cacheinfo)) {
            struct ifa_cacheinfo info; memcpy(&info, RTA_DATA(attr), sizeof(info));
            lifetime = info.ifa_prefered > 0 && info.ifa_valid >= info.ifa_prefered;
        }
    }
    return matches && lifetime;
}

static bool match_ra_route(struct nlmsghdr *header, const void *argument) {
    unsigned index = *(const unsigned *)argument;
    if (header->nlmsg_type != RTM_NEWROUTE || header->nlmsg_len < NLMSG_LENGTH(sizeof(struct rtmsg))) return false;
    struct rtmsg *route = NLMSG_DATA(header);
    if (route->rtm_family != AF_INET6 || route->rtm_dst_len != 0 || route->rtm_protocol != RTPROT_RA) return false;
    int length = RTM_PAYLOAD(header);
    for (struct rtattr *attr = RTM_RTA(route); RTA_OK(attr, length); attr = RTA_NEXT(attr, length)) {
        unsigned output = 0;
        if (attr->rta_type == RTA_OIF && RTA_PAYLOAD(attr) == sizeof(output)) {
            memcpy(&output, RTA_DATA(attr), sizeof(output));
            if (output == index) return true;
        }
    }
    return false;
}

static void discovery_case(long *values) {
    int control = socket(AF_INET, SOCK_DGRAM, 0), fd = netlink_open(0);
    struct fixture_interface fixture;
    if (control < 0 || fd < 0 || !fixture_interface(&fixture)) goto cleanup;
    unsigned index = fixture.index;
    struct ifreq request = {0};
    memcpy(request.ifr_name, fixture.name, sizeof(request.ifr_name));
    if (ioctl(control, SIOCGIFFLAGS, &request)) goto cleanup;
    short original = request.ifr_flags;
    request.ifr_flags |= IFF_UP;
    values[0] = ioctl(control, SIOCSIFFLAGS, &request) == 0;
    if (values[0]) {
        for (int i = 0; i < 80 && (!values[1] || !values[2]); i++) {
            if (!values[1]) values[1] = dump_find(fd, RTM_GETADDR, AF_INET6, match_autoconfigured_address, &index) == 1;
            if (!values[2]) values[2] = dump_find(fd, RTM_GETROUTE, AF_INET6, match_ra_route, &index) == 1;
            if (!values[1] || !values[2]) {
                struct timespec interval = {.tv_nsec = 100000000};
                nanosleep(&interval, NULL);
            }
        }
    }
    request.ifr_flags = original;
    values[3] = ioctl(control, SIOCSIFFLAGS, &request) == 0;
cleanup:
    if (control >= 0) close(control);
    if (fd >= 0) close(fd);
}

static const struct netconfig_case cases[] = {
    {"netconfig.link-dump", {"loopback-index", "multipart-link-dump"}, link_dump},
    {"netconfig.dual-stack", {"disable-v6only", "ipv4-send", "ipv6-receive", "mapped-peer"}, dual_stack},
    {"netconfig.addresses", {"ipv4-add-ack", "ipv4-notification", "ipv4-dump", "ipv6-add-ack", "ipv6-notification", "ipv6-dump-lifetimes", "delete-acks"}, address_case},
    {"netconfig.routes", {"add-ack", "route-dump", "delete-ack", "route-absent"}, route_case},
    {"netconfig.neighbors", {"add-ack", "neighbor-dump", "exclusive-conflict", "original-mac-preserved", "replace-ack", "replacement-dump", "delete-ack", "neighbor-absent",
                            "change-missing", "create-missing", "create-preserves-existing", "delete-created",
                            "upsert-missing", "upsert-existing", "delete-upserted"}, neighbor_case},
    {"netconfig.discovery", {"interface-up", "autoconfigured-address", "router-advertised-default", "restore-interface"}, discovery_case},
    {"netconfig.mtu", {"set-mtu", "read-mtu", "restore-mtu", "read-restored-mtu"}, mtu_case},
};

static const struct netconfig_case *find_case(const char *id) {
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++)
        if (!strcmp(id, cases[i].id)) return &cases[i];
    return NULL;
}

bool netconfig_is_case(const char *case_id) { return find_case(case_id) != NULL; }

struct probe_result netconfig_run(const char *case_id, probe_emit_fn emit, void *context) {
    struct probe_result result = {0, PROBE_OK};
    const struct netconfig_case *test = find_case(case_id);
    if (!test) { result.error = PROBE_UNKNOWN_CASE; return result; }
    long values[sizeof(test->names) / sizeof(test->names[0])] = {0};
    test->run(values);
    for (size_t i = 0; i < sizeof(values) / sizeof(values[0]) && test->names[i]; i++) {
        struct probe_observation observation = {.name = test->names[i], .value = values[i], .passed = values[i] == 1};
        emit(context, &observation);
        result.emitted++;
    }
    return result;
}
