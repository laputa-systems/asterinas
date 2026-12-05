#include <sys/socket.h>
#include <sys/types.h>
#include <unistd.h>
#include <stdio.h>
#include <string.h>
#include <errno.h>
/* Guest-side vsock echo server for the Asterinas spike.
 * Built statically against musl (same toolchain as the mini_chromium probes).
 * Listens on CID_ANY:4242; the host dials through the Firecracker vsock UDS
 * ("CONNECT 4242") and checks the byte echo. Prints VSOCK-ECHO status lines
 * to stdout (serial console). */
#ifndef AF_VSOCK
#define AF_VSOCK 40
#endif
struct sockaddr_vm {
	unsigned short svm_family;
	unsigned short svm_reserved1;
	unsigned int svm_port;
	unsigned int svm_cid;
	unsigned char svm_flags;
	unsigned char svm_zero[3];
};
#define VMADDR_CID_ANY 0xFFFFFFFFu
int main(void)
{
	int s = socket(AF_VSOCK, SOCK_STREAM, 0);
	if (s < 0) { printf("VSOCK-ECHO socket errno=%d\n", errno); fflush(stdout); return 1; }
	struct sockaddr_vm a;
	memset(&a, 0, sizeof a);
	a.svm_family = AF_VSOCK;
	a.svm_port = 4242;
	a.svm_cid = VMADDR_CID_ANY;
	if (bind(s, (struct sockaddr *)&a, sizeof a)) { printf("VSOCK-ECHO bind errno=%d\n", errno); fflush(stdout); return 1; }
	if (listen(s, 1)) { printf("VSOCK-ECHO listen errno=%d\n", errno); fflush(stdout); return 1; }
	printf("VSOCK-ECHO listening port=4242\n"); fflush(stdout);
	int c = accept(s, 0, 0);
	if (c < 0) { printf("VSOCK-ECHO accept errno=%d\n", errno); fflush(stdout); return 1; }
	printf("VSOCK-ECHO accepted\n"); fflush(stdout);
	char buf[256];
	ssize_t n = read(c, buf, sizeof buf);
	if (n <= 0) { printf("VSOCK-ECHO read n=%zd errno=%d\n", n, errno); fflush(stdout); return 1; }
	ssize_t w = write(c, buf, (size_t)n);
	printf("VSOCK-ECHO roundtrip in=%zd out=%zd\n", n, w); fflush(stdout);
	close(c);
	close(s);
	return 0;
}
