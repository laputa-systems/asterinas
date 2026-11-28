// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#if !defined(__linux__) || !defined(__aarch64__)
#error This probe requires Linux ARM64
#endif
#include <errno.h>
#include <fcntl.h>
#include <linux/vm_sockets.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

static __thread int tls = 41;
static void *thread(void *unused) {
    (void)unused;
    tls++;
    printf("thread tls=%d tid=%ld\n", tls, syscall(SYS_gettid));
    return NULL;
}
int main(void) {
    mount("devtmpfs", "/dev", "devtmpfs", 0, NULL);
    int c = open("/dev/console", O_RDWR);
    if (c >= 0) { dup2(c, 0); dup2(c, 1); dup2(c, 2); }
    setvbuf(stdout, NULL, _IONBF, 0);
    printf("probe start pid=%d cpus=%ld\n", getpid(), sysconf(_SC_NPROCESSORS_ONLN));
    struct timespec t = {0};
    int r = clock_gettime(CLOCK_MONOTONIC, &t);
    printf("clock result=%d errno=%d sec=%lld\n", r, errno, (long long)t.tv_sec);
    char b[512];
    r = syscall(SYS_getrandom, b, 1, 0);
    printf("getrandom result=%d errno=%d\n", r, errno);
    int fd = open("/dev/vda", O_RDONLY);
    printf("block open=%d errno=%d\n", fd, errno);
    if (fd >= 0) { r = read(fd, b, sizeof(b)); printf("block read=%d errno=%d\n", r, errno); close(fd); }
    pthread_t p;
    r = pthread_create(&p, NULL, thread, NULL);
    printf("pthread_create=%d\n", r);
    if (r == 0) { r = pthread_join(p, NULL); printf("pthread_join=%d parent_tls=%d\n", r, tls); }
    fd = socket(AF_VSOCK, SOCK_STREAM, 0);
    printf("vsock socket=%d errno=%d\n", fd, errno);
    if (fd >= 0) {
        struct sockaddr_vm a = { .svm_family = AF_VSOCK, .svm_cid = VMADDR_CID_HOST, .svm_port = 1024 };
        r = connect(fd, (struct sockaddr *)&a, sizeof(a));
        printf("vsock connect=%d errno=%d\n", r, errno);
        close(fd);
    }
    printf("probe shutdown\n");
    sync();
    reboot(RB_POWER_OFF);
    for (;;) pause();
}
