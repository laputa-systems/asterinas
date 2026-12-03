// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <net/if.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <unistd.h>
#define CHECK(x) do { if (!(x)) { fprintf(stderr, "line %d: %s errno=%d\n", __LINE__, #x, errno); return 1; } } while (0)
int main(void) {
    int socket_fd = socket(AF_INET, SOCK_DGRAM, 0); CHECK(socket_fd >= 0);
    struct sockaddr_in peer = {.sin_family=AF_INET,.sin_port=htons(7),.sin_addr.s_addr=htonl(INADDR_LOOPBACK)};
    CHECK(connect(socket_fd, (void *)&peer, sizeof(peer)) == 0);
    struct sockaddr_in local={0}; socklen_t length=sizeof(local);
    CHECK(getsockname(socket_fd,(void *)&local,&length)==0 && local.sin_addr.s_addr==htonl(INADDR_LOOPBACK));
    CHECK(inet_pton(AF_INET, "198.18.35.1", &peer.sin_addr)==1);
    errno=0; CHECK(connect(socket_fd,(void *)&peer,sizeof(peer))==-1 && errno==EINVAL);
    length=sizeof(local); CHECK(getsockname(socket_fd,(void *)&local,&length)==0 && local.sin_addr.s_addr==htonl(INADDR_LOOPBACK));
    CHECK(close(socket_fd)==0); return 0;
}
