// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifndef C0_TMUX_PATH
#define C0_TMUX_PATH "tmux"
#endif
#ifndef C0_LIBC
#error C0_LIBC must name the libc selected by the Nix lane
#endif

enum { SESSIONS = 8 };

static volatile sig_atomic_t caught_signal;
static volatile sig_atomic_t requested_signal;

static int wait_for_text(const char *path, const char *needle, unsigned timeout_ms);
static int run_fork_exec(const char *self, const char *marker);

static void catch_signal(int signal_number)
{
    int saved_errno = errno;
    caught_signal = signal_number;
    errno = saved_errno;
}

static void request_stop(int signal_number)
{
    int saved_errno = errno;
    if (requested_signal != 0) {
        _exit(128 + signal_number);
    }
    requested_signal = signal_number;
    errno = saved_errno;
}

static int fail(const char *stage, int error)
{
    fprintf(stderr, "C0FAIL workload=tmux stage=%s error=%d\n", stage, error);
    return 1;
}

static int append_text(const char *path, const char *text)
{
    int fd = open(path, O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC, 0600);
    if (fd < 0) {
        return errno;
    }
    size_t length = strlen(text);
    size_t offset = 0;
    int saved = 0;
    while (offset < length) {
        ssize_t written = write(fd, text + offset, length - offset);
        if (written < 0 && errno == EINTR) {
            continue;
        }
        if (written <= 0) {
            saved = written < 0 ? errno : EIO;
            break;
        }
        offset += (size_t)written;
    }
    if (close(fd) != 0 && saved == 0) {
        saved = errno;
    }
    return saved;
}

static int signal_child(const char *self, const char *marker)
{
    sigset_t blocked;
    sigset_t previous;
    sigset_t wait_mask;
    sigemptyset(&blocked);
    sigaddset(&blocked, SIGINT);
    if (sigprocmask(SIG_BLOCK, &blocked, &previous) != 0) {
        return fail("signal-mask", errno);
    }
    struct sigaction action = {0};
    action.sa_handler = catch_signal;
    sigemptyset(&action.sa_mask);
    if (sigaction(SIGINT, &action, NULL) != 0) {
        return fail("signal-handler", errno);
    }
    wait_mask = previous;
    sigdelset(&wait_mask, SIGINT);
    char exec_marker[PATH_MAX];
    int length = snprintf(exec_marker, sizeof(exec_marker), "%s.exec", marker);
    if (length <= 0 || (size_t)length >= sizeof(exec_marker)) {
        return fail("exec-marker-path", ENAMETOOLONG);
    }
    int error = run_fork_exec(self, exec_marker);
    if (error != 0) {
        return fail("supervised-fork-exec", error);
    }
    error = append_text(marker, "READY\n");
    if (error != 0) {
        return fail("ready-marker", error);
    }
    while (caught_signal == 0) {
        sigsuspend(&wait_mask);
    }
    char result[32];
    length = snprintf(result, sizeof(result), "SIGNAL=%d\n", (int)caught_signal);
    if (length <= 0 || (size_t)length >= sizeof(result)) {
        return fail("signal-format", EOVERFLOW);
    }
    error = append_text(marker, result);
    if (error != 0) {
        return fail("signal-marker", error);
    }
    return 0;
}

static int exec_child(const char *marker)
{
    int error = append_text(marker, "EXEC\n");
    if (error != 0) {
        return fail("exec-marker", error);
    }
    return 0;
}

static int run_command(char *const arguments[], char *output, size_t output_size)
{
    int pipes[2];
    if (pipe2(pipes, O_CLOEXEC) != 0) {
        return errno;
    }
    pid_t child = fork();
    if (child < 0) {
        int error = errno;
        close(pipes[0]);
        close(pipes[1]);
        return error;
    }
    if (child == 0) {
        close(pipes[0]);
        signal(SIGINT, SIG_DFL);
        signal(SIGTERM, SIG_DFL);
        signal(SIGHUP, SIG_DFL);
        signal(SIGQUIT, SIG_DFL);
        if (dup2(pipes[1], STDOUT_FILENO) < 0) {
            _exit(126);
        }
        close(pipes[1]);
        execv(arguments[0], arguments);
        _exit(127);
    }
    close(pipes[1]);
    size_t used = 0;
    if (output != NULL && output_size > 0) {
        while (1) {
            char discard[256];
            char *destination = used + 1 < output_size ? output + used : discard;
            size_t capacity = used + 1 < output_size ? output_size - used - 1 : sizeof(discard);
            ssize_t amount = read(pipes[0], destination, capacity);
            if (amount == 0) {
                break;
            }
            if (amount < 0) {
                if (errno == EINTR) {
                    if (requested_signal != 0) {
                        kill(child, SIGTERM);
                        close(pipes[0]);
                        waitpid(child, NULL, 0);
                        return EINTR;
                    }
                    continue;
                }
                int error = errno;
                close(pipes[0]);
                kill(child, SIGTERM);
                waitpid(child, NULL, 0);
                return error;
            }
            if (destination != discard) {
                used += (size_t)amount;
            }
        }
        output[used] = '\0';
    } else {
        char discard[256];
        while (1) {
            ssize_t amount = read(pipes[0], discard, sizeof(discard));
            if (amount == 0) {
                break;
            }
            if (amount < 0) {
                if (errno == EINTR && requested_signal == 0) {
                    continue;
                }
                int error = errno == EINTR ? EINTR : errno;
                kill(child, SIGTERM);
                close(pipes[0]);
                while (waitpid(child, NULL, 0) < 0 && errno == EINTR) {
                }
                return error;
            }
        }
    }
    close(pipes[0]);
    if (requested_signal != 0) {
        kill(child, SIGTERM);
        while (waitpid(child, NULL, 0) < 0 && errno == EINTR) {
        }
        return EINTR;
    }
    int status;
    while (waitpid(child, &status, 0) < 0) {
        if (errno != EINTR) {
            return errno;
        }
        if (requested_signal != 0) {
            kill(child, SIGTERM);
            while (waitpid(child, NULL, 0) < 0 && errno == EINTR) {
            }
            return EINTR;
        }
    }
    return WIFEXITED(status) && WEXITSTATUS(status) == 0 ? 0 : ECHILD;
}

static int write_config(const char *path)
{
    int fd = open(path, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (fd < 0) {
        return errno;
    }
    static const char config[] = "set-option -g remain-on-exit on\nset-option -s exit-empty off\n";
    ssize_t amount = write(fd, config, sizeof(config) - 1);
    int error = amount == (ssize_t)(sizeof(config) - 1) ? 0 : (amount < 0 ? errno : EIO);
    if (close(fd) != 0 && error == 0) {
        error = errno;
    }
    return error;
}

static int wait_for_text(const char *path, const char *needle, unsigned timeout_ms)
{
    struct timespec pause = {.tv_sec = 0, .tv_nsec = 10000000};
    struct timespec deadline;
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &deadline) != 0) {
        return errno;
    }
    deadline.tv_sec += timeout_ms / 1000;
    deadline.tv_nsec += (long)(timeout_ms % 1000) * 1000000L;
    if (deadline.tv_nsec >= 1000000000L) {
        deadline.tv_sec++;
        deadline.tv_nsec -= 1000000000L;
    }
    do {
        FILE *stream = fopen(path, "r");
        if (stream != NULL) {
            char contents[256];
            size_t size = fread(contents, 1, sizeof(contents) - 1, stream);
            fclose(stream);
            contents[size] = '\0';
            if (strstr(contents, needle) != NULL) {
                return 0;
            }
        }
        int error = clock_nanosleep(CLOCK_MONOTONIC, 0, &pause, NULL);
        if (error != 0 && error != EINTR) {
            return error;
        }
        if (requested_signal != 0) {
            return EINTR;
        }
    } while (clock_gettime(CLOCK_MONOTONIC, &now) == 0
             && (now.tv_sec < deadline.tv_sec
                 || (now.tv_sec == deadline.tv_sec && now.tv_nsec < deadline.tv_nsec)));
    return ETIMEDOUT;
}

static int open_fd_count(void)
{
    int count = 0;
    for (int fd = 0; fd < 1024; fd++) {
        errno = 0;
        if (fcntl(fd, F_GETFD) >= 0 || errno != EBADF) {
            count++;
        }
    }
    return count;
}

static int run_fork_exec(const char *self, const char *marker)
{
    if (unlink(marker) != 0 && errno != ENOENT) {
        return errno;
    }
    pid_t child = fork();
    if (child < 0) {
        return errno;
    }
    if (child == 0) {
        execl(self, self, "--exec-child", marker, (char *)NULL);
        _exit(127);
    }
    int status;
    while (waitpid(child, &status, 0) < 0) {
        if (errno != EINTR) {
            return errno;
        }
        if (requested_signal != 0) {
            kill(child, SIGTERM);
            while (waitpid(child, NULL, 0) < 0 && errno == EINTR) {
            }
            return EINTR;
        }
    }
    if (!WIFEXITED(status) || WEXITSTATUS(status) != 0) {
        return ECHILD;
    }
    return wait_for_text(marker, "EXEC", 2000);
}

static int wait_for_process_exit(pid_t process, unsigned timeout_ms)
{
    struct timespec pause = {.tv_sec = 0, .tv_nsec = 10000000};
    struct timespec deadline;
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &deadline) != 0) {
        return errno;
    }
    deadline.tv_sec += timeout_ms / 1000;
    deadline.tv_nsec += (long)(timeout_ms % 1000) * 1000000L;
    if (deadline.tv_nsec >= 1000000000L) {
        deadline.tv_sec++;
        deadline.tv_nsec -= 1000000000L;
    }
    do {
        if (kill(process, 0) != 0 && errno == ESRCH) {
            return 0;
        }
        if (requested_signal != 0) {
            return EINTR;
        }
        int error = clock_nanosleep(CLOCK_MONOTONIC, 0, &pause, NULL);
        if (error != 0 && error != EINTR) {
            return error;
        }
    } while (clock_gettime(CLOCK_MONOTONIC, &now) == 0
             && (now.tv_sec < deadline.tv_sec
                 || (now.tv_sec == deadline.tv_sec && now.tv_nsec < deadline.tv_nsec)));
    return ETIMEDOUT;
}

static int wait_for_path_removal(const char *path, unsigned timeout_ms)
{
    struct timespec pause = {.tv_sec = 0, .tv_nsec = 10000000};
    struct timespec deadline;
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &deadline) != 0) {
        return errno;
    }
    deadline.tv_sec += timeout_ms / 1000;
    deadline.tv_nsec += (long)(timeout_ms % 1000) * 1000000L;
    if (deadline.tv_nsec >= 1000000000L) {
        deadline.tv_sec++;
        deadline.tv_nsec -= 1000000000L;
    }
    do {
        if (access(path, F_OK) != 0 && errno == ENOENT) {
            return 0;
        }
        if (requested_signal != 0) {
            return EINTR;
        }
        int error = clock_nanosleep(CLOCK_MONOTONIC, 0, &pause, NULL);
        if (error != 0 && error != EINTR) {
            return error;
        }
    } while (clock_gettime(CLOCK_MONOTONIC, &now) == 0
             && (now.tv_sec < deadline.tv_sec
                 || (now.tv_sec == deadline.tv_sec && now.tv_nsec < deadline.tv_nsec)));
    return ETIMEDOUT;
}

static int run_session(const char *self, const char *directory, const char *socket,
                       const char *config, unsigned index)
{
    char marker[PATH_MAX];
    char session[32];
    char command[PATH_MAX * 2];
    int length = snprintf(marker, sizeof(marker), "%s/session-%u", directory, index);
    if (length <= 0 || (size_t)length >= sizeof(marker)) {
        return ENAMETOOLONG;
    }
    length = snprintf(session, sizeof(session), "c0-%u", index);
    if (length <= 0 || (size_t)length >= sizeof(session)) {
        return ENAMETOOLONG;
    }
    length = snprintf(command, sizeof(command), "exec '%s' --signal-child '%s'", self, marker);
    if (length <= 0 || (size_t)length >= sizeof(command)) {
        return ENAMETOOLONG;
    }

    char *new_session[] = {(char *)C0_TMUX_PATH, "-S", (char *)socket, "-f", (char *)config,
                           "new-session", "-d", "-s", session, "-x", "80", "-y", "24", command, NULL};
    int error = run_command(new_session, NULL, 0);
    if (error != 0) {
        return error;
    }
    error = wait_for_text(marker, "READY", 5000);
    if (error != 0) {
        return error;
    }

    char target[64];
    length = snprintf(target, sizeof(target), "%s:0.0", session);
    if (length <= 0 || (size_t)length >= sizeof(target)) {
        return ENAMETOOLONG;
    }
    char pid_text[32] = {0};
    char *display_pid[] = {(char *)C0_TMUX_PATH, "-S", (char *)socket, "display-message", "-p",
                           "-t", target, "#{pane_pid}", NULL};
    error = run_command(display_pid, pid_text, sizeof(pid_text));
    if (error != 0) {
        return error;
    }
    char *end = NULL;
    long parsed_pid = strtol(pid_text, &end, 10);
    if (end == pid_text || parsed_pid <= 1 || parsed_pid > INT_MAX) {
        return ECHILD;
    }
    char *send_interrupt[] = {(char *)C0_TMUX_PATH, "-S", (char *)socket, "send-keys", "-t", target, "C-c", NULL};
    error = run_command(send_interrupt, NULL, 0);
    if (error != 0) {
        return error;
    }
    error = wait_for_text(marker, "SIGNAL=2", 5000);
    if (error != 0) {
        return error;
    }
    error = wait_for_process_exit((pid_t)parsed_pid, 5000);
    if (error != 0) {
        return error;
    }

    char *kill_session[] = {(char *)C0_TMUX_PATH, "-S", (char *)socket, "kill-session", "-t", session, NULL};
    return run_command(kill_session, NULL, 0);
}

int main(int argc, char **argv)
{
    if (argc == 3 && strcmp(argv[1], "--signal-child") == 0) {
        char self[PATH_MAX];
        if (realpath(argv[0], self) == NULL) {
            return fail("self-path", errno);
        }
        return signal_child(self, argv[2]);
    }
    if (argc == 3 && strcmp(argv[1], "--exec-child") == 0) {
        return exec_child(argv[2]);
    }
    if (argc != 1) {
        return fail("arguments", EINVAL);
    }
    struct sigaction action = {0};
    action.sa_handler = request_stop;
    sigemptyset(&action.sa_mask);
    const int handled_signals[] = {SIGINT, SIGTERM, SIGHUP, SIGQUIT};
    for (size_t i = 0; i < sizeof(handled_signals) / sizeof(handled_signals[0]); i++) {
        if (sigaction(handled_signals[i], &action, NULL) != 0) {
            return fail("signal-handler", errno);
        }
    }

    char self[PATH_MAX];
    if (realpath(argv[0], self) == NULL) {
        return fail("self-path", errno);
    }
    char template[] = "/tmp/c0-tmux.XXXXXX";
    char *directory = mkdtemp(template);
    if (directory == NULL) {
        return fail("temporary-directory", errno);
    }
    char socket[PATH_MAX] = {0};
    char config[PATH_MAX] = {0};
    int exit_code = 0;
    const char *failure_stage = NULL;
    int failure_error = 0;
    int server_may_exist = 0;
    int descriptors_before = 0;
    int descriptors_after = 0;
    int fd_delta = 0;
    int socket_removed = 0;
    unsigned execs = 0;
    int length = snprintf(socket, sizeof(socket), "%s/server.sock", directory);
    if (length <= 0 || (size_t)length >= sizeof(socket)) {
        failure_stage = "socket-path";
        failure_error = ENAMETOOLONG;
        goto cleanup;
    }
    length = snprintf(config, sizeof(config), "%s/tmux.conf", directory);
    if (length <= 0 || (size_t)length >= sizeof(config)) {
        failure_stage = "config-path";
        failure_error = ENAMETOOLONG;
        goto cleanup;
    }
    int error = write_config(config);
    if (error != 0) {
        failure_stage = "write-config";
        failure_error = error;
        goto cleanup;
    }

    descriptors_before = open_fd_count();
    for (unsigned i = 0; i < SESSIONS; i++) {
        if (requested_signal != 0) {
            failure_stage = "interrupted";
            failure_error = EINTR;
            goto cleanup;
        }
        server_may_exist = 1;
        error = run_session(self, directory, socket, config, i);
        if (error != 0) {
            failure_stage = "session";
            failure_error = error;
            goto cleanup;
        }
        execs++;
    }
    char *kill_server[] = {(char *)C0_TMUX_PATH, "-S", socket, "kill-server", NULL};
    error = run_command(kill_server, NULL, 0);
    if (error != 0) {
        failure_stage = "kill-server";
        failure_error = error;
        goto cleanup;
    }
    server_may_exist = 0;
    error = wait_for_path_removal(socket, 5000);
    if (error != 0) {
        failure_stage = "socket-cleanup";
        failure_error = error;
        goto cleanup;
    }
    descriptors_after = open_fd_count();
    socket_removed = access(socket, F_OK) != 0 && errno == ENOENT;
    fd_delta = descriptors_after - descriptors_before;
    if (!socket_removed || fd_delta != 0 || execs != SESSIONS) {
        failure_stage = "cleanup-check";
        failure_error = EIO;
        goto cleanup;
    }
    exit_code = 0;

cleanup:
    ;
    int server_cleaned = !server_may_exist || (access(socket, F_OK) != 0 && errno == ENOENT);
    if (server_may_exist && access(socket, F_OK) == 0) {
        char *kill_server[] = {(char *)C0_TMUX_PATH, "-S", socket, "kill-server", NULL};
        int cleanup_error = run_command(kill_server, NULL, 0);
        if (cleanup_error == 0 && wait_for_path_removal(socket, 5000) == 0) {
            server_cleaned = 1;
        } else if (failure_error == 0) {
            failure_stage = "kill-server-cleanup";
            failure_error = cleanup_error != 0 ? cleanup_error : ETIMEDOUT;
        }
    }
    int cleanup_error = 0;
    if (socket[0] != '\0' && server_cleaned && unlink(socket) != 0 && errno != ENOENT) {
        cleanup_error = errno;
    }
    if (config[0] != '\0' && unlink(config) != 0 && errno != ENOENT && cleanup_error == 0) {
        cleanup_error = errno;
    }
    for (unsigned i = 0; i < SESSIONS; i++) {
        char marker[PATH_MAX];
        length = snprintf(marker, sizeof(marker), "%s/session-%u", directory, i);
        if (length > 0 && (size_t)length < sizeof(marker)
            && unlink(marker) != 0 && errno != ENOENT && cleanup_error == 0) {
            cleanup_error = errno;
        }
        length = snprintf(marker, sizeof(marker), "%s/session-%u.exec", directory, i);
        if (length > 0 && (size_t)length < sizeof(marker)
            && unlink(marker) != 0 && errno != ENOENT && cleanup_error == 0) {
            cleanup_error = errno;
        }
    }
    if (server_cleaned && rmdir(directory) != 0 && errno != ENOENT && cleanup_error == 0) {
        cleanup_error = errno;
    }
    if (cleanup_error != 0 && failure_stage == NULL) {
        failure_stage = "workspace-cleanup";
        failure_error = cleanup_error;
    } else if (cleanup_error != 0) {
        fprintf(stderr, "C0CLEANUPFAIL error=%d\n", cleanup_error);
    }
    if (requested_signal != 0) {
        struct sigaction default_action = {0};
        default_action.sa_handler = SIG_DFL;
        sigemptyset(&default_action.sa_mask);
        sigaction((int)requested_signal, &default_action, NULL);
        sigset_t unblocked;
        sigemptyset(&unblocked);
        sigaddset(&unblocked, (int)requested_signal);
        sigprocmask(SIG_UNBLOCK, &unblocked, NULL);
        kill(getpid(), (int)requested_signal);
        return 128 + requested_signal;
    }
    if (failure_stage != NULL) {
        return fail(failure_stage, failure_error);
    }
    printf("C0PASS workload=tmux libc=%s sessions=%u cancellations=%u signals=%u fork_exec=%u fd_delta=%d socket_removed=%d\n",
           C0_LIBC, SESSIONS, SESSIONS, SESSIONS, execs, fd_delta, socket_removed);
    return exit_code;
}
