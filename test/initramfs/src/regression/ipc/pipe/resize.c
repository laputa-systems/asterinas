// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(condition) do { \
    if (!(condition)) { \
        fprintf(stderr, "line %d: %s\n", __LINE__, #condition); \
        goto out; \
    } \
} while (0)

static int capacity(int fd) {
    return fcntl(fd, F_GETPIPE_SZ);
}

static int exercise(int read_fd, int write_fd, int page_size) {
    int epoll_fd = -1, status = 1;
    unsigned char *input = malloc((size_t)page_size);
    unsigned char *output = malloc((size_t)page_size);
    CHECK(input && output);
    CHECK(capacity(read_fd) == capacity(write_fd) && capacity(read_fd) >= page_size * 2);
    CHECK(fcntl(read_fd, F_SETPIPE_SZ, 0) == page_size);
    CHECK(capacity(write_fd) == page_size);
    CHECK(fcntl(write_fd, F_SETPIPE_SZ, page_size + 1) == page_size * 2);
    CHECK(capacity(read_fd) == page_size * 2);

    for (unsigned char value = 'a'; value <= 'b'; ++value) {
        memset(input, value, (size_t)page_size);
        CHECK(write(write_fd, input, (size_t)page_size) == page_size);
    }
    CHECK(read(read_fd, output, (size_t)page_size) == page_size);
    memset(input, 'a', (size_t)page_size);
    CHECK(!memcmp(input, output, (size_t)page_size));
    memset(input, 'c', (size_t)page_size);
    CHECK(write(write_fd, input, (size_t)page_size) == page_size);
    CHECK(fcntl(read_fd, F_SETPIPE_SZ, page_size) == -1 && errno == EBUSY);
    CHECK(capacity(read_fd) == page_size * 2 && capacity(write_fd) == page_size * 2);
    CHECK(write(write_fd, "!", 1) == -1 && errno == EAGAIN);

    epoll_fd = epoll_create1(EPOLL_CLOEXEC);
    CHECK(epoll_fd >= 0);
    struct epoll_event event = {.events = EPOLLOUT | EPOLLET};
    CHECK(epoll_ctl(epoll_fd, EPOLL_CTL_ADD, write_fd, &event) == 0);
    CHECK(epoll_wait(epoll_fd, &event, 1, 0) == 0);
    CHECK(fcntl(read_fd, F_SETPIPE_SZ, page_size * 2 + 1) == page_size * 4);
    CHECK(capacity(read_fd) == page_size * 4 && capacity(write_fd) == page_size * 4);
    CHECK(epoll_wait(epoll_fd, &event, 1, 1000) == 1 && (event.events & EPOLLOUT));

    for (unsigned char value = 'd'; value <= 'e'; ++value) {
        memset(input, value, (size_t)page_size);
        CHECK(write(write_fd, input, (size_t)page_size) == page_size);
    }
    CHECK(write(write_fd, "!", 1) == -1 && errno == EAGAIN);
    for (unsigned char value = 'b'; value <= 'e'; ++value) {
        memset(input, value, (size_t)page_size);
        CHECK(read(read_fd, output, (size_t)page_size) == page_size);
        CHECK(!memcmp(input, output, (size_t)page_size));
    }
    CHECK(fcntl(write_fd, F_SETPIPE_SZ, page_size) == page_size);
    CHECK(capacity(read_fd) == page_size);
    CHECK(fcntl(write_fd, F_SETPIPE_SZ, -1) == -1 && errno == EINVAL);
    CHECK(capacity(read_fd) == page_size);

    CHECK(fcntl(write_fd, F_SETPIPE_SZ, page_size * 2) == page_size * 2);
    memset(input, 'a', (size_t)page_size);
    CHECK(write(write_fd, input, (size_t)page_size) == page_size);
    CHECK(write(write_fd, "b", 1) == 1);
    CHECK(read(read_fd, output, (size_t)page_size - 1) == page_size - 1);
    CHECK(!memcmp(input, output, (size_t)page_size - 1));
    CHECK(fcntl(read_fd, F_SETPIPE_SZ, page_size) == -1 && errno == EBUSY);
    CHECK(capacity(write_fd) == page_size * 2);
    CHECK(read(read_fd, output, 1) == 1 && output[0] == 'a');
    CHECK(fcntl(write_fd, F_SETPIPE_SZ, page_size) == page_size);
    CHECK(read(read_fd, output, 1) == 1 && output[0] == 'b');
    status = 0;
out:
    if (epoll_fd >= 0 && close(epoll_fd)) status = 1;
    free(output);
    free(input);
    return status;
}

static int exercise_anonymous(int page_size) {
    int fds[2] = {-1, -1};
    int status = 1;
    CHECK(pipe2(fds, O_NONBLOCK | O_CLOEXEC) == 0);
    status = exercise(fds[0], fds[1], page_size);
out:
    for (size_t i = 0; i < 2; i++)
        if (fds[i] >= 0 && close(fds[i])) status = 1;
    return status;
}

static int exercise_fifo(int page_size) {
    char directory[] = "/tmp/aster-pipe-resize-XXXXXX";
    char path[sizeof(directory) + 6];
    int read_fd = -1, write_fd = -1, status = 1;
    if (!mkdtemp(directory)) return status;
    snprintf(path, sizeof(path), "%s/fifo", directory);
    CHECK(mkfifo(path, 0600) == 0);
    read_fd = open(path, O_RDONLY | O_NONBLOCK | O_CLOEXEC);
    CHECK(read_fd >= 0);
    write_fd = open(path, O_WRONLY | O_NONBLOCK | O_CLOEXEC);
    CHECK(write_fd >= 0);
    status = exercise(read_fd, write_fd, page_size);
out:
    if (read_fd >= 0 && close(read_fd)) status = 1;
    if (write_fd >= 0 && close(write_fd)) status = 1;
    if (unlink(path) && errno != ENOENT) status = 1;
    if (rmdir(directory)) status = 1;
    return status;
}

static int unprivileged_limit(void) {
    const int max_size = 1024 * 1024;
    int fds[2] = {-1, -1}, status = 1;
    if (geteuid() == 0) {
        CHECK(setgid(65534) == 0);
        CHECK(setuid(65534) == 0);
    }
    CHECK(geteuid() != 0);
    CHECK(pipe2(fds, O_NONBLOCK | O_CLOEXEC) == 0);
    CHECK(fcntl(fds[1], F_SETPIPE_SZ, max_size) == max_size);
    CHECK(fcntl(fds[0], F_SETPIPE_SZ, max_size + 1) == -1 && errno == EPERM);
    CHECK(capacity(fds[0]) == max_size);
    status = 0;
out:
    for (size_t i = 0; i < 2; i++)
        if (fds[i] >= 0 && close(fds[i])) status = 1;
    return status;
}

int main(void) {
    int status = 1;
    long page_size = sysconf(_SC_PAGESIZE);
    CHECK(page_size > 0 && page_size <= INT32_MAX / 4);
    CHECK(exercise_anonymous((int)page_size) == 0);
    CHECK(exercise_fifo((int)page_size) == 0);

    int fd = open("/tmp", O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    CHECK(fd >= 0);
    int size = capacity(fd), error = errno;
    CHECK(close(fd) == 0);
    CHECK(size == -1 && error == EBADF);

    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) _exit(unprivileged_limit());
    int child_status;
    pid_t waited;
    do {
        waited = waitpid(child, &child_status, 0);
    } while (waited == -1 && errno == EINTR);
    CHECK(waited == child && WIFEXITED(child_status) && WEXITSTATUS(child_status) == 0);
    status = 0;
out:
    printf("PIPE_RESIZE_EXIT=%d\n", status);
    return status;
}
