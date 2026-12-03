// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <limits.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#include "identity.h"

enum {
    CHILD_UID = 2101,
    CHILD_GID = 2102,
    GROUP_COUNT = 2,
    CHILD_DEADLINE_MS = 8000,
    REAP_ATTEMPTS = 100,
    KILL_ATTEMPTS = 3,
};

static const gid_t child_groups[GROUP_COUNT] = {3101, 3102};
static const char helper_option[] = "--lc41-identity-helper";

struct ids {
    uid_t users[3];
    gid_t groups[3];
};

struct credential_checks {
    bool users_match;
    bool groups_match;
    bool supplementary_match;
};

enum report_phase {
    BEFORE_EXEC = 1,
    AFTER_EXEC,
};

struct child_report {
    enum report_phase phase;
    bool inherited_root_ids;
    bool closed_child_descriptor;
    bool set_supplementary;
    bool set_groups;
    bool set_users;
    struct credential_checks credentials;
};

static bool read_ids(struct ids *ids) {
    return getresuid(&ids->users[0], &ids->users[1], &ids->users[2]) == 0 &&
           getresgid(&ids->groups[0], &ids->groups[1], &ids->groups[2]) == 0;
}

static bool users_are(const struct ids *ids, uid_t user) {
    return ids->users[0] == user && ids->users[1] == user && ids->users[2] == user;
}

static bool groups_are(const struct ids *ids, gid_t group) {
    return ids->groups[0] == group && ids->groups[1] == group && ids->groups[2] == group;
}

static bool supplementary_match(void) {
    gid_t groups[GROUP_COUNT];
    if (getgroups(GROUP_COUNT, groups) != GROUP_COUNT) return false;
    return (groups[0] == child_groups[0] && groups[1] == child_groups[1]) ||
           (groups[0] == child_groups[1] && groups[1] == child_groups[0]);
}

static struct credential_checks dropped_credentials(void) {
    struct ids observed;
    bool ids_read = read_ids(&observed);
    return (struct credential_checks){
        .users_match = ids_read && users_are(&observed, CHILD_UID),
        .groups_match = ids_read && groups_are(&observed, CHILD_GID),
        .supplementary_match = supplementary_match(),
    };
}

static bool send_report(int fd, const struct child_report *report) {
    ssize_t amount;
    do {
        amount = write(fd, report, sizeof(*report));
    } while (amount < 0 && errno == EINTR);
    return amount == sizeof(*report);
}

int identity_exec_helper(int argc, char **argv) {
    if (argc < 2 || strcmp(argv[1], helper_option) != 0) return -1;
    if (argc != 3) return 2;

    char *end;
    errno = 0;
    long fd = strtol(argv[2], &end, 10);
    if (errno != 0 || end == argv[2] || *end != '\0' || fd < 3 || fd > INT_MAX) return 2;
    const struct child_report report = {
        .phase = AFTER_EXEC,
        .credentials = dropped_credentials(),
    };
    return send_report((int)fd, &report) ? 0 : 3;
}

static int run_child(const char *self_path, int report_fd, int marker_fd) {
    struct ids inherited;
    struct child_report before = {
        .phase = BEFORE_EXEC,
        .inherited_root_ids = read_ids(&inherited) && users_are(&inherited, 0) &&
                              groups_are(&inherited, 0),
    };
    if (fcntl(marker_fd, F_GETFD) >= 0 && close(marker_fd) == 0) {
        errno = 0;
        before.closed_child_descriptor = fcntl(marker_fd, F_GETFD) == -1 && errno == EBADF;
    }
    before.set_supplementary = before.inherited_root_ids && setgroups(GROUP_COUNT, child_groups) == 0;
    before.set_groups = before.set_supplementary && setresgid(CHILD_GID, CHILD_GID, CHILD_GID) == 0;
    before.set_users = before.set_groups && setresuid(CHILD_UID, CHILD_UID, CHILD_UID) == 0;
    before.credentials = dropped_credentials();

    if (!send_report(report_fd, &before) || !before.set_users ||
        !before.credentials.users_match || !before.credentials.groups_match ||
        !before.credentials.supplementary_match) return 4;
    if (fcntl(report_fd, F_SETFD, 0) != 0) return 5;

    char descriptor[32];
    int length = snprintf(descriptor, sizeof(descriptor), "%d", report_fd);
    if (length < 0 || (size_t)length >= sizeof(descriptor)) return 5;
    char *const argv[] = {(char *)self_path, (char *)helper_option, descriptor, NULL};
    char *const env[] = {NULL};
    execve(self_path, argv, env);
    return 6;
}

static long long now_ms(void) {
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &now) != 0) return -1;
    return (long long)now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

static bool receive_report(int fd, struct child_report *report, long long deadline) {
    size_t offset = 0;
    while (offset < sizeof(*report)) {
        long long now = now_ms();
        if (now < 0 || now >= deadline) return false;
        struct pollfd input = {.fd = fd, .events = POLLIN};
        int ready = poll(&input, 1, (int)(deadline - now));
        if (ready < 0 && errno == EINTR) continue;
        if (ready <= 0 || (input.revents & POLLIN) == 0) return false;
        ssize_t amount = read(fd, (char *)report + offset, sizeof(*report) - offset);
        if (amount < 0 && errno == EINTR) continue;
        if (amount <= 0) return false;
        offset += (size_t)amount;
    }
    return true;
}

enum reap_result {
    CHILD_REAPED,
    CHILD_ABSENT,
    CHILD_PENDING,
    WAIT_FAILED,
    WAIT_EXPIRED,
};

static const struct timespec reap_pause = {.tv_nsec = 10000000};

static enum reap_result reap_once(pid_t child, int *status) {
    pid_t waited = waitpid(child, status, WNOHANG);
    if (waited == child) return CHILD_REAPED;
    if (waited == 0 || (waited < 0 && errno == EINTR)) return CHILD_PENDING;
    return errno == ECHILD ? CHILD_ABSENT : WAIT_FAILED;
}

static enum reap_result reap_until(pid_t child, int *status, long long deadline) {
    for (;;) {
        enum reap_result result = reap_once(child, status);
        if (result != CHILD_PENDING) return result;
        long long now = now_ms();
        if (now < 0 || now >= deadline) return WAIT_EXPIRED;
        if (nanosleep(&reap_pause, NULL) != 0 && errno != EINTR) return WAIT_FAILED;
    }
}

static enum reap_result terminate_and_reap(pid_t child, int *status) {
    int signal_error = 0;
    for (int attempt = 0; attempt < KILL_ATTEMPTS; attempt++) {
        signal_error = kill(child, SIGKILL) == 0 ? 0 : errno;
        if (signal_error != EINTR) break;
    }
    if (signal_error != 0 && signal_error != ESRCH) {
        fprintf(stderr, "identity: could not terminate child %ld: %s\n",
                (long)child, strerror(signal_error));
    }

    for (int attempt = 0; attempt < REAP_ATTEMPTS; attempt++) {
        enum reap_result result = reap_once(child, status);
        if (result != CHILD_PENDING) return result;
        nanosleep(&reap_pause, NULL);
    }
    return WAIT_EXPIRED;
}

static void check(probe_emit_fn emit, void *context, const char *name, bool passed) {
    const struct probe_observation observation = {
        .name = name,
        .value = passed,
        .passed = passed,
    };
    emit(context, &observation);
}

struct probe_result identity_run(const char *self_path, probe_emit_fn emit, void *context) {
    struct ids parent_before;
    bool root = read_ids(&parent_before) && users_are(&parent_before, 0) && groups_are(&parent_before, 0);
    int group_count = getgroups(0, NULL);
    if (group_count < 0) return (struct probe_result){0, PROBE_SETUP_FAILED};
    size_t stored_groups = group_count > 0 ? (size_t)group_count : 1;
    gid_t *parent_groups = malloc(2 * stored_groups * sizeof(*parent_groups));
    if (parent_groups == NULL) return (struct probe_result){0, PROBE_SETUP_FAILED};
    if (getgroups(group_count, parent_groups) != group_count) {
        free(parent_groups);
        return (struct probe_result){0, PROBE_SETUP_FAILED};
    }

    int reports[2];
    if (pipe2(reports, O_CLOEXEC) != 0) {
        free(parent_groups);
        return (struct probe_result){0, PROBE_SETUP_FAILED};
    }
    int marker = fcntl(reports[0], F_DUPFD_CLOEXEC, 3);
    long long start = now_ms();
    pid_t child = marker >= 0 && start >= 0 ? fork() : -1;
    if (child == 0) {
        close(reports[0]);
        _exit(run_child(self_path, reports[1], marker));
    }
    close(reports[1]);
    if (child < 0) {
        if (marker >= 0) close(marker);
        close(reports[0]);
        free(parent_groups);
        return (struct probe_result){0, PROBE_SETUP_FAILED};
    }

    long long deadline = start + CHILD_DEADLINE_MS;
    struct child_report before = {0}, after = {0};
    bool pre_exec = receive_report(reports[0], &before, deadline) && before.phase == BEFORE_EXEC;
    bool post_exec = pre_exec && receive_report(reports[0], &after, deadline) && after.phase == AFTER_EXEC;
    int status;
    enum reap_result child_wait = reap_until(child, &status, deadline);
    bool normal_exit = child_wait == CHILD_REAPED;
    if (child_wait == WAIT_EXPIRED || child_wait == WAIT_FAILED) {
        child_wait = terminate_and_reap(child, &status);
    }
    close(reports[0]);
    bool parent_descriptor_intact = fcntl(marker, F_GETFD) == FD_CLOEXEC;
    close(marker);
    if (child_wait != CHILD_REAPED) {
        free(parent_groups);
        return (struct probe_result){0, PROBE_WORKER_FAILED};
    }

    struct ids parent_after;
    bool parent_ids_intact = root && read_ids(&parent_after) &&
                            memcmp(parent_before.users, parent_after.users, sizeof(parent_before.users)) == 0 &&
                            memcmp(parent_before.groups, parent_after.groups, sizeof(parent_before.groups)) == 0;
    gid_t *groups_after = parent_groups + stored_groups;
    bool parent_groups_intact = getgroups(group_count, groups_after) == group_count &&
                                memcmp(parent_groups, groups_after, (size_t)group_count * sizeof(*parent_groups)) == 0;
    free(parent_groups);

    check(emit, context, "parent-root-ids", root);
    check(emit, context, "child-inherited-root-ids", pre_exec && before.inherited_root_ids);
    check(emit, context, "child-closed-descriptor", pre_exec && before.closed_child_descriptor);
    check(emit, context, "set-supplementary-groups", pre_exec && before.set_supplementary);
    check(emit, context, "set-user-ids", pre_exec && before.set_users);
    check(emit, context, "set-group-ids", pre_exec && before.set_groups);
    check(emit, context, "child-user-ids", pre_exec && before.credentials.users_match);
    check(emit, context, "child-group-ids", pre_exec && before.credentials.groups_match);
    check(emit, context, "child-supplementary-groups", pre_exec && before.credentials.supplementary_match);
    check(emit, context, "exec-user-ids", post_exec && after.credentials.users_match);
    check(emit, context, "exec-group-ids", post_exec && after.credentials.groups_match);
    check(emit, context, "exec-supplementary-groups", post_exec && after.credentials.supplementary_match);
    check(emit, context, "child-exited-and-reaped", normal_exit && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    check(emit, context, "parent-user-and-group-ids", parent_ids_intact);
    check(emit, context, "parent-supplementary-groups", parent_groups_intact);
    check(emit, context, "parent-descriptor-intact", parent_descriptor_intact);
    return (struct probe_result){16, PROBE_OK};
}
