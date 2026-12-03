// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <poll.h>
#include <stdlib.h>
#include <time.h>

#include "fixtures/isolated_nic.h"

int main(void)
{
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
    restore_flags = 1;
    CHECK(set_flags(original_flags | IFF_UP) == 0);

    int socket_fd = socket(AF_INET6, SOCK_DGRAM, 0);
    CHECK(socket_fd >= 0);
    struct sockaddr_in6 local = {.sin6_family = AF_INET6, .sin6_port = htons(38123), .sin6_scope_id = index};
    CHECK(inet_pton(AF_INET6, "fe80::5054:ff:fe6c:601", &local.sin6_addr) == 1);
    struct timespec pause = {.tv_nsec = 100000000};
    int bound = 0;
    for (int attempt = 0; attempt < 100; attempt++) {
        if (bind(socket_fd, (struct sockaddr *)&local, sizeof(local)) == 0) { bound = 1; break; }
        CHECK(errno == EADDRNOTAVAIL);
        nanosleep(&pause, NULL);
    }
    CHECK(bound);
    struct sockaddr_in6 remote = {.sin6_family = AF_INET6, .sin6_port = htons(38124), .sin6_scope_id = index};
    CHECK(inet_pton(AF_INET6, "fe80::2", &remote.sin6_addr) == 1);
    static const char request_payload[] = "asterinas-ipv6-ethernet";
    CHECK(sendto(socket_fd, request_payload, sizeof(request_payload), 0,
                 (struct sockaddr *)&remote, sizeof(remote)) == sizeof(request_payload));
    struct pollfd ready = {.fd = socket_fd, .events = POLLIN};
    CHECK(poll(&ready, 1, 10000) == 1 && (ready.revents & POLLIN));
    char reply[128];
    struct sockaddr_in6 source = {0};
    socklen_t source_len = sizeof(source);
    CHECK(recvfrom(socket_fd, reply, sizeof(reply), 0, (struct sockaddr *)&source, &source_len) == sizeof(request_payload));
    CHECK(!memcmp(reply, request_payload, sizeof(request_payload)));
    CHECK(source.sin6_family == AF_INET6 && source.sin6_port == remote.sin6_port);
    CHECK(!memcmp(&source.sin6_addr, &remote.sin6_addr, sizeof(source.sin6_addr)));
    CHECK(source.sin6_scope_id == index);
    CHECK(close(socket_fd) == 0);
    CHECK(set_flags(original_flags) == 0);
    restore_flags = 0;
    CHECK(close(control) == 0);
    return 0;
}
