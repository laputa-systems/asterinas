// SPDX-License-Identifier: MPL-2.0
#include <errno.h>
#include <fcntl.h>
#include <linux/input.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <unistd.h>

#ifdef TEST_MOUSE
#define TEST_KEY BTN_LEFT
#else
#define TEST_KEY KEY_A
#endif

static void require(int condition, const char *name) {
    if (!condition) {
        printf("FAIL %s errno=%d\n", name, errno);
        fflush(stdout);
        _exit(1);
    }
}

static void dump(int fd, const char *name) {
    struct input_event events[32];
    ssize_t size = read(fd, events, sizeof(events));
    printf("OBS %s size=%ld errno=%d", name, (long)size, size < 0 ? errno : 0);
    if (size > 0) {
        require(size % sizeof(events[0]) == 0, "event-size");
        for (ssize_t i = 0; i < size / (ssize_t)sizeof(events[0]); i++)
            printf(" %u:%u:%d", events[i].type, events[i].code, events[i].value);
    }
    puts("");
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    require(mount("devtmpfs", "/dev", "devtmpfs", 0, NULL) == 0 || errno == EBUSY, "mount");
    int first = -1, second = -1;
    for (int i = 0; i < 32; i++) {
        char path[64];
        unsigned char bits[(KEY_MAX + 8) / 8] = {0};
        snprintf(path, sizeof(path), "/dev/input/event%d", i);
        int fd = open(path, O_RDONLY | O_NONBLOCK);
        if (fd < 0) continue;
        if (ioctl(fd, EVIOCGBIT(EV_KEY, sizeof(bits)), bits) >= 0 &&
            (bits[TEST_KEY / 8] & (1u << (TEST_KEY % 8)))) {
            first = fd;
            second = open(path, O_RDONLY | O_NONBLOCK);
            break;
        }
        close(fd);
    }
    require(first >= 0 && second >= 0, "open");
    puts("READY PRESS");
    struct pollfd fds[2] = {{.fd = first, .events = POLLIN}, {.fd = second, .events = POLLIN}};
    require(poll(fds, 2, 10000) == 2, "press-ready");
    unsigned char state[(KEY_MAX + 8) / 8] = {0};
    int result = ioctl(first, EVIOCGKEY(sizeof(state)), state);
    printf("OBS query result=%d held=%d\n", result, !!(state[TEST_KEY / 8] & (1u << (TEST_KEY % 8))));
    dump(first, "queried");
    dump(second, "other");
    puts("READY RELEASE");
    fds[0].revents = fds[1].revents = 0;
    require(poll(fds, 2, 10000) == 2, "release-ready");
    dump(first, "release-queried");
    dump(second, "release-other");
    close(second);
    close(first);
    puts("DONE");
    for (;;) pause();
}
