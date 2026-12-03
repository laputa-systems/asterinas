// SPDX-License-Identifier: MPL-2.0
#define main link_mtu_control_main
#include "link_mtu.c"
#undef main
#include <netinet/ip.h>

static unsigned address_index;
static struct in_addr address_value;
static int address_owned;

static int change_address(int fd, int type)
{
    unsigned char payload[128] = {0};
    struct ifaddrmsg *body = (struct ifaddrmsg *)payload;
    body->ifa_family = AF_INET;
    body->ifa_prefixlen = 24;
    body->ifa_index = address_index;
    size_t length = NLMSG_ALIGN(sizeof(*body));
    length = rtnl_put(payload, length, IFA_LOCAL, &address_value, sizeof(address_value));
    length = rtnl_put(payload, length, IFA_ADDRESS, &address_value, sizeof(address_value));
    sequence++;
    unsigned flags = NLM_F_REQUEST | NLM_F_ACK;
    if (type == RTM_NEWADDR) flags |= NLM_F_CREATE | NLM_F_EXCL;
    if (rtnl_send(fd, type, flags, sequence, payload, length) ||
        rtnl_receive(fd, &reply, sequence) || !reply.saw_error) return -9999;
    return reply.error;
}

static int address_present(int fd)
{
    struct ifaddrmsg body = {.ifa_family = AF_INET};
    sequence++;
    if (rtnl_send(fd, RTM_GETADDR, NLM_F_REQUEST | NLM_F_DUMP, sequence, &body, sizeof(body)) ||
        rtnl_receive(fd, &reply, sequence) || !reply.saw_done) return -1;
    for (struct nlmsghdr *header = rtnl_first(&reply); header; header = rtnl_next(&reply, header)) {
        if (header->nlmsg_type != RTM_NEWADDR || header->nlmsg_len < NLMSG_LENGTH(sizeof(struct ifaddrmsg))) continue;
        struct ifaddrmsg *address = NLMSG_DATA(header);
        if (address->ifa_family != AF_INET || address->ifa_index != address_index) continue;
        size_t length = IFA_PAYLOAD(header);
        struct rtattr *attr = rtnl_find(IFA_RTA(address), length, IFA_LOCAL);
        if (attr && RTA_PAYLOAD(attr) == sizeof(address_value) &&
            !memcmp(RTA_DATA(attr), &address_value, sizeof(address_value))) return 1;
    }
    return 0;
}

static void restore_address(void)
{
    if (!address_owned) return;
    int fd = rtnl_open(0);
    if (fd < 0) {
        fprintf(stderr, "failed to open address cleanup socket: errno=%d\n", errno);
        return;
    }
    struct timeval timeout = {.tv_sec = 2};
    if (setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof(timeout)) ||
        change_address(fd, RTM_DELADDR))
        fprintf(stderr, "failed to remove fixture address: errno=%d\n", errno);
    close(fd);
}

int main(void)
{
    CHECK(select_fixture());
    address_index = if_nametoindex(device_name);
    CHECK(address_index && inet_pton(AF_INET, "198.18.35.2", &address_value) == 1);
    CHECK(ioctl_mtu(SIOCGIFMTU, &original_mtu) == 0 && original_mtu > 1478);
    CHECK(flags_ioctl(SIOCGIFFLAGS, &original_flags) == 0);
    CHECK(atexit(restore) == 0 && atexit(restore_address) == 0);
    short flags = original_flags | IFF_UP;
    restore_flags = !(original_flags & IFF_UP);
    CHECK(flags_ioctl(SIOCSIFFLAGS, &flags) == 0);
    int netlink = rtnl_open(0);
    CHECK(netlink >= 0);
    struct timeval timeout = {.tv_sec = 2};
    CHECK(setsockopt(netlink, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof(timeout)) == 0);
    CHECK(address_present(netlink) == 0);
    address_owned = 1;
    int add_result = change_address(netlink, RTM_NEWADDR);
    if (add_result != 0 && add_result != -9999) address_owned = 0;
    if (add_result == -9999)
        fprintf(stderr, "fixture address add ACK unavailable; cleanup assumes isolated guest ownership\n");
    CHECK(add_result == 0);
    int udp = socket(AF_INET, SOCK_DGRAM, 0);
    CHECK(udp >= 0);
    struct sockaddr_in local = {.sin_family = AF_INET, .sin_port = htons(43001), .sin_addr = address_value};
    CHECK(bind(udp, (struct sockaddr *)&local, sizeof(local)) == 0);
    int mode = IP_PMTUDISC_DONT;
    CHECK(setsockopt(udp, IPPROTO_IP, IP_MTU_DISCOVER, &mode, sizeof(mode)) == 0);
    struct sockaddr_in remote = {.sin_family = AF_INET, .sin_port = htons(43002)};
    CHECK(inet_pton(AF_INET, "198.18.35.3", &remote.sin_addr) == 1);
    int arp_socket = socket(AF_PACKET, SOCK_RAW, htons(ETH_P_ALL));
    CHECK(arp_socket >= 0);
    struct sockaddr_ll arp_binding = {.sll_family = AF_PACKET, .sll_ifindex = (int)address_index, .sll_protocol = htons(ETH_P_ALL)};
    CHECK(bind(arp_socket, (struct sockaddr *)&arp_binding, sizeof(arp_binding)) == 0);
    char payload[1450];
    memset(payload, 'M', sizeof(payload));
    CHECK(sendto(udp, payload, sizeof(payload), 0, (struct sockaddr *)&remote, sizeof(remote)) == sizeof(payload));
    struct pollfd arp_ready = {.fd = arp_socket, .events = POLLIN};
    int arp_seen = 0;
    for (int attempt = 0; attempt < 8 && !arp_seen; attempt++) {
        CHECK(poll(&arp_ready, 1, 2000) == 1 && (arp_ready.revents & POLLIN));
        unsigned char arp_frame[128];
        int length = recv(arp_socket, arp_frame, sizeof(arp_frame), 0);
        CHECK(length >= 0);
        if (length >= 42 && arp_frame[12] == 0x08 && arp_frame[13] == 0x06 &&
            !memcmp(arp_frame + 38, &remote.sin_addr, sizeof(remote.sin_addr))) arp_seen = 1;
    }
    CHECK(arp_seen && close(arp_socket) == 0);
    restore_needed = 1;
    int mtu = 1400;
    CHECK(ioctl_mtu(SIOCSIFMTU, &mtu) == 0);
    int packet = socket(AF_PACKET, SOCK_RAW, htons(ETH_P_ALL));
    CHECK(packet >= 0);
    struct sockaddr_ll destination = {.sll_family = AF_PACKET, .sll_ifindex = (int)address_index, .sll_protocol = htons(0x88b5), .sll_halen = ETH_ALEN};
    memset(destination.sll_addr, 0xff, ETH_ALEN);
    unsigned char marker[60] = {0};
    memset(marker, 0xff, 6);
    marker[12] = 0x88; marker[13] = 0xb5;
    memcpy(marker + 14, "mtu-changed", 11);
    CHECK(sendto(packet, marker, sizeof(marker), 0, (struct sockaddr *)&destination, sizeof(destination)) == sizeof(marker));
    struct pollfd ready = {.fd = udp, .events = POLLIN};
    CHECK(poll(&ready, 1, 5000) == 1 && (ready.revents & POLLIN));
    char response[16];
    CHECK(recv(udp, response, sizeof(response), 0) == 6 && !memcmp(response, "mtu-ok", 6));
    mode = IP_PMTUDISC_DO;
    CHECK(setsockopt(udp, IPPROTO_IP, IP_MTU_DISCOVER, &mode, sizeof(mode)) == 0);
    errno = 0;
    CHECK(sendto(udp, payload, sizeof(payload), 0, (struct sockaddr *)&remote, sizeof(remote)) == -1 && errno == EMSGSIZE);
    CHECK(close(packet) == 0 && close(udp) == 0);
    CHECK(change_address(netlink, RTM_DELADDR) == 0);
    CHECK(address_present(netlink) == 0);
    address_owned = 0;
    CHECK(close(netlink) == 0);
    CHECK(ioctl_mtu(SIOCSIFMTU, &original_mtu) == 0);
    restore_needed = 0;
    if (restore_flags) {
        CHECK(flags_ioctl(SIOCSIFFLAGS, &original_flags) == 0);
        restore_flags = 0;
    }
    return 0;
}
