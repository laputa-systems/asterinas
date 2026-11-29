// SPDX-License-Identifier: MPL-2.0
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <sys/xattr.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { perror(#x); exit(1); } } while (0)

int main(void)
{
    const char *path = "/tmp/xattr-permissions";
    const char *fifo = "/tmp/xattr-permissions-fifo";
    const char *sticky = "/tmp/xattr-permissions-sticky";
    uint32_t capability[5] = {0x02000001, 1, 0, 0, 0};
    int fd = open(path, O_CREAT | O_EXCL | O_RDWR, 0600);
    CHECK(fd >= 0);
    CHECK(fsetxattr(fd, "user.test", "x", 1, 0) == 0);
    CHECK(fsetxattr(fd, "trusted.test", "x", 1, 0) == 0);
    CHECK(fsetxattr(fd, "security.capability", capability, sizeof(capability), 0) == 0);
    CHECK(fchmod(fd, 0) == 0);
    CHECK(mkfifo(fifo, 0600) == 0);
    CHECK(mkdir(sticky, 01777) == 0 && chmod(sticky, 01777) == 0);
    char value[64];
    errno = 0;
    CHECK(getxattr(fifo, "user.test", value, sizeof(value)) == -1 && errno == ENODATA);
    errno = 0;
    CHECK(setxattr(fifo, "user.test", "x", 1, 0) == -1 && errno == EPERM);
    errno = 0;
    CHECK(removexattr(fifo, "user.test") == -1 && errno == EPERM);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        char value[64];
        CHECK(setgid(65534) == 0 && setuid(65534) == 0);
        errno = 0;
        CHECK(getxattr(path, "user.test", value, sizeof(value)) == -1 && errno == EACCES);
        errno = 0;
        CHECK(setxattr(path, "user.test", "x", 1, 0) == -1 && errno == EACCES);
        errno = 0;
        CHECK(removexattr(path, "user.test") == -1 && errno == EACCES);
        errno = 0;
        CHECK(setxattr(sticky, "user.test", "x", 1, 0) == -1 && errno == EPERM);
        CHECK(getxattr(path, "security.capability", value, sizeof(value)) == sizeof(capability));
        CHECK(memcmp(value, capability, sizeof(capability)) == 0);
        errno = 0;
        CHECK(getxattr(path, "trusted.test", value, sizeof(value)) == -1 && errno == ENODATA);
        ssize_t size = listxattr(path, value, sizeof(value));
        CHECK(size > 0);
        int found_security = 0, found_trusted = 0;
        for (ssize_t i = 0; i < size; i += strlen(value + i) + 1) {
            found_security |= strcmp(value + i, "security.capability") == 0;
            found_trusted |= strcmp(value + i, "trusted.test") == 0;
        }
        CHECK(found_security && !found_trusted);
        _exit(0);
    }
    int status;
    CHECK(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    CHECK(close(fd) == 0 && unlink(path) == 0 && unlink(fifo) == 0 && rmdir(sticky) == 0);
    return 0;
}
