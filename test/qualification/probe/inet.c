// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include "inet.h"

#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <net/if.h>
#include <netinet/in.h>
#include <netinet/ip.h>
#include <netinet/ip_icmp.h>
#include <poll.h>
#include <stdbool.h>
#include <stdint.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

#include <linux/errqueue.h>

#define MAX_RESULTS 32
#define IO_TIMEOUT_MS 2000
#define BACKPRESSURE_CHUNK 1024
#define BACKPRESSURE_MAX_WRITES 128

struct inet_outcome { uint32_t observed; long value[MAX_RESULTS]; enum probe_error error; bool cleanup_failed; };
struct inet_case { const char *id; const char *names[MAX_RESULTS]; const long expected[MAX_RESULTS]; size_t count; void (*run)(struct inet_outcome *); };
struct tcp_pair { int client; int server; };

static void record(struct inet_outcome *out, size_t index, long value) {
    out->observed |= (uint32_t)1 << index;
    out->value[index] = value;
}

static void close_socket(struct inet_outcome *out, int fd) {
    if (fd >= 0 && close(fd)) out->cleanup_failed = true;
}

static void timeouts(struct inet_outcome *out, int fd) {
    struct timeval timeout = {.tv_sec = IO_TIMEOUT_MS / 1000, .tv_usec = (IO_TIMEOUT_MS % 1000) * 1000};
    if (setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof(timeout)) ||
        setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &timeout, sizeof(timeout))) out->error = PROBE_SETUP_FAILED;
}

static bool ensure_loopback_up(struct inet_outcome *out) {
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    if (fd < 0) { out->error = PROBE_SETUP_FAILED; return false; }
    struct ifreq request = {0};
    memcpy(request.ifr_name, "lo", 3);
    if (ioctl(fd, SIOCGIFFLAGS, &request)) {
        out->error = PROBE_SETUP_FAILED;
        close_socket(out, fd);
        return false;
    }
    if (!(request.ifr_flags & IFF_LOOPBACK)) {
        out->error = PROBE_SETUP_FAILED;
        close_socket(out, fd);
        return false;
    }
    if (!(request.ifr_flags & IFF_UP)) {
        request.ifr_flags |= IFF_UP;
        if (ioctl(fd, SIOCSIFFLAGS, &request)) {
            out->error = PROBE_SETUP_FAILED;
            close_socket(out, fd);
            return false;
        }
    }
    close_socket(out, fd);
    return !out->cleanup_failed;
}

static bool tcp_pair_open(struct inet_outcome *out, struct tcp_pair *pair, int receive_buffer) {
    pair->client = -1; pair->server = -1;
    if (!ensure_loopback_up(out)) return false;
    int listener = socket(AF_INET, SOCK_STREAM, 0);
    if (listener < 0) { out->error = PROBE_SETUP_FAILED; return false; }
    if (receive_buffer != 0) {
        errno = 0;
        int result = setsockopt(listener, SOL_SOCKET, SO_RCVBUF, &receive_buffer, sizeof(receive_buffer));
        record(out, 17, result);
        record(out, 18, errno);
    }
    struct sockaddr_in address = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    if (bind(listener, (struct sockaddr *)&address, sizeof(address)) || listen(listener, 1)) {
        out->error = PROBE_SETUP_FAILED; close_socket(out, listener); return false;
    }
    socklen_t address_length = sizeof(address);
    if (getsockname(listener, (struct sockaddr *)&address, &address_length)) {
        out->error = PROBE_SETUP_FAILED; close_socket(out, listener); return false;
    }
    pair->client = socket(AF_INET, SOCK_STREAM, 0);
    if (pair->client < 0) { out->error = PROBE_SETUP_FAILED; close_socket(out, listener); return false; }
    timeouts(out, pair->client);
    if (out->error != PROBE_OK) { close_socket(out, pair->client); close_socket(out, listener); return false; }
    errno = 0;
    int connected = connect(pair->client, (struct sockaddr *)&address, sizeof(address));
    int connect_error = errno;
    record(out, 0, connected);
    record(out, 1, connect_error);
    if (connected) { close_socket(out, pair->client); close_socket(out, listener); pair->client = -1; return false; }
    struct pollfd ready = {.fd = listener, .events = POLLIN};
    int ready_result = poll(&ready, 1, IO_TIMEOUT_MS);
    if (ready_result != 1 || !(ready.revents & POLLIN)) {
        out->error = PROBE_WORKER_FAILED;
        close_socket(out, pair->client); close_socket(out, listener); pair->client = -1; return false;
    }
    pair->server = accept(listener, NULL, NULL);
    if (pair->server < 0) {
        out->error = PROBE_SETUP_FAILED;
        close_socket(out, pair->client); close_socket(out, listener); pair->client = -1; return false;
    }
    timeouts(out, pair->server);
    close_socket(out, listener);
    if (out->error != PROBE_OK) {
        close_socket(out, pair->client); close_socket(out, pair->server);
        pair->client = pair->server = -1; return false;
    }
    return true;
}

static void tcp_pair_close(struct inet_outcome *out, struct tcp_pair *pair) {
    close_socket(out, pair->client); close_socket(out, pair->server);
    pair->client = pair->server = -1;
}

static ssize_t receive_exact(int fd, unsigned char *buffer, size_t length) {
    size_t received = 0;
    while (received < length) {
        ssize_t result = recv(fd, buffer + received, length - received, 0);
        if (result <= 0) return received ? (ssize_t)received : result;
        received += (size_t)result;
    }
    return (ssize_t)received;
}

static void tcp_half_close(struct inet_outcome *out) {
    struct tcp_pair pair;
    if (!tcp_pair_open(out, &pair, 0)) return;
    errno = 0;
    ssize_t result = send(pair.client, "ping", 4, MSG_NOSIGNAL);
    record(out, 2, result); record(out, 3, errno);
    errno = 0;
    int shutdown_result = shutdown(pair.client, SHUT_WR);
    record(out, 4, shutdown_result); record(out, 5, errno);
    unsigned char input[4] = {0};
    errno = 0;
    ssize_t received = receive_exact(pair.server, input, sizeof(input));
    record(out, 6, received); record(out, 7, errno);
    for (size_t i = 0; i < sizeof(input); i++) record(out, 8 + i, input[i]);
    unsigned char extra = 0;
    errno = 0;
    ssize_t eof = recv(pair.server, &extra, 1, 0);
    record(out, 12, eof); record(out, 13, errno);
    errno = 0;
    ssize_t replied = send(pair.server, "pong", 4, MSG_NOSIGNAL);
    record(out, 14, replied); record(out, 15, errno);
    errno = 0;
    shutdown_result = shutdown(pair.server, SHUT_WR);
    record(out, 16, shutdown_result); record(out, 17, errno);
    unsigned char reply[4] = {0};
    errno = 0;
    received = receive_exact(pair.client, reply, sizeof(reply));
    record(out, 18, received); record(out, 19, errno);
    for (size_t i = 0; i < sizeof(reply); i++) record(out, 20 + i, reply[i]);
    errno = 0;
    eof = recv(pair.client, &extra, 1, 0);
    record(out, 24, eof); record(out, 25, errno);
    tcp_pair_close(out, &pair);
}

static void tcp_reset(struct inet_outcome *out) {
    struct tcp_pair pair;
    if (!tcp_pair_open(out, &pair, 0)) return;
    struct linger abortive = {.l_onoff = 1, .l_linger = 0};
    errno = 0;
    int linger_result = setsockopt(pair.server, SOL_SOCKET, SO_LINGER, &abortive, sizeof(abortive));
    record(out, 2, linger_result); record(out, 3, errno);
    errno = 0;
    int close_result = close(pair.server);
    int close_error = errno;
    pair.server = -1;
    record(out, 4, close_result); record(out, 5, close_error);
    unsigned char byte = 0;
    errno = 0;
    ssize_t received = recv(pair.client, &byte, 1, 0);
    record(out, 6, received); record(out, 7, errno);
    tcp_pair_close(out, &pair);
}

static void tcp_backpressure(struct inet_outcome *out) {
    struct tcp_pair pair;
    if (!tcp_pair_open(out, &pair, 4096)) return;
    int inherited = 0;
    socklen_t inherited_length = sizeof(inherited);
    errno = 0;
    int inherited_result = getsockopt(pair.server, SOL_SOCKET, SO_RCVBUF, &inherited, &inherited_length);
    record(out, 19, inherited_result);
    record(out, 20, errno);
    record(out, 21, inherited);
    int requested = 4096;
    errno = 0;
    int set_result = setsockopt(pair.client, SOL_SOCKET, SO_SNDBUF, &requested, sizeof(requested));
    record(out, 2, set_result); record(out, 3, errno);
    int actual = 0; socklen_t actual_length = sizeof(actual);
    errno = 0;
    int get_result = getsockopt(pair.client, SOL_SOCKET, SO_SNDBUF, &actual, &actual_length);
    record(out, 4, get_result); record(out, 5, errno); record(out, 6, actual);
    int flags = fcntl(pair.client, F_GETFL);
    if (flags < 0 || fcntl(pair.client, F_SETFL, flags | O_NONBLOCK)) {
        out->error = PROBE_SETUP_FAILED; tcp_pair_close(out, &pair); return;
    }
    unsigned char chunk[BACKPRESSURE_CHUNK]; memset(chunk, 'b', sizeof(chunk));
    size_t total = 0; ssize_t last = 0; int last_error = 0;
    bool blocked = false;
    for (int i = 0; i < BACKPRESSURE_MAX_WRITES; i++) {
        errno = 0;
        last = send(pair.client, chunk, sizeof(chunk), MSG_NOSIGNAL);
        last_error = errno;
        if (last > 0) { total += (size_t)last; continue; }
        if (last < 0 && last_error == EINTR) { i--; continue; }
        blocked = last < 0 && (last_error == EAGAIN || last_error == EWOULDBLOCK);
        break;
    }
    record(out, 7, last); record(out, 8, last_error); record(out, 9, blocked); record(out, 10, total > 0);
    int server_flags = fcntl(pair.server, F_GETFL);
    if (server_flags < 0 || fcntl(pair.server, F_SETFL, server_flags | O_NONBLOCK)) {
        out->error = PROBE_SETUP_FAILED; tcp_pair_close(out, &pair); return;
    }
    size_t drained = 0;
    bool payload_valid = true;
    for (int i = 0; i < BACKPRESSURE_MAX_WRITES * 4; i++) {
        ssize_t count = recv(pair.server, chunk, sizeof(chunk), 0);
        if (count > 0) {
            for (ssize_t j = 0; j < count; j++)
                if (chunk[j] != 'b') payload_valid = false;
            drained += (size_t)count;
            if (drained >= total) break;
            continue;
        }
        if (count < 0 && errno == EINTR) { i--; continue; }
        if (count < 0 && (errno == EAGAIN || errno == EWOULDBLOCK) && drained < total) {
            struct pollfd ready = {.fd = pair.server, .events = POLLIN};
            if (poll(&ready, 1, IO_TIMEOUT_MS) == 1 && (ready.revents & POLLIN)) continue;
            break;
        }
        break;
    }
    record(out, 11, drained == total);
    record(out, 22, payload_valid && drained > 0);
    struct pollfd writer = {.fd = pair.client, .events = POLLOUT};
    errno = 0;
    int ready = poll(&writer, 1, IO_TIMEOUT_MS);
    record(out, 23, ready);
    record(out, 24, errno);
    record(out, 25, (writer.revents & POLLOUT) != 0);
    if (fcntl(pair.server, F_SETFL, server_flags & ~O_NONBLOCK)) {
        out->error = PROBE_SETUP_FAILED; tcp_pair_close(out, &pair); return;
    }
    errno = 0;
    ssize_t recovery_send = send(pair.client, "x", 1, MSG_NOSIGNAL);
    record(out, 12, recovery_send); record(out, 13, errno);
    unsigned char recovered = 0;
    errno = 0;
    ssize_t recovery_read = recv(pair.server, &recovered, 1, 0);
    record(out, 14, recovery_read); record(out, 15, errno); record(out, 16, recovered);
    tcp_pair_close(out, &pair);
}

static int udp_bound(struct inet_outcome *out, struct sockaddr_in *address) {
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    if (fd < 0) { out->error = PROBE_SETUP_FAILED; return -1; }
    *address = (struct sockaddr_in){.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    if (bind(fd, (struct sockaddr *)address, sizeof(*address))) {
        out->error = PROBE_SETUP_FAILED; close_socket(out, fd); return -1;
    }
    socklen_t length = sizeof(*address);
    if (getsockname(fd, (struct sockaddr *)address, &length)) {
        out->error = PROBE_SETUP_FAILED; close_socket(out, fd); return -1;
    }
    timeouts(out, fd);
    if (out->error != PROBE_OK) { close_socket(out, fd); return -1; }
    return fd;
}

static void udp_trunc(struct inet_outcome *out) {
    if (!ensure_loopback_up(out)) return;
    struct sockaddr_in destination;
    int receiver = udp_bound(out, &destination);
    if (receiver < 0) return;
    int sender = socket(AF_INET, SOCK_DGRAM, 0);
    if (sender < 0) { out->error = PROBE_SETUP_FAILED; close_socket(out, receiver); return; }
    errno = 0;
    ssize_t sent = sendto(sender, "abcdefghij", 10, 0, (struct sockaddr *)&destination, sizeof(destination));
    record(out, 0, sent); record(out, 1, errno);
    char bytes[4] = {0}; struct iovec vector = {.iov_base = bytes, .iov_len = sizeof(bytes)};
    struct msghdr message = {.msg_iov = &vector, .msg_iovlen = 1};
    errno = 0;
    ssize_t received = recvmsg(receiver, &message, MSG_TRUNC);
    record(out, 2, received); record(out, 3, errno); record(out, 4, !!(message.msg_flags & MSG_TRUNC));
    for (size_t i = 0; i < sizeof(bytes); i++) record(out, 5 + i, (unsigned char)bytes[i]);
    close_socket(out, sender); close_socket(out, receiver);
}

static void udp_error_queue(struct inet_outcome *out) {
    if (!ensure_loopback_up(out)) return;
    struct sockaddr_in closed_address;
    int closed = udp_bound(out, &closed_address);
    if (closed < 0) return;
    close_socket(out, closed);
    int sender = socket(AF_INET, SOCK_DGRAM, 0);
    if (sender < 0) { out->error = PROBE_SETUP_FAILED; return; }
    int enabled = 1;
    errno = 0;
    int option_result = setsockopt(sender, IPPROTO_IP, IP_RECVERR, &enabled, sizeof(enabled));
    record(out, 0, option_result); record(out, 1, errno);
    if (option_result) { close_socket(out, sender); return; }
    errno = 0;
    ssize_t sent = sendto(sender, "e", 1, 0, (struct sockaddr *)&closed_address, sizeof(closed_address));
    record(out, 2, sent); record(out, 3, errno);
    struct pollfd ready = {.fd = sender, .events = POLLERR};
    errno = 0;
    int polled = poll(&ready, 1, IO_TIMEOUT_MS);
    record(out, 4, polled); record(out, 5, errno);
    if (polled <= 0 || !(ready.revents & POLLERR)) { close_socket(out, sender); return; }
    char payload[8], control[CMSG_SPACE(sizeof(struct sock_extended_err)) + CMSG_SPACE(sizeof(struct sockaddr_in))];
    struct iovec vector = {.iov_base = payload, .iov_len = sizeof(payload)};
    struct msghdr message = {.msg_iov = &vector, .msg_iovlen = 1, .msg_control = control, .msg_controllen = sizeof(control)};
    errno = 0;
    ssize_t received = recvmsg(sender, &message, MSG_ERRQUEUE | MSG_DONTWAIT);
    record(out, 6, received); record(out, 7, errno);
    bool found = false;
    for (struct cmsghdr *header = CMSG_FIRSTHDR(&message); header; header = CMSG_NXTHDR(&message, header)) {
        if (header->cmsg_level == IPPROTO_IP && header->cmsg_type == IP_RECVERR &&
            header->cmsg_len >= CMSG_LEN(sizeof(struct sock_extended_err))) {
            const struct sock_extended_err *error = (const struct sock_extended_err *)(const void *)CMSG_DATA(header);
            record(out, 9, error->ee_errno); record(out, 10, error->ee_origin);
            record(out, 11, error->ee_type); record(out, 12, error->ee_code);
            found = true; break;
        }
    }
    record(out, 8, found);
    close_socket(out, sender);
}

static void udp_recvmmsg(struct inet_outcome *out) {
    if (!ensure_loopback_up(out)) return;
    struct sockaddr_in destination;
    int receiver = udp_bound(out, &destination);
    if (receiver < 0) return;
    int sender = socket(AF_INET, SOCK_DGRAM, 0);
    if (sender < 0) { out->error = PROBE_SETUP_FAILED; close_socket(out, receiver); return; }
    errno = 0;
    ssize_t sent_one = sendto(sender, "alpha", 5, 0, (struct sockaddr *)&destination, sizeof(destination));
    record(out, 0, sent_one); record(out, 1, errno);
    errno = 0;
    ssize_t sent_two = sendto(sender, "bravo", 5, 0, (struct sockaddr *)&destination, sizeof(destination));
    record(out, 2, sent_two); record(out, 3, errno);
    char first[8] = {0}, second[8] = {0};
    struct iovec vectors[2] = {{.iov_base = first, .iov_len = sizeof(first)}, {.iov_base = second, .iov_len = sizeof(second)}};
    struct mmsghdr messages[2] = {0};
    for (size_t i = 0; i < 2; i++) { messages[i].msg_hdr.msg_iov = &vectors[i]; messages[i].msg_hdr.msg_iovlen = 1; }
    struct timespec timeout = {.tv_sec = 2};
    errno = 0;
    int received = recvmmsg(receiver, messages, 2, 0, &timeout);
    record(out, 4, received); record(out, 5, errno);
    record(out, 6, messages[0].msg_len);
    record(out, 7, messages[1].msg_len);
    record(out, 8, first[0]);
    record(out, 9, first[4]);
    record(out, 10, second[0]);
    record(out, 11, second[4]);
    close_socket(out, sender); close_socket(out, receiver);
}

static bool configure_ethernet(struct inet_outcome *out) {
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    if (fd < 0) {
        out->error = PROBE_SETUP_FAILED;
        return false;
    }

    struct ifreq request = {0};
    memcpy(request.ifr_name, "eth0", sizeof("eth0"));
    errno = 0;
    int result = ioctl(fd, SIOCGIFFLAGS, &request);
    int error = errno;
    record(out, 0, result);
    record(out, 1, error);
    if (result < 0) {
        out->error = PROBE_SETUP_FAILED;
        close_socket(out, fd);
        return false;
    }

    request.ifr_flags |= IFF_UP;
    errno = 0;
    result = ioctl(fd, SIOCSIFFLAGS, &request);
    error = errno;
    record(out, 2, result);
    record(out, 3, error);
    if (result < 0) {
        out->error = PROBE_SETUP_FAILED;
        close_socket(out, fd);
        return false;
    }

    memset(&request, 0, sizeof(request));
    memcpy(request.ifr_name, "eth0", sizeof("eth0"));
    struct sockaddr_in *address = (struct sockaddr_in *)&request.ifr_addr;
    address->sin_family = AF_INET;
    if (inet_pton(AF_INET, "10.0.2.15", &address->sin_addr) != 1) {
        out->error = PROBE_SETUP_FAILED;
        close_socket(out, fd);
        return false;
    }
    errno = 0;
    result = ioctl(fd, SIOCSIFADDR, &request);
    error = errno;
    record(out, 4, result);
    record(out, 5, error);
    if (result < 0) {
        out->error = PROBE_SETUP_FAILED;
        close_socket(out, fd);
        return false;
    }

    memset(&request, 0, sizeof(request));
    memcpy(request.ifr_name, "eth0", sizeof("eth0"));
    struct sockaddr_in *netmask = (struct sockaddr_in *)&request.ifr_netmask;
    netmask->sin_family = AF_INET;
    if (inet_pton(AF_INET, "255.255.255.0", &netmask->sin_addr) != 1) {
        out->error = PROBE_SETUP_FAILED;
        close_socket(out, fd);
        return false;
    }
    errno = 0;
    result = ioctl(fd, SIOCSIFNETMASK, &request);
    error = errno;
    record(out, 6, result);
    record(out, 7, error);
    if (result < 0) out->error = PROBE_SETUP_FAILED;
    close_socket(out, fd);
    return result == 0 && out->error == PROBE_OK && !out->cleanup_failed;
}

static void tcp_retransmission(struct inet_outcome *out) {
    static const unsigned char payload[] = "ping";
    if (!configure_ethernet(out)) return;

    errno = 0;
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    int socket_error = errno;
    record(out, 8, fd);
    record(out, 9, socket_error);
    if (fd < 0) {
        out->error = PROBE_SETUP_FAILED;
        return;
    }
    timeouts(out, fd);
    if (out->error != PROBE_OK) {
        errno = 0;
        int close_result = close(fd);
        int close_error = errno;
        record(out, 19, close_result);
        record(out, 20, close_error);
        return;
    }

    struct sockaddr_in destination = {
        .sin_family = AF_INET,
        .sin_port = htons(4444),
    };
    if (inet_pton(AF_INET, "10.0.2.2", &destination.sin_addr) != 1) {
        out->error = PROBE_SETUP_FAILED;
        close_socket(out, fd);
        return;
    }
    errno = 0;
    int result = connect(fd, (struct sockaddr *)&destination, sizeof(destination));
    int error = errno;
    record(out, 10, result);
    record(out, 11, error);
    if (result < 0) {
        errno = 0;
        int close_result = close(fd);
        int close_error = errno;
        record(out, 19, close_result);
        record(out, 20, close_error);
        return;
    }

    errno = 0;
    ssize_t sent = send(fd, payload, sizeof(payload) - 1, MSG_NOSIGNAL);
    error = errno;
    record(out, 12, sent);
    record(out, 13, error);
    if (sent != (ssize_t)(sizeof(payload) - 1)) {
        errno = 0;
        int close_result = close(fd);
        int close_error = errno;
        record(out, 19, close_result);
        record(out, 20, close_error);
        return;
    }

    unsigned char received[sizeof(payload) - 1] = {0};
    errno = 0;
    ssize_t received_length = receive_exact(fd, received, sizeof(received));
    error = errno;
    record(out, 14, received_length);
    record(out, 15, error);
    if (received_length == (ssize_t)sizeof(received)) {
        for (size_t i = 0; i < sizeof(received); i++) record(out, 16 + i, received[i]);
    }
    errno = 0;
    int close_result = close(fd);
    int close_error = errno;
    record(out, 19, close_result);
    record(out, 20, close_error);
}

static const struct inet_case cases[] = {
    {"inet.tcp-half-close", {"connect-result", "connect-errno", "client-send", "client-send-errno", "client-shutdown-write", "client-shutdown-errno", "server-read", "server-read-errno", "server-byte-0", "server-byte-1", "server-byte-2", "server-byte-3", "server-eof", "server-eof-errno", "server-reply", "server-reply-errno", "server-shutdown-write", "server-shutdown-errno", "client-reply", "client-reply-errno", "client-byte-0", "client-byte-1", "client-byte-2", "client-byte-3", "client-eof", "client-eof-errno"}, {0, 0, 4, 0, 0, 0, 4, 0, 'p', 'i', 'n', 'g', 0, 0, 4, 0, 0, 0, 4, 0, 'p', 'o', 'n', 'g', 0, 0}, 26, tcp_half_close},
    {"inet.tcp-reset", {"connect-result", "connect-errno", "linger-result", "linger-errno", "server-close", "server-close-errno", "client-read", "client-read-errno"}, {0, 0, 0, 0, 0, 0, -1, ECONNRESET}, 8, tcp_reset},
    {"inet.tcp-backpressure", {"connect-result", "connect-errno", "set-sndbuf-result", "set-sndbuf-errno", "get-sndbuf-result", "get-sndbuf-errno", "sndbuf-bytes", "blocked-send-result", "blocked-send-errno", "backpressure-observed", "accepted-bytes-positive", "drained-matches-sent", "recovery-send", "recovery-send-errno", "recovery-read", "recovery-read-errno", "recovery-byte", "set-rcvbuf-result", "set-rcvbuf-errno", "inherited-rcvbuf-result", "inherited-rcvbuf-errno", "inherited-rcvbuf-bytes", "drained-payload-valid", "recovery-poll-result", "recovery-poll-errno", "recovery-writable"}, {0, 0, 0, 0, 0, 0, 8192, -1, EAGAIN, 1, 1, 1, 1, 0, 1, 0, 'x', 0, 0, 0, 0, 8192, 1, 1, 0, 1}, 26, tcp_backpressure},
    {"inet.udp-trunc", {"send-result", "send-errno", "recv-result", "recv-errno", "truncated-flag", "byte-0", "byte-1", "byte-2", "byte-3"}, {10, 0, 10, 0, 1, 'a', 'b', 'c', 'd'}, 9, udp_trunc},
    {"inet.udp-error-queue", {"option-result", "option-errno", "send-result", "send-errno", "poll-result", "poll-errno", "recv-result", "recv-errno", "error-present", "error-errno", "error-origin", "error-type", "error-code"}, {0, 0, 1, 0, 1, 0, 1, 0, 1, ECONNREFUSED, SO_EE_ORIGIN_ICMP, ICMP_DEST_UNREACH, ICMP_PORT_UNREACH}, 13, udp_error_queue},
    {"inet.udp-recvmmsg", {"send-one", "send-one-errno", "send-two", "send-two-errno", "receive-count", "receive-errno", "first-length", "second-length", "first-byte", "first-last-byte", "second-byte", "second-last-byte"}, {5, 0, 5, 0, 2, 0, 5, 5, 'a', 'a', 'b', 'o'}, 12, udp_recvmmsg},
    {"inet.tcp-retransmission", {"interface-get-flags-result", "interface-get-flags-errno", "interface-set-flags-result", "interface-set-flags-errno", "interface-set-address-result", "interface-set-address-errno", "interface-set-netmask-result", "interface-set-netmask-errno", "socket-fd", "socket-errno", "connect-result", "connect-errno", "send-result", "send-errno", "receive-result", "receive-errno", "payload-byte-0", "payload-byte-1", "payload-byte-2", "payload-byte-3", "close-result", "close-errno"}, {0, 0, 0, 0, 0, 0, 0, 0, -1, 0, 0, 0, 4, 0, 4, 0, 'p', 'i', 'n', 'g', 0, 0}, 22, tcp_retransmission},
};

static const struct inet_case *find_case(const char *id) {
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) if (!strcmp(id, cases[i].id)) return &cases[i];
    return NULL;
}

bool inet_is_case(const char *case_id) { return find_case(case_id) != NULL; }

struct probe_result inet_run(const char *case_id, probe_emit_fn emit, void *context) {
    struct probe_result result = {0, PROBE_OK};
    const struct inet_case *test = find_case(case_id);
    if (!test) { result.error = PROBE_UNKNOWN_CASE; return result; }
    struct inet_outcome outcome = {0};
    test->run(&outcome);
    for (size_t i = 0; i < test->count; i++) {
        if (!(outcome.observed & ((uint32_t)1 << i))) {
            if (result.error == PROBE_OK) result.error = PROBE_INCOMPLETE;
            continue;
        }
        bool passed = outcome.value[i] == test->expected[i];
        if (!strcmp(case_id, "inet.tcp-retransmission") && i == 8) passed = outcome.value[i] >= 0;
        struct probe_observation observation = {
            .name = test->names[i], .value = outcome.value[i], .passed = passed,
        };
        emit(context, &observation);
        result.emitted++;
    }
    if (outcome.error != PROBE_OK) result.error = outcome.error;
    if (outcome.cleanup_failed) result.error = PROBE_WORKER_FAILED;
    return result;
}
