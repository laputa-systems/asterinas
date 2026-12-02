// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/epoll.h>
#include <poll.h>
#include <time.h>
#include <unistd.h>

#include "../common/test.h"

static void init_message(struct mmsghdr *message, struct iovec *iov, void *data, size_t len)
{
	memset(message, 0, sizeof(*message));
	iov->iov_base = data;
	iov->iov_len = len;
	message->msg_hdr.msg_iov = iov;
	message->msg_hdr.msg_iovlen = 1;
}

FN_TEST(batch_and_wait_for_one)
{
	int sockets[2];
	CHECK(socketpair(AF_UNIX, SOCK_DGRAM, 0, sockets));
	CHECK(send(sockets[0], "one", 3, 0));
	CHECK(send(sockets[0], "longer", 6, 0));
	struct mmsghdr messages[3];
	struct iovec iov[3];
	char buffers[3][8] = { 0 };
	for (int i = 0; i < 3; i++)
		init_message(&messages[i], &iov[i], buffers[i], i == 1 ? 3 : 8);
	messages[2].msg_len = 99;
	alarm(5);
	TEST_RES(recvmmsg(sockets[1], messages, 3, MSG_WAITFORONE, NULL), _ret == 2);
	alarm(0);
	TEST_RES(messages[0].msg_len, _ret == 3);
	TEST_RES(memcmp(buffers[0], "one", 3), _ret == 0);
	TEST_RES(messages[1].msg_len, _ret == 3);
	TEST_RES(messages[1].msg_hdr.msg_flags & MSG_TRUNC, _ret == MSG_TRUNC);
	TEST_RES(memcmp(buffers[1], "lon", 3), _ret == 0);
	TEST_RES(messages[2].msg_len, _ret == 99);
	TEST_ERRNO(recvmmsg(sockets[1], messages, 3, MSG_DONTWAIT, NULL), EAGAIN);
	TEST_SUCC(close(sockets[0]));
	TEST_SUCC(close(sockets[1]));
}
END_TEST()

FN_TEST(large_message_vector)
{
	int sockets[2];
	CHECK(socketpair(AF_UNIX, SOCK_DGRAM, 0, sockets));
	CHECK(send(sockets[0], "a", 1, 0));
	static struct mmsghdr messages[1025];
	static struct iovec iov[1025];
	static char buffers[1025];
	for (int i = 0; i < 1025; i++)
		init_message(&messages[i], &iov[i], &buffers[i], 1);
	TEST_RES(recvmmsg(sockets[1], messages, 1025, MSG_DONTWAIT, NULL), _ret == 1);
	TEST_RES(messages[0].msg_len, _ret == 1);
	TEST_RES(buffers[0], _ret == 'a');
	TEST_SUCC(close(sockets[0]));
	TEST_SUCC(close(sockets[1]));
}
END_TEST()

FN_TEST(timeout_and_partial_error)
{
	int sockets[2];
	CHECK(socketpair(AF_UNIX, SOCK_DGRAM, 0, sockets));
	struct mmsghdr messages[2];
	struct iovec iov[2];
	char buffers[2][8] = { 0 };
	init_message(&messages[0], &iov[0], buffers[0], sizeof(buffers[0]));
	init_message(&messages[1], &iov[1], buffers[1], sizeof(buffers[1]));
	struct timespec invalid = { .tv_sec = -1, .tv_nsec = 0 };
	TEST_ERRNO(recvmmsg(sockets[1], messages, 0, 0, &invalid), EINVAL);
	TEST_RES(recvmmsg(sockets[1], messages, 0, 0, NULL), _ret == 0);
	TEST_ERRNO(recvmmsg(-1, messages, 0, 0, NULL), EBADF);
	CHECK(send(sockets[0], "a", 1, 0));
	CHECK(send(sockets[0], "b", 1, 0));
	struct timespec zero = { 0, 0 };
	TEST_RES(recvmmsg(sockets[1], messages, 2, MSG_DONTWAIT, &zero), _ret == 1);
	TEST_RES(zero.tv_sec, _ret == 0);
	TEST_RES(zero.tv_nsec, _ret == 0);
	TEST_RES(recvmmsg(sockets[1], messages, 1, MSG_DONTWAIT, NULL), _ret == 1);
	CHECK(send(sockets[0], "c", 1, 0));
	CHECK(send(sockets[0], "d", 1, 0));
	messages[1].msg_hdr.msg_iov = (void *)(uintptr_t)1;
	TEST_RES(recvmmsg(sockets[1], messages, 2, MSG_DONTWAIT, NULL), _ret == 1);
	TEST_RES(messages[0].msg_len, _ret == 1);
	TEST_RES(buffers[0][0], _ret == 'c');
	int pending = 0;
	socklen_t pending_len = sizeof(pending);
	TEST_SUCC(getsockopt(sockets[1], SOL_SOCKET, SO_ERROR, &pending, &pending_len));
	TEST_RES(pending, _ret == EFAULT);
	pending = -1;
	pending_len = sizeof(pending);
	TEST_SUCC(getsockopt(sockets[1], SOL_SOCKET, SO_ERROR, &pending, &pending_len));
	TEST_RES(pending, _ret == 0);
	TEST_RES(recvmmsg(sockets[1], messages, 1, MSG_DONTWAIT, NULL), _ret == 1);
	TEST_RES(buffers[0][0], _ret == 'd');
	TEST_SUCC(close(sockets[0]));
	TEST_SUCC(close(sockets[1]));
}
END_TEST()

static int make_partial_error(int sockets[2])
{
	CHECK(socketpair(AF_UNIX, SOCK_DGRAM, 0, sockets));
	CHECK(send(sockets[0], "a", 1, 0));
	CHECK(send(sockets[0], "b", 1, 0));
	char data;
	struct iovec iov;
	struct mmsghdr messages[2];
	init_message(&messages[0], &iov, &data, 1);
	memset(&messages[1], 0, sizeof(messages[1]));
	messages[1].msg_hdr.msg_iov = (void *)(uintptr_t)1;
	messages[1].msg_hdr.msg_iovlen = 1;
	return recvmmsg(sockets[1], messages, 2, MSG_DONTWAIT, NULL);
}

FN_TEST(deferred_error_consumption)
{
	for (int operation = 0; operation < 3; operation++) {
		int sockets[2];
		TEST_RES(make_partial_error(sockets), _ret == 1);
		char data = 0;
		if (operation == 0)
			TEST_ERRNO(recv(sockets[1], &data, 1, MSG_DONTWAIT), EFAULT);
		else if (operation == 1)
			TEST_ERRNO(send(sockets[1], "x", 1, MSG_DONTWAIT), EFAULT);
		else
			TEST_ERRNO(recv(sockets[1], &data, 1, MSG_DONTWAIT | MSG_ERRQUEUE), EFAULT);
		int pending = -1;
		socklen_t len = sizeof(pending);
		TEST_SUCC(getsockopt(sockets[1], SOL_SOCKET, SO_ERROR, &pending, &len));
		TEST_RES(pending, _ret == 0);
		TEST_SUCC(close(sockets[0]));
		TEST_SUCC(close(sockets[1]));
	}
}
END_TEST()

FN_TEST(deferred_error_poll_readiness)
{
	int sockets[2];
	CHECK(socketpair(AF_UNIX, SOCK_DGRAM, 0, sockets));
	CHECK(send(sockets[0], "a", 1, 0));
	CHECK(send(sockets[0], "b", 1, 0));
	int epoll = CHECK(epoll_create1(0));
	struct epoll_event registration = { 0 };
	CHECK(epoll_ctl(epoll, EPOLL_CTL_ADD, sockets[1], &registration));
	char data;
	struct iovec iov;
	struct mmsghdr messages[2];
	init_message(&messages[0], &iov, &data, 1);
	memset(&messages[1], 0, sizeof(messages[1]));
	messages[1].msg_hdr.msg_iov = (void *)(uintptr_t)1;
	messages[1].msg_hdr.msg_iovlen = 1;
	TEST_RES(recvmmsg(sockets[1], messages, 2, MSG_DONTWAIT, NULL), _ret == 1);
	struct pollfd pollfd = { .fd = sockets[1], .events = 0 };
	TEST_RES(poll(&pollfd, 1, 0), _ret == 1 && pollfd.revents == POLLERR);
	struct epoll_event event;
	TEST_RES(epoll_wait(epoll, &event, 1, 0), _ret == 0);
	TEST_SUCC(epoll_ctl(epoll, EPOLL_CTL_MOD, sockets[1], &registration));
	TEST_RES(epoll_wait(epoll, &event, 1, 0), _ret == 1 && (event.events & EPOLLERR));
	int pending;
	socklen_t len = sizeof(pending);
	TEST_SUCC(getsockopt(sockets[1], SOL_SOCKET, SO_ERROR, &pending, &len));
	TEST_RES(pending, _ret == EFAULT);
	TEST_RES(poll(&pollfd, 1, 0), _ret == 0);
	TEST_RES(epoll_wait(epoll, &event, 1, 0), _ret == 0);
	TEST_SUCC(close(epoll));
	TEST_SUCC(close(sockets[0]));
	TEST_SUCC(close(sockets[1]));
}
END_TEST()

FN_TEST(received_rights)
{
	int sockets[2], pipefd[2];
	CHECK(socketpair(AF_UNIX, SOCK_DGRAM, 0, sockets));
	CHECK(pipe(pipefd));
	char data = 'x';
	struct iovec iov = { .iov_base = &data, .iov_len = 1 };
	union { struct cmsghdr align; char bytes[CMSG_SPACE(sizeof(int))]; } control = { 0 };
	struct msghdr send_header = { .msg_iov = &iov, .msg_iovlen = 1,
		.msg_control = control.bytes, .msg_controllen = sizeof(control.bytes) };
	struct cmsghdr *cmsg = CMSG_FIRSTHDR(&send_header);
	cmsg->cmsg_level = SOL_SOCKET;
	cmsg->cmsg_type = SCM_RIGHTS;
	cmsg->cmsg_len = CMSG_LEN(sizeof(int));
	memcpy(CMSG_DATA(cmsg), &pipefd[0], sizeof(int));
	CHECK(sendmsg(sockets[0], &send_header, 0));
	CHECK(close(pipefd[0]));
	char received = 0;
	union { struct cmsghdr align; char bytes[CMSG_SPACE(sizeof(int))]; } received_control = { 0 };
	struct mmsghdr message;
	init_message(&message, &iov, &received, 1);
	message.msg_hdr.msg_control = received_control.bytes;
	message.msg_hdr.msg_controllen = sizeof(received_control.bytes);
	TEST_RES(recvmmsg(sockets[1], &message, 1, MSG_CMSG_CLOEXEC, NULL), _ret == 1);
	TEST_RES(message.msg_len, _ret == 1);
	TEST_RES(received, _ret == 'x');
	cmsg = CMSG_FIRSTHDR(&message.msg_hdr);
	TEST_RES(cmsg != NULL, _ret == 1);
	if (cmsg) {
		TEST_RES(cmsg->cmsg_level, _ret == SOL_SOCKET);
		TEST_RES(cmsg->cmsg_type, _ret == SCM_RIGHTS);
		int received_fd;
		memcpy(&received_fd, CMSG_DATA(cmsg), sizeof(received_fd));
		TEST_RES(fcntl(received_fd, F_GETFD), (_ret & FD_CLOEXEC) != 0);
		TEST_RES(write(pipefd[1], "y", 1), _ret == 1);
		char pipe_byte = 0;
		TEST_RES(read(received_fd, &pipe_byte, 1), _ret == 1 && pipe_byte == 'y');
		TEST_SUCC(close(received_fd));
	}
	TEST_SUCC(close(pipefd[1]));
	TEST_SUCC(close(sockets[0]));
	TEST_SUCC(close(sockets[1]));
}
END_TEST()
