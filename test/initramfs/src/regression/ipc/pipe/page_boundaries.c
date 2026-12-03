// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static int check(int condition, const char *name) {
    printf("%s %s\n", name, condition ? "PASS" : "FAIL");
    return !condition;
}

static int exercise(int read_fd, int write_fd, const char *name) {
    unsigned char input[6000], output[6000];
    for (int i = 0; i < 6000; ++i) input[i] = (unsigned char)(i % 251);
    int failures = 0;
    errno = 0;
    failures += check(read(read_fd, output, 1) == -1 && errno == EAGAIN, "empty-eagain");
    for (int cycle = 0; cycle < 8; ++cycle) {
        failures += check(write(write_fd, input, 6000) == 6000, "first-write");
        failures += check(read(read_fd, output, 5000) == 5000 && !memcmp(input, output, 5000), "first-read");
        failures += check(write(write_fd, input, 4000) == 4000, "wrap-write");
        failures += check(read(read_fd, output, 5000) == 5000 && !memcmp(input + 5000, output, 1000) && !memcmp(input, output + 1000, 4000), "wrap-read");
    }
    failures += check(close(write_fd) == 0, "close-writer");
    struct pollfd poll_fd = { .fd = read_fd, .events = POLLIN };
    failures += check(poll(&poll_fd, 1, 0) == 1 && (poll_fd.revents & POLLHUP), "hangup");
    failures += check(read(read_fd, output, 1) == 0, "eof");
    failures += check(close(read_fd) == 0, "close-reader");
    printf("%s failures=%d\n", name, failures);
    return failures;
}

int main(void) {
    setbuf(stdout, NULL);
    int failures = 0, fds[2];
    if (pipe2(fds, O_NONBLOCK | O_CLOEXEC) != 0) {
        perror("pipe2");
        ++failures;
    } else {
        failures += exercise(fds[0], fds[1], "pipe");
    }
    char directory[] = "/tmp/aster-pipe-XXXXXX";
    char path[sizeof(directory) + 6];
    if (mkdtemp(directory) == NULL) {
        perror("mkdtemp");
        ++failures;
        printf("PIPE_PROOF_EXIT=%d\n", failures);
        return failures;
    }
    snprintf(path, sizeof(path), "%s/fifo", directory);
    if (mkfifo(path, 0600) != 0) {
        perror("mkfifo");
        ++failures;
    } else {
        int read_fd = open(path, O_RDONLY | O_NONBLOCK);
        int write_fd = open(path, O_WRONLY | O_NONBLOCK);
        if (read_fd < 0 || write_fd < 0) {
            perror("fifo open");
            ++failures;
            if (read_fd >= 0) close(read_fd);
            if (write_fd >= 0) close(write_fd);
        } else {
            failures += exercise(read_fd, write_fd, "fifo");
        }
        if (unlink(path) != 0) ++failures;
    }
    if (rmdir(directory) != 0) ++failures;
    printf("PIPE_PROOF_EXIT=%d\n", failures);
    return failures;
}
