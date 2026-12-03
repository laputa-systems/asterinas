// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include "tty.h"

#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <termios.h>
#include <unistd.h>

#define MOUNT_POINT "/mnt/qual-lc47-pts"

static void observe(struct probe_result *result, probe_emit_fn emit, void *context,
                    const char *name, bool passed) {
    struct probe_observation observation = {name, passed, passed};
    emit(context, &observation);
    result->emitted++;
}

static bool ready(int fd, short events) {
    struct pollfd pollfd = {.fd = fd, .events = events};
    return poll(&pollfd, 1, 1000) == 1 && (pollfd.revents & events) == events;
}

static bool output_is(int master, int slave, const char *expected, size_t length) {
    char buffer[8];
    return write(slave, "t\n", 2) == 2 && ready(master, POLLIN) &&
           read(master, buffer, sizeof(buffer)) == (ssize_t)length && !memcmp(buffer, expected, length);
}

bool tty_is_case(const char *case_id) {
    return strcmp(case_id, "tty.pty") == 0;
}

struct probe_result tty_run(const char *case_id, probe_emit_fn emit, void *context) {
    struct probe_result result = {0, PROBE_OK};
    if (!tty_is_case(case_id)) return (struct probe_result){0, PROBE_UNKNOWN_CASE};
    bool checks[14] = {false};
    const char *names[] = {"mount", "open-master", "open-slave", "canonical-config", "canonical-buffered",
                           "canonical-line", "output-onlcr", "output-no-onlcr", "output-no-opost", "raw-config", "raw-input",
                           "raw-output", "hangup-poll", "hangup-read"};
    int master = -1, slave = -1;
    bool mounted = false, directory = false;
    if (mkdir("/mnt", 0755) && errno != EEXIST) goto finish;
    if (mkdir(MOUNT_POINT, 0755)) goto finish;
    directory = true;
    if (mount("devpts", MOUNT_POINT, "devpts", 0, NULL)) goto finish;
    mounted = checks[0] = true;
    master = open(MOUNT_POINT "/ptmx", O_RDWR | O_NOCTTY | O_NONBLOCK | O_CLOEXEC);
    if (master < 0) goto finish;
    checks[1] = true;
    int index = -1, unlock = 0;
    if (ioctl(master, TIOCGPTN, &index) || ioctl(master, TIOCSPTLCK, &unlock)) goto finish;
    char path[80];
    int n = snprintf(path, sizeof(path), MOUNT_POINT "/%d", index);
    if (n < 0 || (size_t)n >= sizeof(path)) goto finish;
    slave = open(path, O_RDWR | O_NOCTTY | O_NONBLOCK | O_CLOEXEC);
    if (slave < 0) goto finish;
    checks[2] = true;
    struct termios options;
    if (tcgetattr(slave, &options)) goto finish;
    options.c_lflag |= ICANON;
    options.c_lflag &= ~(ECHO | ECHONL);
    options.c_iflag &= ~(ICRNL | INLCR | IGNCR);
    if (tcsetattr(slave, TCSANOW, &options)) goto finish;
    checks[3] = true;
    char buffer[8] = {0};
    if (write(master, "abc", 3) == 3) {
        errno = 0;
        checks[4] = read(slave, buffer, sizeof(buffer)) == -1 && errno == EAGAIN;
        if (write(master, "\n", 1) == 1 && ready(slave, POLLIN))
            checks[5] = read(slave, buffer, sizeof(buffer)) == 4 && !memcmp(buffer, "abc\n", 4);
    }
    options.c_oflag |= OPOST | ONLCR;
    if (tcsetattr(slave, TCSANOW, &options)) goto finish;
    checks[6] = output_is(master, slave, "t\r\n", 3);
    options.c_oflag &= ~ONLCR;
    if (tcsetattr(slave, TCSANOW, &options)) goto finish;
    checks[7] = output_is(master, slave, "t\n", 2);
    options.c_oflag = (options.c_oflag | ONLCR) & ~OPOST;
    if (tcsetattr(slave, TCSANOW, &options)) goto finish;
    checks[8] = output_is(master, slave, "t\n", 2);
    if (tcgetattr(slave, &options)) goto finish;
    cfmakeraw(&options);
    if (tcsetattr(slave, TCSANOW, &options)) goto finish;
    checks[9] = true;
    const char input[] = {'a', '\0', '\n', 'z'};
    if (write(master, input, sizeof(input)) == sizeof(input) && ready(slave, POLLIN))
        checks[10] = read(slave, buffer, sizeof(buffer)) == sizeof(input) && !memcmp(buffer, input, sizeof(input));
    const char output[] = {'q', '\0', '\n', 'x'};
    if (write(slave, output, sizeof(output)) == sizeof(output) && ready(master, POLLIN))
        checks[11] = read(master, buffer, sizeof(buffer)) == sizeof(output) && !memcmp(buffer, output, sizeof(output));
    if (close(master)) { master = -1; result.error = PROBE_WORKER_FAILED; goto finish; }
    master = -1;
    checks[12] = ready(slave, POLLHUP);
    checks[13] = read(slave, buffer, sizeof(buffer)) == 0;
finish:
    if (slave >= 0 && close(slave)) result.error = PROBE_WORKER_FAILED;
    if (master >= 0 && close(master)) result.error = PROBE_WORKER_FAILED;
    if (mounted && umount(MOUNT_POINT)) result.error = PROBE_WORKER_FAILED;
    if (directory && rmdir(MOUNT_POINT)) result.error = PROBE_WORKER_FAILED;
    for (size_t i = 0; i < sizeof(checks) / sizeof(checks[0]); i++)
        observe(&result, emit, context, names[i], checks[i]);
    return result;
}
