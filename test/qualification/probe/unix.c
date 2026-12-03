// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include "unix.h"

#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <unistd.h>

struct unix_case {
    const char *id;
    const char *names[8];
    void (*run)(long *values);
};

static void stream_case(long *values) {
    int pair[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, pair)) return;
    values[0] = send(pair[0], "ping", 4, MSG_NOSIGNAL) == 4;
    values[1] = shutdown(pair[0], SHUT_WR) == 0;
    char data[4] = {0};
    values[2] = recv(pair[1], data, sizeof(data), MSG_DONTWAIT) == 4 && !memcmp(data, "ping", 4);
    values[3] = recv(pair[1], data, sizeof(data), MSG_DONTWAIT) == 0;
    values[4] = send(pair[1], "x", 1, MSG_NOSIGNAL) == 1 &&
                recv(pair[0], data, 1, MSG_DONTWAIT) == 1 && data[0] == 'x';
    close(pair[0]); close(pair[1]);
}

static void record_case(long *values, int type) {
    int pair[2];
    if (socketpair(AF_UNIX, type, 0, pair)) return;
    values[0] = send(pair[0], "abcde", 5, MSG_NOSIGNAL) == 5 &&
                send(pair[0], "xy", 2, MSG_NOSIGNAL) == 2;
    char data[3] = {0};
    struct iovec vector = {.iov_base = data, .iov_len = sizeof(data)};
    struct msghdr message = {.msg_iov = &vector, .msg_iovlen = 1};
    ssize_t count = recvmsg(pair[1], &message, MSG_DONTWAIT | MSG_TRUNC);
    values[1] = count == 5 && (message.msg_flags & MSG_TRUNC) && !memcmp(data, "abc", 3);
    memset(data, 0, sizeof(data));
    values[2] = recv(pair[1], data, sizeof(data), MSG_DONTWAIT) == 2 && !memcmp(data, "xy", 2);
    close(pair[0]); close(pair[1]);
}

static void datagram_case(long *values) { record_case(values, SOCK_DGRAM); }
static void seqpacket_case(long *values) { record_case(values, SOCK_SEQPACKET); }

static void credentials_case(long *values) {
    int pair[2];
    if (socketpair(AF_UNIX, SOCK_DGRAM, 0, pair)) return;
    struct ucred peer = {0}; socklen_t length = sizeof(peer);
    values[0] = getsockopt(pair[0], SOL_SOCKET, SO_PEERCRED, &peer, &length) == 0 &&
                length == sizeof(peer) && peer.pid == getpid() && peer.uid == getuid() && peer.gid == getgid();
    int enabled = 1;
    values[1] = setsockopt(pair[1], SOL_SOCKET, SO_PASSCRED, &enabled, sizeof(enabled)) == 0;
    values[2] = send(pair[0], "c", 1, MSG_NOSIGNAL) == 1;
    char data = 0;
    union { struct cmsghdr align; char bytes[CMSG_SPACE(sizeof(struct ucred))]; } control = {0};
    struct iovec vector = {.iov_base = &data, .iov_len = 1};
    struct msghdr message = {.msg_iov = &vector, .msg_iovlen = 1, .msg_control = control.bytes, .msg_controllen = sizeof(control.bytes)};
    values[3] = recvmsg(pair[1], &message, MSG_DONTWAIT) == 1 && data == 'c';
    struct cmsghdr *header = CMSG_FIRSTHDR(&message);
    if (header && header->cmsg_level == SOL_SOCKET && header->cmsg_type == SCM_CREDENTIALS &&
        header->cmsg_len == CMSG_LEN(sizeof(struct ucred))) {
        struct ucred received;
        memcpy(&received, CMSG_DATA(header), sizeof(received));
        values[4] = received.pid == getpid() && received.uid == getuid() && received.gid == getgid();
    }
    close(pair[0]); close(pair[1]);
}

static ssize_t send_rights(int socket_fd, const int *fds, size_t count) {
    char data = 'r';
    union { struct cmsghdr align; char bytes[CMSG_SPACE(2 * sizeof(int))]; } control = {0};
    struct iovec vector = {.iov_base = &data, .iov_len = 1};
    struct msghdr message = {.msg_iov = &vector, .msg_iovlen = 1, .msg_control = control.bytes,
                             .msg_controllen = CMSG_SPACE(count * sizeof(int))};
    struct cmsghdr *header = CMSG_FIRSTHDR(&message);
    header->cmsg_level = SOL_SOCKET; header->cmsg_type = SCM_RIGHTS;
    header->cmsg_len = CMSG_LEN(count * sizeof(int));
    memcpy(CMSG_DATA(header), fds, count * sizeof(int));
    return sendmsg(socket_fd, &message, MSG_NOSIGNAL);
}

static int receive_rights(int socket_fd, int *fds, size_t capacity, int *flags) {
    char data = 0;
    union { struct cmsghdr align; char bytes[CMSG_SPACE(2 * sizeof(int))]; } control = {0};
    struct iovec vector = {.iov_base = &data, .iov_len = 1};
    struct msghdr message = {.msg_iov = &vector, .msg_iovlen = 1, .msg_control = control.bytes,
                             .msg_controllen = CMSG_SPACE(capacity * sizeof(int))};
    if (recvmsg(socket_fd, &message, MSG_DONTWAIT | MSG_CMSG_CLOEXEC) != 1 || data != 'r') return -1;
    *flags = message.msg_flags;
    struct cmsghdr *header = CMSG_FIRSTHDR(&message);
    if (!header || header->cmsg_level != SOL_SOCKET || header->cmsg_type != SCM_RIGHTS ||
        header->cmsg_len < CMSG_LEN(0)) return 0;
    size_t count = (header->cmsg_len - CMSG_LEN(0)) / sizeof(int);
    if (count > capacity) return -1;
    memcpy(fds, CMSG_DATA(header), count * sizeof(int));
    return (int)count;
}

static void rights_case(long *values) {
    int pair[2], pipefd[2];
    if (socketpair(AF_UNIX, SOCK_DGRAM, 0, pair)) return;
    if (pipe2(pipefd, O_NONBLOCK)) { close(pair[0]); close(pair[1]); return; }
    values[0] = send_rights(pair[0], &pipefd[0], 1) == 1;
    bool sender_closed = close(pipefd[0]) == 0;
    int received[2] = {-1, -1}, flags = 0;
    int count = receive_rights(pair[1], received, 2, &flags);
    values[1] = count == 1 && !(flags & MSG_CTRUNC);
    if (count == 1) {
        int descriptor_flags = fcntl(received[0], F_GETFD);
        values[2] = descriptor_flags >= 0 && (descriptor_flags & FD_CLOEXEC) != 0;
        char data = 0;
        struct pollfd writer = {.fd = pipefd[1], .events = POLLOUT};
        values[3] = sender_closed && poll(&writer, 1, 0) == 1 && !(writer.revents & POLLERR) &&
                    write(pipefd[1], "z", 1) == 1 && read(received[0], &data, 1) == 1 && data == 'z';
    }
    if (count > 0) for (int i = 0; i < count; i++) close(received[i]);
    close(pipefd[1]); close(pair[0]); close(pair[1]);
}

static void fd_limit_case(long *values) {
    int pair[2], pipefd[2];
    if (socketpair(AF_UNIX, SOCK_DGRAM, 0, pair)) return;
    if (pipe(pipefd)) { close(pair[0]); close(pair[1]); return; }
    struct rlimit original;
    if (getrlimit(RLIMIT_NOFILE, &original)) goto cleanup;
    struct rlimit limited = original;
    if (limited.rlim_cur > 64) limited.rlim_cur = 64;
    if (setrlimit(RLIMIT_NOFILE, &limited)) goto cleanup;
    int fds[2] = {pipefd[0], pipefd[1]};
    values[0] = send_rights(pair[0], fds, 2) == 1;
    int fillers[64]; size_t used = 0;
    while (used < sizeof(fillers) / sizeof(fillers[0])) {
        int fd = open("/dev/null", O_RDONLY | O_CLOEXEC);
        if (fd < 0) break;
        fillers[used++] = fd;
    }
    values[1] = errno == EMFILE && used > 0;
    if (used) close(fillers[--used]);
    int received[2] = {-1, -1}, flags = 0;
    int count = receive_rights(pair[1], received, 2, &flags);
    values[2] = count == 1;
    values[3] = (flags & MSG_CTRUNC) != 0;
    if (count > 0) for (int i = 0; i < count; i++) close(received[i]);
    while (used) close(fillers[--used]);
    if (setrlimit(RLIMIT_NOFILE, &original)) values[4] = 0; else values[4] = 1;
cleanup:
    close(pipefd[0]); close(pipefd[1]); close(pair[0]); close(pair[1]);
}

static const struct unix_case cases[] = {
    {"unix.stream", {"send", "shutdown", "payload", "eof", "reverse-direction"}, stream_case},
    {"unix.datagram", {"send-records", "truncated-record", "next-record"}, datagram_case},
    {"unix.seqpacket", {"send-records", "truncated-record", "next-record"}, seqpacket_case},
    {"unix.credentials", {"peer-credentials", "enable-passcred", "send", "receive", "message-credentials"}, credentials_case},
    {"unix.rights-lifetime", {"send-right", "receive-right", "close-on-exec", "survives-sender-close"}, rights_case},
    {"unix.fd-limit", {"send-rights", "exhaust-descriptors", "one-right-installed", "control-truncated", "restore-limit"}, fd_limit_case},
};

static const struct unix_case *find_case(const char *id) {
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++)
        if (!strcmp(id, cases[i].id)) return &cases[i];
    return NULL;
}

bool unix_is_case(const char *case_id) { return find_case(case_id) != NULL; }

struct probe_result unix_run(const char *case_id, probe_emit_fn emit, void *context) {
    struct probe_result result = {0, PROBE_OK};
    const struct unix_case *test = find_case(case_id);
    if (!test) { result.error = PROBE_UNKNOWN_CASE; return result; }
    long values[8] = {0};
    test->run(values);
    for (size_t i = 0; i < 8 && test->names[i]; i++) {
        struct probe_observation observation = {.name = test->names[i], .value = values[i], .passed = values[i] == 1};
        emit(context, &observation);
        result.emitted++;
    }
    return result;
}
