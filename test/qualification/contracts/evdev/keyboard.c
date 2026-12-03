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

static void require(int condition, const char *name) {
    if (!condition) {
        printf("FAIL %s errno=%d\n", name, errno);
        fflush(stdout);
        _exit(1);
    }
    printf("PASS %s\n", name);
    fflush(stdout);
}

static int key_state(int fd) {
    unsigned char bits[(KEY_MAX + 8) / 8] = {0};
    require(ioctl(fd, EVIOCGKEY(sizeof(bits)), bits) >= 0, "key-ioctl");
    return !!(bits[KEY_A / 8] & (1u << (KEY_A % 8)));
}

static void event_packet(int fd, int value) {
    struct pollfd pollfd = {.fd = fd, .events = POLLIN};
    struct input_event event;
    require(poll(&pollfd, 1, 10000) == 1 && (pollfd.revents & POLLIN), "ready");
    require(read(fd, &event, sizeof(event)) == sizeof(event) && event.type == EV_KEY &&
            event.code == KEY_A && event.value == value, "key-event");
    require(poll(&pollfd, 1, 0) == 1 && (pollfd.revents & POLLIN), "partial-packet-ready");
    require(read(fd, &event, sizeof(event)) == sizeof(event) && event.type == EV_SYN &&
            event.code == SYN_REPORT && event.value == 0, "syn-report");
    pollfd.revents = 0;
    require(poll(&pollfd, 1, 0) == 0, "drained-poll");
    errno = 0;
    require(read(fd, &event, sizeof(event)) == -1 && errno == EAGAIN, "drained-read");
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    if (mount("devtmpfs", "/dev", "devtmpfs", 0, NULL) && errno != EBUSY) {
        printf("FAIL mount errno=%d\n", errno);
        return 1;
    }
    int fd = -1;
    int second_fd = -1;
    for (int i = 0; i < 32; i++) {
        char path[64];
        unsigned char bits[(KEY_MAX + 8) / 8] = {0};
        snprintf(path, sizeof(path), "/dev/input/event%d", i);
        int candidate = open(path, O_RDONLY | O_NONBLOCK);
        if (candidate < 0) continue;
        if (ioctl(candidate, EVIOCGBIT(EV_KEY, sizeof(bits)), bits) >= 0 &&
            (bits[KEY_A / 8] & (1u << (KEY_A % 8)))) {
            fd = candidate;
            second_fd = open(path, O_RDONLY | O_NONBLOCK);
            break;
        }
        close(candidate);
    }
    require(fd >= 0 && second_fd >= 0, "keyboard-open");
    unsigned char short_bits[2] = {0xff, 0xa5};
    require(ioctl(fd, EVIOCGKEY(1), short_bits) == 1 && short_bits[1] == 0xa5,
            "short-key-bitmap");
    require(!key_state(fd) && !key_state(second_fd), "initial-released");
    puts("READY PRESS");
    event_packet(fd, 1);
    require(key_state(fd) && key_state(second_fd), "held");
    puts("READY RELEASE");
    event_packet(fd, 0);
    require(!key_state(fd) && !key_state(second_fd), "released");
    close(second_fd);
    close(fd);
    puts("DONE");
    for (;;) pause();
}
