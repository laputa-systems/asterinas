// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include "apps.h"

#include <ctype.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define OUTPUT_LIMIT 4096
#define MAX_FIELDS 10

struct field {
    const char *key;
    const char *subtest;
    const char *assertion;
    enum apps_value_type type;
    long expected_integer;
};
struct app_case {
    const char *id;
    const char *path;
    const char *workload;
    const char *libc;
    const struct field *fields;
    size_t field_count;
    int timeout_seconds;
    bool tmux;
};

static const struct field pthread_fields[] = {
    {"libc", "libc", "name", APPS_TEXT, 0},
    {"workers", "workers", "count", APPS_INTEGER, 8},
    {"iterations", "iterations", "per_worker", APPS_INTEGER, 2000},
    {"created", "thread-create", "created", APPS_INTEGER, 8},
    {"ready", "condition-start", "ready", APPS_INTEGER, 8},
    {"joined", "thread-join", "joined", APPS_INTEGER, 8},
    {"counter", "mutex-counter", "total", APPS_INTEGER, 16000},
    {"robust_recovered", "robust-owner-death", "recovered", APPS_INTEGER, 1},
};
static const struct field tmux_fields[] = {
    {"libc", "libc", "name", APPS_TEXT, 0},
    {"sessions", "tmux-sessions", "count", APPS_INTEGER, 8},
    {"cancellations", "cancellation", "count", APPS_INTEGER, 8},
    {"signals", "signal-delivery", "count", APPS_INTEGER, 8},
    {"fork_exec", "fork-exec", "count", APPS_INTEGER, 8},
    {"fd_delta", "fd-cleanup", "delta", APPS_INTEGER, 0},
    {"server_fd_delta", "server-fd-cleanup", "delta", APPS_INTEGER, 0},
    {"socket_removed", "server-cleanup", "socket_removed", APPS_INTEGER, 1},
};
static const struct app_case cases[] = {
    {"process.apps-pthread-glibc", "/qual/apps/c0-pthread-glibc", "pthread", "glibc", pthread_fields, 8, 80, false},
    {"process.apps-pthread-musl", "/qual/apps/c0-pthread-musl", "pthread", "musl", pthread_fields, 8, 80, false},
    {"process.apps-tmux-supervisor", "/qual/apps/c0-tmux-supervisor-glibc", "tmux", "glibc", tmux_fields, 8, 105, true},
};

static const struct app_case *find_case(const char *id) {
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++)
        if (!strcmp(cases[i].id, id)) return &cases[i];
    return NULL;
}

bool apps_is_case(const char *case_id) { return find_case(case_id) != NULL; }

static int make_directory(const char *path, mode_t mode) {
    if (mkdir(path, mode) == 0) return 0;
    if (errno != EEXIST) return -1;
    struct stat status;
    if (stat(path, &status) || !S_ISDIR(status.st_mode)) { errno = ENOTDIR; return -1; }
    return 0;
}

static int setup_tmux(bool *mounted, bool *linked) {
    if (make_directory("/tmp", 01777) || chmod("/tmp", 01777) || make_directory("/dev/pts", 0755)) return -1;
    if (mount("devpts", "/dev/pts", "devpts", 0, NULL)) return -1;
    *mounted = true;
    if (chmod("/dev/pts/ptmx", 0666)) return -1;
    if (symlink("pts/ptmx", "/dev/ptmx")) return -1;
    *linked = true;
    if (setenv("TERM", "xterm", 1) || setenv("TERMINFO", "/share/terminfo", 1) ||
        setenv("HOME", "/", 1) || setenv("PATH", "/bin", 1) || setenv("SHELL", "/bin/sh", 1)) return -1;
    return 0;
}

static bool cleanup_tmux(bool mounted, bool linked) {
    bool clean = true;
    if (linked && unlink("/dev/ptmx")) clean = false;
    if (mounted && umount("/dev/pts")) clean = false;
    return clean;
}

static bool parse_result(char *output, const struct app_case *test, apps_emit_fn emit, void *context, size_t *emitted) {
    struct parsed_value { long integer; char *text; } values[MAX_FIELDS] = {0};
    unsigned seen = 0;
    bool workload_seen = false;
    char *newline = strchr(output, '\n');
    if (!newline || newline[1] || newline == output) return false;
    *newline = '\0';
    char *save = NULL;
    char *token = strtok_r(output, " ", &save);
    if (!token || strcmp(token, "C0PASS")) return false;
    while ((token = strtok_r(NULL, " ", &save)) != NULL) {
        char *equals = strchr(token, '=');
        if (!equals || equals == token || !equals[1]) return false;
        *equals++ = '\0';
        if (!strcmp(token, "workload")) {
            if (workload_seen || strcmp(equals, test->workload)) return false;
            workload_seen = true;
            continue;
        }
        size_t index;
        for (index = 0; index < test->field_count; index++)
            if (!strcmp(token, test->fields[index].key)) break;
        if (index == test->field_count || (seen & (1u << index))) return false;
        seen |= 1u << index;
        if (test->fields[index].type == APPS_TEXT) {
            for (const unsigned char *p = (const unsigned char *)equals; *p; p++)
                if (!isalnum(*p) && *p != '-' && *p != '_') return false;
            values[index].text = equals;
        } else {
            char *end;
            errno = 0;
            long number = strtol(equals, &end, 10);
            if (errno || *end) return false;
            values[index].integer = number;
        }
    }
    if (!workload_seen || seen != (1u << test->field_count) - 1) return false;
    for (size_t i = 0; i < test->field_count; i++) {
        const struct field *field = &test->fields[i];
        struct apps_observation observation = {
            .name = field->subtest, .assertion = field->assertion, .type = field->type,
            .integer = values[i].integer, .text = values[i].text,
            .passed = field->type == APPS_TEXT ? !strcmp(values[i].text, test->libc) : values[i].integer == field->expected_integer,
        };
        emit(context, &observation);
        (*emitted)++;
    }
    return true;
}

static double monotonic_seconds(void) {
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &now)) return -1;
    return (double)now.tv_sec + (double)now.tv_nsec / 1000000000.0;
}

static bool reap_children(bool aborting) {
    if (aborting) {
        kill(-1, SIGTERM);
    }
    double start = monotonic_seconds();
    if (start < 0) return false;
    bool interrupted = aborting;
    bool killed = false;
    for (;;) {
        int status;
        pid_t child = waitpid(-1, &status, WNOHANG);
        if (child > 0) continue;
        if (child < 0 && errno == ECHILD) return !interrupted;
        if (child < 0 && errno != EINTR) return false;
        double now = monotonic_seconds();
        if (now < 0 || now - start >= 4) return false;
        if (now - start >= 1 && !killed) {
            interrupted = true;
            kill(-1, SIGKILL);
            killed = true;
        }
        struct timespec delay = { .tv_nsec = 10000000 };
        nanosleep(&delay, NULL);
    }
}

struct probe_result apps_run(const char *case_id, apps_emit_fn emit, void *context) {
    struct probe_result result = {0, PROBE_OK};
    const struct app_case *test = find_case(case_id);
    if (!test) { result.error = PROBE_UNKNOWN_CASE; return result; }
    if (getpid() != 1) {
        fprintf(stderr, "qual-apps: PID 1 required for descendant cleanup\n");
        result.error = PROBE_SETUP_FAILED;
        return result;
    }
    bool mounted = false, linked = false;
    if (test->tmux && setup_tmux(&mounted, &linked)) {
        fprintf(stderr, "qual-apps: tmux environment: %s\n", strerror(errno));
        if (!cleanup_tmux(mounted, linked)) fprintf(stderr, "qual-apps: tmux environment cleanup failed\n");
        result.error = PROBE_SETUP_FAILED;
        return result;
    }
    int descriptors[2];
    if (pipe(descriptors)) {
        fprintf(stderr, "qual-apps: pipe: %s\n", strerror(errno));
        if (!cleanup_tmux(mounted, linked)) fprintf(stderr, "qual-apps: tmux environment cleanup failed\n");
        result.error = PROBE_SETUP_FAILED;
        return result;
    }
    double start = monotonic_seconds();
    if (start < 0) {
        fprintf(stderr, "qual-apps: clock: %s\n", strerror(errno));
        close(descriptors[0]); close(descriptors[1]);
        if (!cleanup_tmux(mounted, linked)) fprintf(stderr, "qual-apps: tmux environment cleanup failed\n");
        result.error = PROBE_SETUP_FAILED;
        return result;
    }
    pid_t child = fork();
    if (!child) {
        close(descriptors[0]);
        if (dup2(descriptors[1], STDOUT_FILENO) < 0) _exit(126);
        if (syscall(SYS_close_range, 3u, UINT_MAX, 0u) != 0) {
            fprintf(stderr, "qual-apps: close inherited descriptors: %s\n", strerror(errno));
            _exit(126);
        }
        execl(test->path, test->path, (char *)NULL);
        fprintf(stderr, "qual-apps: exec %s: %s\n", test->path, strerror(errno));
        _exit(127);
    }
    close(descriptors[1]);
    if (child < 0) {
        fprintf(stderr, "qual-apps: fork: %s\n", strerror(errno));
        close(descriptors[0]);
        if (!cleanup_tmux(mounted, linked)) fprintf(stderr, "qual-apps: tmux environment cleanup failed\n");
        result.error = PROBE_SETUP_FAILED;
        return result;
    }
    int flags = fcntl(descriptors[0], F_GETFL);
    bool capture_ok = flags >= 0 && fcntl(descriptors[0], F_SETFL, flags | O_NONBLOCK) == 0;
    char output[OUTPUT_LIMIT + 1];
    size_t used = 0;
    bool eof = false, exited = false;
    int status = 0;
    while (capture_ok && (!eof || !exited)) {
        double now = monotonic_seconds();
        if (now < 0 || now - start >= test->timeout_seconds) {
            fprintf(stderr, "qual-apps: workload timed out or clock failed\n");
            capture_ok = false;
            break;
        }
        if (!exited) {
            int child_status;
            pid_t waited = waitpid(-1, &child_status, WNOHANG);
            if (waited == child) {
                status = child_status;
                exited = true;
            } else if (waited > 0) {
                continue;
            } else if (waited < 0 && errno != EINTR) {
                capture_ok = false;
                break;
            }
        }
        if (!eof) {
            struct pollfd descriptor = { .fd = descriptors[0], .events = POLLIN };
            int ready = poll(&descriptor, 1, 50);
            if (ready < 0 && errno != EINTR) { capture_ok = false; break; }
            if (ready > 0) {
                char buffer[512];
                ssize_t amount = read(descriptors[0], buffer, sizeof(buffer));
                if (!amount) eof = true;
                else if (amount > 0) {
                    if (used + (size_t)amount > OUTPUT_LIMIT || memchr(buffer, '\0', (size_t)amount)) { capture_ok = false; break; }
                    memcpy(output + used, buffer, (size_t)amount);
                    used += (size_t)amount;
                } else if (errno != EAGAIN && errno != EINTR) { capture_ok = false; break; }
            }
        } else if (!exited) {
            struct timespec delay = { .tv_nsec = 10000000 };
            nanosleep(&delay, NULL);
        }
    }
    close(descriptors[0]);
    output[used] = '\0';
    bool clean = reap_children(!capture_ok || !exited || !WIFEXITED(status) || WEXITSTATUS(status));
    if (!capture_ok || !exited || !WIFEXITED(status) || WEXITSTATUS(status) || !clean) {
        fprintf(stderr, "qual-apps: workload failed, timed out, or left children\n");
        result.error = PROBE_WORKER_FAILED;
    }
    if (!cleanup_tmux(mounted, linked)) {
        fprintf(stderr, "qual-apps: tmux environment cleanup: %s\n", strerror(errno));
        result.error = PROBE_WORKER_FAILED;
    }
    if (!parse_result(output, test, emit, context, &result.emitted)) {
        fprintf(stderr, "qual-apps: malformed or incomplete workload output\n");
        if (result.error == PROBE_OK) result.error = PROBE_INCOMPLETE;
    }
    return result;
}
