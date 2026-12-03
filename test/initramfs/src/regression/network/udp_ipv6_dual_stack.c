// SPDX-License-Identifier: MPL-2.0
#include <arpa/inet.h>
#include <errno.h>
#include <poll.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

#define CHECK(condition) do { if (!(condition)) { fprintf(stderr, "line %d: %s: errno=%d\n", __LINE__, #condition, errno); return 1; } } while (0)

int main(void)
{
    int v6 = socket(AF_INET6, SOCK_DGRAM, 0);
    CHECK(v6 >= 0);
    int only = -1;
    socklen_t length = sizeof(only);
    CHECK(getsockopt(v6, IPPROTO_IPV6, IPV6_V6ONLY, &only, &length) == 0 && only == 0);
    struct sockaddr_in6 any = {.sin6_family = AF_INET6, .sin6_addr = IN6ADDR_ANY_INIT};
    CHECK(bind(v6, (struct sockaddr *)&any, sizeof(any)) == 0);
    length = sizeof(any);
    CHECK(getsockname(v6, (struct sockaddr *)&any, &length) == 0 && any.sin6_port != 0);
    int v4 = socket(AF_INET, SOCK_DGRAM, 0);
    CHECK(v4 >= 0);
    struct sockaddr_in conflict = {.sin_family = AF_INET, .sin_port = any.sin6_port, .sin_addr.s_addr = htonl(INADDR_ANY)};
    errno = 0;
    CHECK(bind(v4, (struct sockaddr *)&conflict, sizeof(conflict)) == -1 && errno == EADDRINUSE);
    struct sockaddr_in destination = {.sin_family = AF_INET, .sin_port = any.sin6_port, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    CHECK(sendto(v4, "4", 1, 0, (struct sockaddr *)&destination, sizeof(destination)) == 1);
    struct pollfd ready = {.fd = v6, .events = POLLIN};
    CHECK(poll(&ready, 1, 2000) == 1 && (ready.revents & POLLIN));
    struct sockaddr_in6 peer = {0};
    length = sizeof(peer);
    char data = 0;
    CHECK(recvfrom(v6, &data, 1, MSG_DONTWAIT, (struct sockaddr *)&peer, &length) == 1 && data == '4');
    CHECK(length == sizeof(peer) && peer.sin6_family == AF_INET6 && IN6_IS_ADDR_V4MAPPED(&peer.sin6_addr));
    CHECK(close(v4) == 0 && close(v6) == 0);

    v6 = socket(AF_INET6, SOCK_DGRAM, 0);
    CHECK(v6 >= 0);
    only = 1;
    CHECK(setsockopt(v6, IPPROTO_IPV6, IPV6_V6ONLY, &only, sizeof(only)) == 0);
    any = (struct sockaddr_in6){.sin6_family = AF_INET6, .sin6_addr = IN6ADDR_ANY_INIT};
    CHECK(bind(v6, (struct sockaddr *)&any, sizeof(any)) == 0);
    length = sizeof(any);
    CHECK(getsockname(v6, (struct sockaddr *)&any, &length) == 0);
    v4 = socket(AF_INET, SOCK_DGRAM, 0);
    CHECK(v4 >= 0);
    conflict.sin_port = any.sin6_port;
    CHECK(bind(v4, (struct sockaddr *)&conflict, sizeof(conflict)) == 0);
    struct sockaddr_in6 loop = {.sin6_family = AF_INET6, .sin6_port = any.sin6_port, .sin6_addr = IN6ADDR_LOOPBACK_INIT};
    int client = socket(AF_INET6, SOCK_DGRAM, 0);
    CHECK(client >= 0 && sendto(client, "6", 1, 0, (struct sockaddr *)&loop, sizeof(loop)) == 1);
    ready = (struct pollfd){.fd = v6, .events = POLLIN};
    CHECK(poll(&ready, 1, 2000) == 1 && (ready.revents & POLLIN));
    length = sizeof(peer);
    CHECK(recvfrom(v6, &data, 1, MSG_DONTWAIT, (struct sockaddr *)&peer, &length) == 1 && data == '6');
    CHECK(peer.sin6_family == AF_INET6 && IN6_IS_ADDR_LOOPBACK(&peer.sin6_addr));
    CHECK(close(client) == 0 && close(v4) == 0 && close(v6) == 0);

    int receiver = socket(AF_INET, SOCK_DGRAM, 0);
    CHECK(receiver >= 0);
    destination = (struct sockaddr_in){.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    CHECK(bind(receiver, (struct sockaddr *)&destination, sizeof(destination)) == 0);
    length = sizeof(destination);
    CHECK(getsockname(receiver, (struct sockaddr *)&destination, &length) == 0);
    v6 = socket(AF_INET6, SOCK_DGRAM, 0);
    CHECK(v6 >= 0);
    CHECK(sendto(v6, "s", 1, 0, (struct sockaddr *)&destination, sizeof(destination)) == 1);
    ready = (struct pollfd){.fd = receiver, .events = POLLIN};
    CHECK(poll(&ready, 1, 2000) == 1 && (ready.revents & POLLIN));
    CHECK(recv(receiver, &data, 1, MSG_DONTWAIT) == 1 && data == 's');
    struct sockaddr_in6 first = {.sin6_family = AF_INET6, .sin6_port = htons(7), .sin6_addr = IN6ADDR_LOOPBACK_INIT};
    CHECK(connect(v6, (struct sockaddr *)&first, sizeof(first)) == 0);
    CHECK(connect(v6, (struct sockaddr *)&destination, sizeof(destination)) == 0);
    length = sizeof(peer);
    CHECK(getpeername(v6, (struct sockaddr *)&peer, &length) == 0 && IN6_IS_ADDR_V4MAPPED(&peer.sin6_addr));
    CHECK(send(v6, "c", 1, 0) == 1);
    ready.revents = 0;
    CHECK(poll(&ready, 1, 2000) == 1 && (ready.revents & POLLIN));
    CHECK(recv(receiver, &data, 1, MSG_DONTWAIT) == 1 && data == 'c');
    CHECK(close(receiver) == 0 && close(v6) == 0);

    v6 = socket(AF_INET6, SOCK_DGRAM, 0);
    CHECK(v6 >= 0);
    struct sockaddr_in6 scoped = {.sin6_family = AF_INET6, .sin6_port = htons(7)};
    CHECK(inet_pton(AF_INET6, "fe80::1", &scoped.sin6_addr) == 1);
    errno = 0;
    CHECK(connect(v6, (struct sockaddr *)&scoped, sizeof(scoped)) == -1 && errno == EINVAL);
    scoped.sin6_scope_id = 99999;
    errno = 0;
    CHECK(connect(v6, (struct sockaddr *)&scoped, sizeof(scoped)) == -1 && errno == ENETUNREACH);
    CHECK(close(v6) == 0);
    v6 = socket(AF_INET6, SOCK_DGRAM, 0);
    CHECK(v6 >= 0);
    errno = 0;
    CHECK(bind(v6, (struct sockaddr *)&scoped, sizeof(scoped)) == -1 && errno == ENODEV);
    CHECK(close(v6) == 0);

    v6 = socket(AF_INET6, SOCK_DGRAM, 0);
    CHECK(v6 >= 0);
    loop = (struct sockaddr_in6){.sin6_family = AF_INET6, .sin6_addr = IN6ADDR_LOOPBACK_INIT};
    CHECK(bind(v6, (struct sockaddr *)&loop, sizeof(loop)) == 0);
    only = 0; length = sizeof(only);
    CHECK(getsockopt(v6, IPPROTO_IPV6, IPV6_V6ONLY, &only, &length) == 0 && only == 1);
    errno = 0;
    CHECK(connect(v6, (struct sockaddr *)&destination, sizeof(destination)) == -1 && errno == EAFNOSUPPORT);
    CHECK(close(v6) == 0);

    v6 = socket(AF_INET6, SOCK_DGRAM, 0);
    CHECK(v6 >= 0);
    only = 1;
    CHECK(setsockopt(v6, IPPROTO_IPV6, IPV6_V6ONLY, &only, sizeof(only)) == 0);
    struct sockaddr_in6 mapped = {.sin6_family = AF_INET6, .sin6_port = htons(7)};
    CHECK(inet_pton(AF_INET6, "::ffff:127.0.0.1", &mapped.sin6_addr) == 1);
    errno = 0;
    CHECK(bind(v6, (struct sockaddr *)&mapped, sizeof(mapped)) == -1 && errno == EINVAL);
    errno = 0;
    CHECK(connect(v6, (struct sockaddr *)&mapped, sizeof(mapped)) == -1 && errno == ENETUNREACH);
    CHECK(close(v6) == 0);
    return 0;
}
