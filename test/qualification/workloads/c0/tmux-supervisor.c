// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <dirent.h>
#include <fcntl.h>
#include <limits.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/resource.h>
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

static int parse_positive_pid(const char *text, pid_t *pid_out)
{
    errno = 0;
    char *end = NULL;
    long parsed = strtol(text, &end, 10);
    if (errno != 0 || end == text || parsed <= 1 || parsed > INT_MAX) {
        return ECHILD;
    }
    while (*end == '\n' || *end == '\r' || *end == ' ' || *end == '\t') {
        end++;
    }
    if (*end != '\0') {
        return ECHILD;
    }
    *pid_out = (pid_t)parsed;
    return 0;
}

static int get_server_pid(const char *socket, pid_t *pid_out)
{
    char pid_text[32] = {0};
    char *display_server_pid[] = {(char *)C0_TMUX_PATH, "-S", (char *)socket,
                                  "display-message", "-p", "#{pid}", NULL};
    int error = run_command(display_server_pid, pid_text, sizeof(pid_text));
    if (error != 0) {
        return error;
    }
    return parse_positive_pid(pid_text, pid_out);
}

static int get_exit_empty(const char *socket, char *value, size_t value_size)
{
    char *show_option[] = {(char *)C0_TMUX_PATH, "-S", (char *)socket,
                           "show-options", "-s", "-v", "exit-empty", NULL};
    int error = run_command(show_option, value, value_size);
    if (error != 0) {
        return error;
    }
    size_t length = strlen(value);
    while (length > 0 && (value[length - 1] == '\n' || value[length - 1] == '\r')) {
        value[--length] = '\0';
    }
    return strcmp(value, "off") == 0 ? 0 : EINVAL;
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

static int count_fd_directory(const char *path, int exclude_directory_fd, int *count_out)
{
    DIR *directory = opendir(path);
    if (directory == NULL) {
        return errno;
    }
    int directory_fd = dirfd(directory);
    if (directory_fd < 0) {
        int error = errno;
        closedir(directory);
        return error;
    }
    int count = 0;
    int error = 0;
    while (1) {
        errno = 0;
        struct dirent *entry = readdir(directory);
        if (entry == NULL) {
            error = errno;
            break;
        }
        const char *digit = entry->d_name;
        if (*digit < '0' || *digit > '9') {
            continue;
        }
        unsigned long fd = 0;
        for (; *digit >= '0' && *digit <= '9'; digit++) {
            unsigned long value = (unsigned long)(*digit - '0');
            if (fd > ((unsigned long)INT_MAX - value) / 10) {
                error = EOVERFLOW;
                break;
            }
            fd = fd * 10 + value;
        }
        if (error != 0) {
            break;
        }
        if (*digit != '\0') {
            continue;
        }
        if (!exclude_directory_fd || fd != (unsigned long)directory_fd) {
            count++;
        }
    }
    if (closedir(directory) != 0 && error == 0) {
        error = errno;
    }
    if (error != 0) {
        return error;
    }
    *count_out = count;
    return 0;
}

static int check_fd_counter(void)
{
    int unused_count = 0;
    int error = count_fd_directory("/proc/self/fd/c0-missing-entry", 0, &unused_count);
    if (error != ENOENT) {
        return error == 0 ? EIO : error;
    }

    struct rlimit limit;
    if (getrlimit(RLIMIT_NOFILE, &limit) != 0) {
        return errno;
    }
    if (limit.rlim_cur <= (rlim_t)1024) {
        if (limit.rlim_max <= (rlim_t)1024) {
            return EMFILE;
        }
        limit.rlim_cur = (rlim_t)1025;
        if (setrlimit(RLIMIT_NOFILE, &limit) != 0) {
            return errno;
        }
    }

    int source_fd = open("/dev/null", O_RDONLY | O_CLOEXEC);
    if (source_fd < 0) {
        return errno;
    }
    int before = 0;
    error = count_fd_directory("/proc/self/fd", 1, &before);
    if (error != 0) {
        close(source_fd);
        return error;
    }
    int high_fd = fcntl(source_fd, F_DUPFD_CLOEXEC, 1024);
    if (high_fd < 0) {
        error = errno;
    } else if (high_fd < 1024) {
        error = EIO;
    }
    int after = 0;
    if (error == 0) {
        error = count_fd_directory("/proc/self/fd", 1, &after);
        if (error == 0 && after != before + 1) {
            error = EIO;
        }
    }
    if (high_fd >= 0 && close(high_fd) != 0 && error == 0) {
        error = errno;
    }
    int closed_count = 0;
    if (error == 0) {
        error = count_fd_directory("/proc/self/fd", 1, &closed_count);
        if (error == 0 && closed_count != before) {
            error = EIO;
        }
    }
    if (close(source_fd) != 0 && error == 0) {
        error = errno;
    }
    return error;
}

static int wait_for_stable_server_fd_count(pid_t server_pid, int expected_count, int *count_out)
{
    struct timespec pause = {.tv_sec = 0, .tv_nsec = 50000000};
    struct timespec deadline;
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &deadline) != 0) {
        return errno;
    }
    deadline.tv_sec += 5;
    unsigned stable_samples = 0;
    int previous_count = -1;
    char path[64];
    int length = snprintf(path, sizeof(path), "/proc/%ld/fd", (long)server_pid);
    if (length <= 0 || (size_t)length >= sizeof(path)) {
        return ENAMETOOLONG;
    }
    do {
        if (kill(server_pid, 0) != 0) {
            return errno;
        }
        int observed_count = 0;
        int error = count_fd_directory(path, 0, &observed_count);
        if (error != 0) {
            return error;
        }
        if (observed_count <= 0) {
            return ECHILD;
        }
        if ((expected_count < 0 && observed_count == previous_count)
            || (expected_count >= 0 && observed_count == expected_count)) {
            stable_samples++;
        } else {
            stable_samples = 0;
        }
        previous_count = observed_count;
        if (stable_samples >= 3) {
            *count_out = observed_count;
            return 0;
        }
        int sleep_error = clock_nanosleep(CLOCK_MONOTONIC, 0, &pause, NULL);
        if (sleep_error != 0 && sleep_error != EINTR) {
            return sleep_error;
        }
        if (requested_signal != 0) {
            return EINTR;
        }
    } while (clock_gettime(CLOCK_MONOTONIC, &now) == 0
             && (now.tv_sec < deadline.tv_sec
                 || (now.tv_sec == deadline.tv_sec && now.tv_nsec < deadline.tv_nsec)));
    return ETIMEDOUT;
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

static int remove_stale_socket(const char *path)
{
    struct stat status;
    if (lstat(path, &status) != 0) {
        return errno == ENOENT ? 0 : errno;
    }
    if (!S_ISSOCK(status.st_mode)) {
        return EINVAL;
    }
    if (unlink(path) != 0 && errno != ENOENT) {
        return errno;
    }
    if (lstat(path, &status) == 0) {
        return EEXIST;
    }
    return errno == ENOENT ? 0 : errno;
}

static int run_session(const char *self, const char *directory, const char *socket,
                       const char *config, unsigned index, pid_t *server_pid_out)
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
    pid_t pane_pid;
    error = parse_positive_pid(pid_text, &pane_pid);
    if (error != 0) {
        return error;
    }
    error = get_server_pid(socket, server_pid_out);
    if (error != 0) {
        return error;
    }
    error = wait_for_text(marker, "READY", 5000);
    if (error != 0) {
        return error;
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
    error = wait_for_process_exit(pane_pid, 5000);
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
    pid_t server_pid = 0;
    pid_t baseline_server_pid = 0;
    int descriptors_before = 0;
    int descriptors_after = 0;
    int fd_delta = 0;
    int server_fd_baseline = -1;
    int server_fd_after = 0;
    int server_fd_delta = 0;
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

    error = check_fd_counter();
    if (error != 0) {
        failure_stage = "fd-counter-check";
        failure_error = error;
        goto cleanup;
    }
    error = count_fd_directory("/proc/self/fd", 1, &descriptors_before);
    if (error != 0) {
        failure_stage = "fd-count-before";
        failure_error = error;
        goto cleanup;
    }
    server_may_exist = 1;
    char *start_server[] = {(char *)C0_TMUX_PATH, "-S", socket, "-f", config, "start-server", NULL};
    error = run_command(start_server, NULL, 0);
    if (error != 0) {
        failure_stage = "server-start";
        failure_error = error;
        goto cleanup;
    }
    error = get_server_pid(socket, &server_pid);
    if (error != 0) {
        failure_stage = "server-pid";
        failure_error = error;
        goto cleanup;
    }
    baseline_server_pid = server_pid;
    char exit_empty[16] = {0};
    error = get_exit_empty(socket, exit_empty, sizeof(exit_empty));
    if (error != 0) {
        failure_stage = "exit-empty";
        failure_error = error;
        goto cleanup;
    }
    error = wait_for_stable_server_fd_count(baseline_server_pid, -1, &server_fd_baseline);
    if (error != 0) {
        failure_stage = "server-fd-baseline";
        failure_error = error;
        goto cleanup;
    }
    for (unsigned i = 0; i < SESSIONS; i++) {
        if (requested_signal != 0) {
            failure_stage = "interrupted";
            failure_error = EINTR;
            goto cleanup;
        }
        pid_t session_server_pid = 0;
        error = run_session(self, directory, socket, config, i, &session_server_pid);
        if (session_server_pid > 1 && session_server_pid != baseline_server_pid) {
            server_pid = session_server_pid;
        }
        if (error != 0) {
            failure_stage = "session";
            failure_error = error;
            goto cleanup;
        }
        if (session_server_pid != baseline_server_pid) {
            failure_stage = "server-restarted";
            failure_error = ECHILD;
            goto cleanup;
        }
        error = wait_for_stable_server_fd_count(baseline_server_pid, server_fd_baseline, &server_fd_after);
        if (error != 0) {
            failure_stage = "server-fd-cleanup";
            failure_error = error;
            goto cleanup;
        }
        server_fd_delta = server_fd_after - server_fd_baseline;
        if (server_fd_delta != 0) {
            failure_stage = "server-fd-cleanup";
            failure_error = EIO;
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
    error = wait_for_process_exit(server_pid, 5000);
    if (error != 0) {
        failure_stage = "server-exit";
        failure_error = error;
        goto cleanup;
    }
    server_may_exist = 0;
    error = remove_stale_socket(socket);
    if (error != 0) {
        failure_stage = "socket-cleanup";
        failure_error = error;
        goto cleanup;
    }
    socket_removed = 1;
    error = count_fd_directory("/proc/self/fd", 1, &descriptors_after);
    if (error != 0) {
        failure_stage = "fd-count-after";
        failure_error = error;
        goto cleanup;
    }
    fd_delta = descriptors_after - descriptors_before;
    if (!socket_removed || fd_delta != 0 || server_fd_delta != 0 || execs != SESSIONS) {
        failure_stage = "cleanup-check";
        failure_error = EIO;
        goto cleanup;
    }
    exit_code = 0;

cleanup:
    ;
    int server_cleaned = !server_may_exist;
    int cleanup_error = 0;
    if (server_may_exist) {
        if (server_pid <= 1) {
            int pid_error = get_server_pid(socket, &server_pid);
            if (pid_error != 0) {
                cleanup_error = pid_error;
            }
        }
        char *kill_server[] = {(char *)C0_TMUX_PATH, "-S", socket, "kill-server", NULL};
        int kill_error = run_command(kill_server, NULL, 0);
        int exit_error = server_pid > 1 ? wait_for_process_exit(server_pid, 5000) : ECHILD;
        if (exit_error == 0) {
            server_cleaned = 1;
            server_may_exist = 0;
        } else {
            if (cleanup_error == 0) {
                cleanup_error = kill_error != 0 ? kill_error : exit_error;
            }
            if (failure_error == 0) {
                failure_stage = "server-cleanup";
                failure_error = cleanup_error;
            }
        }
    }
    if (socket[0] != '\0' && server_cleaned) {
        cleanup_error = remove_stale_socket(socket);
        if (cleanup_error == 0) {
            socket_removed = 1;
        }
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
    printf("C0PASS workload=tmux libc=%s sessions=%u cancellations=%u signals=%u fork_exec=%u fd_delta=%d server_fd_delta=%d socket_removed=%d\n",
           C0_LIBC, SESSIONS, SESSIONS, SESSIONS, execs, fd_delta, server_fd_delta, socket_removed);
    return exit_code;
}
