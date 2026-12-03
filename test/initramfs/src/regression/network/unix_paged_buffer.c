// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <poll.h>
#include <stddef.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

#include "../common/test.h"

enum { PAYLOAD_LEN = 10003 };

static void check_ready(int receiver, int expected)
{
	struct pollfd entry = { .fd = receiver, .events = POLLIN };

	CHECK_WITH(poll(&entry, 1, 0),
		   _ret == expected && entry.revents == (expected ? POLLIN : 0));
}

static void check_bytes(int type, int sender, int receiver, char *payload)
{
	char received[PAYLOAD_LEN];

	/* Place the next message at byte 60018 of the 65536-byte buffer. */
	for (unsigned int cycle = 0; cycle < 6; cycle++) {
		for (size_t i = 0; i < PAYLOAD_LEN; i++)
			payload[i] = (char)((i + i / 97 + cycle) % 251);

		CHECK_WITH(send(sender, payload, PAYLOAD_LEN, 0),
			   _ret == PAYLOAD_LEN);
		check_ready(receiver, 1);
		CHECK_WITH(recv(receiver, received, PAYLOAD_LEN, MSG_PEEK),
			   _ret == PAYLOAD_LEN &&
				   memcmp(received, payload, PAYLOAD_LEN) == 0);

		ssize_t first = type == SOCK_STREAM ? 5003 : PAYLOAD_LEN;
		CHECK_WITH(recv(receiver, received, first, 0),
			   _ret == first && memcmp(received, payload, first) == 0);
		if (first < PAYLOAD_LEN) {
			CHECK_WITH(recv(receiver, received + first,
					PAYLOAD_LEN - first, 0),
				   _ret == PAYLOAD_LEN - first &&
					   memcmp(received, payload, PAYLOAD_LEN) ==
						   0);
		}
		check_ready(receiver, 0);
	}
}

static int receive_control(int socket_fd, const char *payload, int flags)
{
	char received[PAYLOAD_LEN];
	struct iovec iov[] = {
		{ .iov_base = received, .iov_len = 7003 },
		{ .iov_base = received + 7003, .iov_len = PAYLOAD_LEN - 7003 },
	};
	union {
		struct cmsghdr align;
		char bytes[CMSG_SPACE(sizeof(int)) +
			   CMSG_SPACE(sizeof(struct ucred))];
	} control = { 0 };
	struct msghdr message = {
		.msg_iov = iov,
		.msg_iovlen = 2,
		.msg_control = control.bytes,
		.msg_controllen = sizeof(control.bytes),
	};
	int received_fd = -1;
	unsigned int credentials = 0;

	CHECK_WITH(recvmsg(socket_fd, &message, flags),
		   _ret == PAYLOAD_LEN && message.msg_flags == 0 &&
			   memcmp(received, payload, PAYLOAD_LEN) == 0);
	for (struct cmsghdr *header = CMSG_FIRSTHDR(&message); header;
	     header = CMSG_NXTHDR(&message, header)) {
		CHECK_WITH(header->cmsg_level, _ret == SOL_SOCKET);
		if (header->cmsg_type == SCM_RIGHTS) {
			CHECK_WITH(header->cmsg_len,
				   received_fd == -1 &&
					   _ret == CMSG_LEN(sizeof(int)));
			memcpy(&received_fd, CMSG_DATA(header), sizeof(int));
		} else {
			struct ucred cred;

			CHECK_WITH(header->cmsg_type,
				   _ret == SCM_CREDENTIALS &&
					   header->cmsg_len ==
						   CMSG_LEN(sizeof(cred)));
			memcpy(&cred, CMSG_DATA(header), sizeof(cred));
			CHECK_WITH(cred.pid,
				   _ret == getpid() && cred.uid == getuid() &&
					   cred.gid == getgid());
			credentials++;
		}
	}
	CHECK_WITH(credentials, _ret == 1 && received_fd >= 0);
	return received_fd;
}

static void check_control(int sender, int receiver, char *payload)
{
	int pipe_fds[2];
	int enabled = 1;
	char byte;
	struct iovec iov[] = {
		{ .iov_base = payload, .iov_len = 3001 },
		{ .iov_base = payload + 3001, .iov_len = PAYLOAD_LEN - 3001 },
	};
	union {
		struct cmsghdr align;
		char bytes[CMSG_SPACE(sizeof(int))];
	} control = { 0 };
	struct msghdr message = {
		.msg_iov = iov,
		.msg_iovlen = 2,
		.msg_control = control.bytes,
		.msg_controllen = sizeof(control.bytes),
	};

	for (size_t i = 0; i < PAYLOAD_LEN; i++)
		payload[i] = (char)((i + i / 97 + 6) % 251);
	CHECK(setsockopt(receiver, SOL_SOCKET, SO_PASSCRED, &enabled,
			 sizeof(enabled)));
	CHECK(pipe(pipe_fds));
	struct cmsghdr *header = CMSG_FIRSTHDR(&message);
	header->cmsg_level = SOL_SOCKET;
	header->cmsg_type = SCM_RIGHTS;
	header->cmsg_len = CMSG_LEN(sizeof(int));
	memcpy(CMSG_DATA(header), &pipe_fds[0], sizeof(int));
	CHECK_WITH(sendmsg(sender, &message, 0), _ret == PAYLOAD_LEN);
	CHECK(close(pipe_fds[0]));

	int peeked = receive_control(receiver, payload, MSG_PEEK);
	int received = receive_control(receiver, payload, 0);
	CHECK_WITH(write(pipe_fds[1], "ab", 2), _ret == 2);
	CHECK_WITH(read(peeked, &byte, 1), _ret == 1 && byte == 'a');
	CHECK_WITH(read(received, &byte, 1), _ret == 1 && byte == 'b');
	CHECK(close(peeked));
	CHECK(close(received));
	CHECK(close(pipe_fds[1]));
	check_ready(receiver, 0);
}

static int check_transport(int type)
{
	int pair[2];
	char payload[PAYLOAD_LEN];

	CHECK(socketpair(AF_UNIX, type | SOCK_NONBLOCK, 0, pair));
	check_bytes(type, pair[0], pair[1], payload);
	check_control(pair[0], pair[1], payload);
	CHECK(close(pair[0]));
	CHECK(close(pair[1]));

	/* An abstract address keeps this independent of mounted filesystems. */
	struct sockaddr_un addr = { .sun_family = AF_UNIX };
	int len = snprintf(addr.sun_path + 1, sizeof(addr.sun_path) - 1,
			   "unix-paged-buffer-%d", getpid());
	CHECK_WITH(len, _ret > 0 && (size_t)_ret < sizeof(addr.sun_path) - 1);
	socklen_t addrlen = offsetof(struct sockaddr_un, sun_path) + 1 + len;
	int listener = CHECK(socket(AF_UNIX, type | SOCK_NONBLOCK, 0));
	CHECK(bind(listener, (struct sockaddr *)&addr, addrlen));
	CHECK(listen(listener, 1));
	int client = CHECK(socket(AF_UNIX, type | SOCK_NONBLOCK, 0));
	CHECK(connect(client, (struct sockaddr *)&addr, addrlen));
	int accepted = CHECK(accept4(listener, NULL, NULL, SOCK_NONBLOCK));
	check_bytes(type, accepted, client, payload);
	check_control(accepted, client, payload);
	CHECK(close(accepted));
	CHECK(close(client));
	CHECK(close(listener));
	return 0;
}

FN_TEST(paged_stream)
{
	TEST_SUCC(check_transport(SOCK_STREAM));
}
END_TEST()

FN_TEST(paged_seqpacket)
{
	TEST_SUCC(check_transport(SOCK_SEQPACKET));
}
END_TEST()
