// SPDX-License-Identifier: MPL-2.0

#include <arpa/inet.h>
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

#define TOTAL (1024 * 1024)

static void set_buffer(int fd, int option, int size, int expected)
{
	assert(setsockopt(fd, SOL_SOCKET, option, &size, sizeof(size)) == 0);
	socklen_t len = sizeof(size);
	assert(getsockopt(fd, SOL_SOCKET, option, &size, &len) == 0);
	assert(len == sizeof(size) && size == expected);
}

static int buffer_size(int fd, int option)
{
	int size = 0;
	socklen_t len = sizeof(size);
	assert(getsockopt(fd, SOL_SOCKET, option, &size, &len) == 0);
	assert(len == sizeof(size));
	return size;
}

static void large_listener_transfer(void)
{
	int listener = socket(AF_INET, SOCK_STREAM, 0);
	assert(listener >= 0);
	int requested = 262144;
	assert(setsockopt(listener, SOL_SOCKET, SO_RCVBUF, &requested, sizeof(requested)) == 0);
	assert(setsockopt(listener, SOL_SOCKET, SO_SNDBUF, &requested, sizeof(requested)) == 0);
	int recv_limit = buffer_size(listener, SO_RCVBUF);
	int send_limit = buffer_size(listener, SO_SNDBUF);
	assert(recv_limit > 131072 && send_limit > 131072);
	struct sockaddr_in addr = { .sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK) };
	assert(bind(listener, (struct sockaddr *)&addr, sizeof(addr)) == 0);
	assert(listen(listener, 1) == 0);
	socklen_t addr_len = sizeof(addr);
	assert(getsockname(listener, (struct sockaddr *)&addr, &addr_len) == 0);
	int client = socket(AF_INET, SOCK_STREAM, 0);
	assert(client >= 0 && connect(client, (struct sockaddr *)&addr, sizeof(addr)) == 0);
	assert(send(client, "before", 6, 0) == 6);
	int accepted = accept(listener, NULL, NULL);
	assert(accepted >= 0);
	assert(buffer_size(accepted, SO_RCVBUF) == recv_limit);
	assert(buffer_size(accepted, SO_SNDBUF) == send_limit);
	char data[6];
	assert(recv(accepted, data, sizeof(data), MSG_WAITALL) == sizeof(data));
	assert(memcmp(data, "before", 6) == 0);
	assert(send(accepted, "return", 6, 0) == 6);
	assert(recv(client, data, sizeof(data), MSG_WAITALL) == sizeof(data));
	assert(memcmp(data, "return", 6) == 0);
	assert(close(accepted) == 0 && close(client) == 0 && close(listener) == 0);
}

int main(void)
{
	large_listener_transfer();
	int listener = socket(AF_INET, SOCK_STREAM, 0);
	assert(listener >= 0);
	set_buffer(listener, SO_RCVBUF, 4096, 8192);
	struct sockaddr_in addr = { .sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK) };
	assert(bind(listener, (struct sockaddr *)&addr, sizeof(addr)) == 0);
	assert(listen(listener, 1) == 0);
	socklen_t addr_len = sizeof(addr);
	assert(getsockname(listener, (struct sockaddr *)&addr, &addr_len) == 0);
	int sender = socket(AF_INET, SOCK_STREAM, 0);
	assert(sender >= 0);
	set_buffer(sender, SO_SNDBUF, 4096, 8192);
	assert(connect(sender, (struct sockaddr *)&addr, sizeof(addr)) == 0);
	int receiver = accept(listener, NULL, NULL);
	assert(receiver >= 0);
	int inherited = 0;
	socklen_t optlen = sizeof(inherited);
	assert(getsockopt(receiver, SOL_SOCKET, SO_RCVBUF, &inherited, &optlen) == 0);
	assert(inherited == 8192);
	assert(fcntl(sender, F_SETFL, O_NONBLOCK) == 0);
	assert(fcntl(receiver, F_SETFL, O_NONBLOCK) == 0);

	uint8_t data[4096];
	for (size_t i = 0; i < sizeof(data); i++)
		data[i] = (uint8_t)i;
	size_t sent = 0;
	while (sent < TOTAL) {
		ssize_t n = send(sender, data + sent % sizeof(data), sizeof(data) - sent % sizeof(data), 0);
		if (n < 0) {
			assert(errno == EAGAIN || errno == EWOULDBLOCK);
			break;
		}
		assert(n > 0);
		sent += (size_t)n;
	}
	assert(sent > 0 && sent < TOTAL);
	set_buffer(sender, SO_SNDBUF, 1, 4608);
	set_buffer(sender, SO_SNDBUF, 65536, 131072);
	struct pollfd writable = { sender, POLLOUT, 0 };
	assert(poll(&writable, 1, 1000) == 1 && (writable.revents & POLLOUT));
	set_buffer(sender, SO_SNDBUF, 1, 4608);

	size_t received = 0;
	for (unsigned int attempts = 0; received < TOTAL && attempts < 20000; attempts++) {
		struct pollfd fds[] = { { sender, sent < TOTAL ? POLLOUT : 0, 0 }, { receiver, POLLIN, 0 } };
		assert(poll(fds, 2, 1000) > 0);
		if (sent < TOTAL && (fds[0].revents & POLLOUT)) {
			ssize_t n = send(sender, data + sent % sizeof(data), sizeof(data) - sent % sizeof(data), 0);
			if (n > 0) sent += (size_t)n;
			else assert(n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK));
		}
		if (fds[1].revents & POLLIN) {
			uint8_t received_data[4096];
			ssize_t n = recv(receiver, received_data, sizeof(received_data), 0);
			assert(n > 0);
			for (ssize_t i = 0; i < n; i++)
				assert(received_data[i] == (uint8_t)(received + (size_t)i));
			received += (size_t)n;
		}
	}
	assert(sent == TOTAL && received == TOTAL);
	assert(close(receiver) == 0);
	assert(close(sender) == 0);
	assert(close(listener) == 0);
	puts("TCP buffer sizing and backpressure: PASS");
	return 0;
}
