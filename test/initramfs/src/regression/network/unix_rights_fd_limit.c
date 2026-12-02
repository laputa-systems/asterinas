// SPDX-License-Identifier: MPL-2.0

#include "../common/test.h"

#include <fcntl.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <unistd.h>

static void send_rights(int socket, int source_fd)
{
	char byte = 'x';
	struct iovec data = { .iov_base = &byte, .iov_len = 1 };
	union {
		struct cmsghdr align;
		char bytes[CMSG_SPACE(2 * sizeof(int))];
	} control = { 0 };
	struct msghdr message = { .msg_iov = &data,
				  .msg_iovlen = 1,
				  .msg_control = control.bytes,
				  .msg_controllen = sizeof(control.bytes) };
	struct cmsghdr *header = CMSG_FIRSTHDR(&message);
	int descriptors[2] = { source_fd, source_fd };

	header->cmsg_level = SOL_SOCKET;
	header->cmsg_type = SCM_RIGHTS;
	header->cmsg_len = CMSG_LEN(sizeof(descriptors));
	memcpy(CMSG_DATA(header), descriptors, sizeof(descriptors));
	CHECK_WITH(sendmsg(socket, &message, 0), _ret == 1);
}

static int check_descriptor_limit(int socket_type)
{
	int sockets[2], pipe_fds[2];
	struct rlimit saved, reduced;
	char byte;
	struct iovec data = { .iov_base = &byte, .iov_len = 1 };
	union {
		struct cmsghdr align;
		char bytes[CMSG_SPACE(2 * sizeof(int))];
	} control;
	struct msghdr message = { .msg_iov = &data, .msg_iovlen = 1 };
	struct cmsghdr *header;
	int received_fd;

	CHECK(socketpair(AF_UNIX, socket_type, 0, sockets));
	CHECK(pipe(pipe_fds));
	int first_free = CHECK(fcntl(pipe_fds[0], F_DUPFD, 0));
	CHECK(close(first_free));
	CHECK(getrlimit(RLIMIT_NOFILE, &saved));
	reduced = saved;
	reduced.rlim_cur = first_free + 1;
	CHECK(setrlimit(RLIMIT_NOFILE, &reduced));

	send_rights(sockets[0], pipe_fds[0]);
	message.msg_control = control.bytes;
	message.msg_controllen = sizeof(control.bytes);
	CHECK_WITH(recvmsg(sockets[1], &message, MSG_CMSG_CLOEXEC),
		 _ret == 1 && byte == 'x' && (message.msg_flags & MSG_CTRUNC));
	header = CMSG_FIRSTHDR(&message);
	CHECK_WITH(header != NULL && header->cmsg_level == SOL_SOCKET &&
			 header->cmsg_type == SCM_RIGHTS &&
			 header->cmsg_len == CMSG_LEN(sizeof(int)),
		 _ret);
	memcpy(&received_fd, CMSG_DATA(header), sizeof(received_fd));
	CHECK_WITH(received_fd == first_free, _ret);
	CHECK_WITH(fcntl(received_fd, F_GETFD), _ret == FD_CLOEXEC);
	CHECK_WITH(write(pipe_fds[1], "p", 1), _ret == 1);
	CHECK_WITH(read(received_fd, &byte, 1), _ret == 1 && byte == 'p');

	send_rights(sockets[0], pipe_fds[0]);
	message.msg_controllen = sizeof(control.bytes);
	CHECK_WITH(recvmsg(sockets[1], &message, 0),
		 _ret == 1 && byte == 'x' && (message.msg_flags & MSG_CTRUNC) &&
			 message.msg_controllen == 0);
	CHECK(close(received_fd));

	long page_size = sysconf(_SC_PAGESIZE);
	void *inaccessible = mmap(NULL, page_size, PROT_NONE,
				  MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	CHECK_WITH(inaccessible != MAP_FAILED, _ret);
	send_rights(sockets[0], pipe_fds[0]);
	message.msg_control = inaccessible;
	message.msg_controllen = sizeof(control.bytes);
	CHECK_WITH(recvmsg(sockets[1], &message, 0),
		 _ret == 1 && byte == 'x' && (message.msg_flags & MSG_CTRUNC) &&
			 message.msg_controllen == 0);
	CHECK(munmap(inaccessible, page_size));
	CHECK_WITH(fcntl(pipe_fds[0], F_DUPFD, 0), _ret == first_free);
	CHECK(close(first_free));
	CHECK(setrlimit(RLIMIT_NOFILE, &saved));
	CHECK(close(pipe_fds[0]));
	CHECK(close(pipe_fds[1]));
	CHECK(close(sockets[0]));
	CHECK(close(sockets[1]));
	return 0;
}

FN_TEST(scm_rights_partial_delivery)
{
	TEST_SUCC(check_descriptor_limit(SOCK_STREAM));
	TEST_SUCC(check_descriptor_limit(SOCK_DGRAM));
}
END_TEST()
