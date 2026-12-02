// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include "sync.h"

#include <errno.h>
#include <fcntl.h>
#include <linux/futex.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/mman.h>
#include <sys/select.h>
#include <sys/signalfd.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/timerfd.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define MAX_RESULTS 16
#define WORKER_TIMEOUT_MS 12000

struct outcome { unsigned int observed; int value[MAX_RESULTS]; };
struct sync_case { const char *id; const char *names[MAX_RESULTS]; size_t count; void (*run)(struct outcome *); };

static void observe(struct outcome *out, size_t index, bool passed) {
    out->value[index] = passed;
    out->observed |= 1u << index;
}

static void short_pause(void) {
    struct timespec delay = { .tv_nsec = 10000000 };
    nanosleep(&delay, NULL);
}

static int reap(pid_t child) {
    int status;
    for (int i = 0; i < 200; i++) {
        pid_t result = waitpid(child, &status, WNOHANG);
        if (result == child) return WIFEXITED(status) && WEXITSTATUS(status) == 0;
        if (result < 0 && errno != EINTR) return -1;
        short_pause();
    }
    kill(child, SIGKILL);
    for (int i = 0; i < 200; i++) {
        pid_t result = waitpid(child, &status, WNOHANG);
        if (result == child || (result < 0 && errno == ECHILD)) break;
        short_pause();
    }
    return -1;
}

static int futex_call(_Atomic int *addr, int operation, int value, uintptr_t argument, _Atomic int *other, int comparison) {
    return (int)syscall(SYS_futex, addr, operation, value, argument, other, comparison);
}

struct waiter { _Atomic int *word; _Atomic int ready; int operation; int result; };
static void *futex_waiter(void *argument) {
    struct waiter *waiter = argument;
    atomic_store(&waiter->ready, 1);
    struct timespec timeout = { .tv_sec = 3 };
    waiter->result = futex_call(waiter->word, waiter->operation, 0, (uintptr_t)&timeout, NULL, 0);
    return NULL;
}

static int wake_until(_Atomic int *word, int operation, int count) {
    for (int i = 0; i < 200; i++) {
        int result = futex_call(word, operation, count, 0, NULL, 0);
        if (result != 0) return result;
        short_pause();
    }
    return 0;
}

static void futex_private(struct outcome *out) {
    _Atomic int word = 0;
    struct timespec timeout = { .tv_nsec = 10000000 };
    errno = 0;
    int result = futex_call(&word, FUTEX_WAIT_PRIVATE, 1, (uintptr_t)&timeout, NULL, 0);
    observe(out, 0, result == -1 && errno == EAGAIN);
    errno = 0;
    result = futex_call(&word, FUTEX_WAIT_PRIVATE, 0, (uintptr_t)&timeout, NULL, 0);
    observe(out, 1, result == -1 && errno == ETIMEDOUT);
    struct waiter waiter = { .word = &word, .operation = FUTEX_WAIT_PRIVATE };
    pthread_t thread;
    if (pthread_create(&thread, NULL, futex_waiter, &waiter)) return;
    while (!atomic_load(&waiter.ready)) short_pause();
    result = wake_until(&word, FUTEX_WAKE_PRIVATE, 1);
    observe(out, 2, result == 1);
    if (!pthread_join(thread, NULL)) observe(out, 3, waiter.result == 0);
}

static void futex_shared(struct outcome *out) {
    _Atomic int *word = mmap(NULL, sizeof(*word), PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    if (word == MAP_FAILED) return;
    atomic_init(word, 0);
    int ready[2];
    if (pipe(ready)) { munmap(word, sizeof(*word)); return; }
    pid_t child = fork();
    if (!child) {
        close(ready[0]);
        if (write(ready[1], "r", 1) != 1) _exit(2);
        struct timespec timeout = { .tv_sec = 3 };
        _exit(futex_call(word, FUTEX_WAIT, 0, (uintptr_t)&timeout, NULL, 0) == 0 ? 0 : 3);
    }
    close(ready[1]);
    if (child > 0) {
        char byte;
        if (read(ready[0], &byte, 1) == 1) {
            int result = wake_until(word, FUTEX_WAKE, 1);
            observe(out, 0, result == 1);
        }
        int status = reap(child);
        if (status >= 0) observe(out, 1, status == 1);
    }
    close(ready[0]);
    munmap(word, sizeof(*word));
}

static void futex_requeue(struct outcome *out) {
    _Atomic int source = 0, target = 0;
    struct waiter waiter = { .word = &source, .operation = FUTEX_WAIT_PRIVATE };
    pthread_t thread;
    errno = 0;
    int result = futex_call(&source, FUTEX_CMP_REQUEUE_PRIVATE, 0, 1, &target, 1);
    observe(out, 0, result == -1 && errno == EAGAIN);
    if (pthread_create(&thread, NULL, futex_waiter, &waiter)) return;
    while (!atomic_load(&waiter.ready)) short_pause();
    result = 0;
    for (int i = 0; i < 200 && result == 0; i++) {
        result = futex_call(&source, FUTEX_CMP_REQUEUE_PRIVATE, 0, 1, &target, 0);
        if (!result) short_pause();
    }
    observe(out, 1, result == 1);
    if (result == 1) observe(out, 2, futex_call(&source, FUTEX_WAKE_PRIVATE, 1, 0, NULL, 0) == 0);
    result = wake_until(&target, FUTEX_WAKE_PRIVATE, 1);
    observe(out, 3, result == 1);
    if (!pthread_join(thread, NULL)) observe(out, 4, waiter.result == 0);
}

static void *robust_owner(void *argument) {
    pthread_mutex_t *mutex = argument;
    return (void *)(intptr_t)pthread_mutex_lock(mutex);
}

static void futex_robust(struct outcome *out) {
    pthread_mutexattr_t attr;
    pthread_mutex_t mutex;
    pthread_t owner;
    if (pthread_mutexattr_init(&attr)) return;
    if (pthread_mutexattr_setrobust(&attr, PTHREAD_MUTEX_ROBUST)) { pthread_mutexattr_destroy(&attr); return; }
    int initialized = pthread_mutex_init(&mutex, &attr);
    pthread_mutexattr_destroy(&attr);
    if (initialized) return;
    if (!pthread_create(&owner, NULL, robust_owner, &mutex)) {
        void *status;
        if (!pthread_join(owner, &status) && status == NULL) {
            int result = pthread_mutex_lock(&mutex);
            observe(out, 0, result == EOWNERDEAD);
            if (result == EOWNERDEAD) {
                observe(out, 1, pthread_mutex_consistent(&mutex) == 0);
                observe(out, 2, pthread_mutex_unlock(&mutex) == 0);
                result = pthread_mutex_lock(&mutex);
                observe(out, 3, result == 0);
                if (!result) pthread_mutex_unlock(&mutex);
            } else if (!result) pthread_mutex_unlock(&mutex);
        }
    }
    pthread_mutex_destroy(&mutex);
}

static volatile sig_atomic_t signal_seen;
static void handle_signal(int signal_number) { (void)signal_number; signal_seen = 1; }

static void signal_read(struct outcome *out, size_t index, bool restart, bool poll_wait) {
    int descriptors[2];
    if (pipe(descriptors)) return;
    struct sigaction action = {0}, previous;
    action.sa_handler = handle_signal;
    action.sa_flags = restart ? SA_RESTART : 0;
    sigemptyset(&action.sa_mask);
    if (sigaction(SIGUSR1, &action, &previous)) { close(descriptors[0]); close(descriptors[1]); return; }
    signal_seen = 0;
    pid_t parent = getpid();
    pid_t child = fork();
    if (!child) {
        close(descriptors[0]);
        struct timespec delay = { .tv_nsec = 50000000 };
        for (int i = 0; i < 10; i++) {
            nanosleep(&delay, NULL);
            if (kill(parent, SIGUSR1)) _exit(1);
        }
        nanosleep(&delay, NULL);
        _exit(write(descriptors[1], "x", 1) == 1 ? 0 : 2);
    }
    close(descriptors[1]);
    if (child > 0) {
        char byte = 0;
        errno = 0;
        ssize_t result;
        if (poll_wait) {
            struct pollfd descriptor = { .fd = descriptors[0], .events = POLLIN };
            result = poll(&descriptor, 1, 3000);
        } else {
            result = read(descriptors[0], &byte, 1);
        }
        int read_error = errno;
        observe(out, index, signal_seen && (!poll_wait && restart ? result == 1 && byte == 'x' : result == -1 && read_error == EINTR));
        int status = reap(child);
        if (status >= 0) observe(out, index + 1, status == 1);
    }
    close(descriptors[0]);
    sigaction(SIGUSR1, &previous, NULL);
}

static void signals_restart(struct outcome *out) {
    signal_read(out, 0, false, false);
    signal_read(out, 2, true, false);
    signal_read(out, 4, true, true);
}

static void poll_modes(struct outcome *out) {
    int descriptors[2];
    if (pipe2(descriptors, O_NONBLOCK | O_CLOEXEC)) return;
    struct pollfd pollfd = { .fd = descriptors[0], .events = POLLIN };
    observe(out, 0, poll(&pollfd, 1, 0) == 0);
    fd_set set;
    FD_ZERO(&set); FD_SET(descriptors[0], &set);
    struct timeval timeout = {0};
    observe(out, 1, select(descriptors[0] + 1, &set, NULL, NULL, &timeout) == 0);
    int epollfd = epoll_create1(EPOLL_CLOEXEC);
    if (epollfd < 0) goto done;
    struct epoll_event registration = { .events = EPOLLIN, .data.u64 = 41 }, event;
    if (epoll_ctl(epollfd, EPOLL_CTL_ADD, descriptors[0], &registration)) goto done_epoll;
    if (write(descriptors[1], "ab", 2) != 2) goto done_epoll;
    pollfd.revents = 0;
    observe(out, 2, poll(&pollfd, 1, 0) == 1 && (pollfd.revents & POLLIN));
    FD_ZERO(&set); FD_SET(descriptors[0], &set); timeout = (struct timeval){0};
    observe(out, 3, select(descriptors[0] + 1, &set, NULL, NULL, &timeout) == 1 && FD_ISSET(descriptors[0], &set));
    int first = epoll_wait(epollfd, &event, 1, 0);
    bool first_valid = first == 1 && (event.events & EPOLLIN) && event.data.u64 == 41;
    int second = epoll_wait(epollfd, &event, 1, 0);
    observe(out, 4, first_valid && second == 1 && (event.events & EPOLLIN));
    registration.events = EPOLLIN | EPOLLET;
    if (epoll_ctl(epollfd, EPOLL_CTL_MOD, descriptors[0], &registration)) goto done_epoll;
    first = epoll_wait(epollfd, &event, 1, 0);
    second = epoll_wait(epollfd, &event, 1, 0);
    observe(out, 5, first == 1 && second == 0);
    registration.events = EPOLLIN | EPOLLONESHOT;
    if (epoll_ctl(epollfd, EPOLL_CTL_MOD, descriptors[0], &registration)) goto done_epoll;
    first = epoll_wait(epollfd, &event, 1, 0);
    second = epoll_wait(epollfd, &event, 1, 0);
    observe(out, 6, first == 1 && second == 0);
    if (epoll_ctl(epollfd, EPOLL_CTL_MOD, descriptors[0], &registration)) goto done_epoll;
    observe(out, 7, epoll_wait(epollfd, &event, 1, 0) == 1);
    char buffer[2];
    if (read(descriptors[0], buffer, sizeof(buffer)) != 2) goto done_epoll;
    close(descriptors[1]); descriptors[1] = -1;
    pollfd.revents = 0;
    observe(out, 8, poll(&pollfd, 1, 0) == 1 && (pollfd.revents & POLLHUP));
    observe(out, 9, read(descriptors[0], buffer, sizeof(buffer)) == 0);
done_epoll:
    close(epollfd);
done:
    close(descriptors[0]);
    if (descriptors[1] >= 0) close(descriptors[1]);
}

static void event_signal_timer(struct outcome *out) {
    int event = eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC);
    if (event >= 0) {
        uint64_t count = 0, increment = 3;
        errno = 0;
        ssize_t got = read(event, &count, sizeof(count));
        observe(out, 0, got == -1 && errno == EAGAIN);
        if (write(event, &increment, sizeof(increment)) == sizeof(increment)) {
            got = read(event, &count, sizeof(count));
            observe(out, 1, got == sizeof(count) && count == 3);
        }
        close(event);
    }
    event = eventfd(2, EFD_SEMAPHORE | EFD_NONBLOCK | EFD_CLOEXEC);
    if (event >= 0) {
        uint64_t first = 0, second = 0;
        ssize_t a = read(event, &first, sizeof(first));
        ssize_t b = read(event, &second, sizeof(second));
        observe(out, 2, a == sizeof(first) && b == sizeof(second) && first == 1 && second == 1);
        close(event);
    }
    sigset_t mask, oldmask;
    sigemptyset(&mask); sigaddset(&mask, SIGUSR2);
    if (sigprocmask(SIG_BLOCK, &mask, &oldmask) == 0) {
        int descriptor = signalfd(-1, &mask, SFD_NONBLOCK | SFD_CLOEXEC);
        if (descriptor >= 0) {
            if (kill(getpid(), SIGUSR2) == 0) {
                struct signalfd_siginfo info;
                struct pollfd ready = { .fd = descriptor, .events = POLLIN };
                if (poll(&ready, 1, 1000) > 0) {
                    ssize_t got = read(descriptor, &info, sizeof(info));
                    observe(out, 3, got == sizeof(info) && info.ssi_signo == SIGUSR2 && info.ssi_pid == (uint32_t)getpid());
                }
            }
            close(descriptor);
        }
        sigprocmask(SIG_SETMASK, &oldmask, NULL);
    }
    int timer = timerfd_create(CLOCK_MONOTONIC, TFD_NONBLOCK | TFD_CLOEXEC);
    if (timer >= 0) {
        struct itimerspec armed = { .it_value = { .tv_nsec = 10000000 } };
        if (!timerfd_settime(timer, 0, &armed, NULL)) {
            struct pollfd ready = { .fd = timer, .events = POLLIN };
            int result = poll(&ready, 1, 2000);
            observe(out, 4, result == 1 && (ready.revents & POLLIN));
            if (result == 1) {
                uint64_t expirations = 0;
                ssize_t got = read(timer, &expirations, sizeof(expirations));
                observe(out, 5, got == sizeof(expirations) && expirations == 1);
            }
        }
        close(timer);
    }
}

static void rights(struct outcome *out) {
    int sockets[2], pipefd[2];
    if (socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, sockets)) return;
    if (pipe2(pipefd, O_CLOEXEC)) { close(sockets[0]); close(sockets[1]); return; }
    char payload = 'r';
    struct iovec iov = { .iov_base = &payload, .iov_len = 1 };
    union { struct cmsghdr align; char bytes[CMSG_SPACE(sizeof(int))]; } control = {0};
    struct msghdr message = { .msg_iov = &iov, .msg_iovlen = 1, .msg_control = control.bytes, .msg_controllen = sizeof(control.bytes) };
    struct cmsghdr *header = CMSG_FIRSTHDR(&message);
    header->cmsg_level = SOL_SOCKET; header->cmsg_type = SCM_RIGHTS; header->cmsg_len = CMSG_LEN(sizeof(int));
    memcpy(CMSG_DATA(header), &pipefd[0], sizeof(int));
    ssize_t sent = sendmsg(sockets[0], &message, 0);
    observe(out, 0, sent == 1);
    if (sent == 1) {
        memset(&control, 0, sizeof(control)); payload = 0;
        message.msg_controllen = sizeof(control.bytes);
        ssize_t received = recvmsg(sockets[1], &message, MSG_CMSG_CLOEXEC);
        header = CMSG_FIRSTHDR(&message);
        bool valid = received == 1 && payload == 'r' && !(message.msg_flags & MSG_CTRUNC) && header && header->cmsg_level == SOL_SOCKET && header->cmsg_type == SCM_RIGHTS && header->cmsg_len == CMSG_LEN(sizeof(int));
        observe(out, 1, valid);
        if (valid) {
            int received_fd;
            memcpy(&received_fd, CMSG_DATA(header), sizeof(received_fd));
            int flags = fcntl(received_fd, F_GETFD);
            observe(out, 2, flags >= 0 && (flags & FD_CLOEXEC));
            if (write(pipefd[1], "z", 1) == 1) {
                char byte = 0;
                ssize_t got = read(received_fd, &byte, 1);
                observe(out, 3, got == 1 && byte == 'z');
            }
            close(received_fd);
        }
    }
    close(pipefd[0]); close(pipefd[1]); close(sockets[0]); close(sockets[1]);
}

static const struct sync_case cases[] = {
    {"sync.futex-private", {"mismatch", "timeout", "wake-count", "wait-return"}, 4, futex_private},
    {"sync.futex-shared", {"wake-count", "child-wait"}, 2, futex_shared},
    {"sync.futex-requeue", {"compare-mismatch", "requeued", "source-empty", "target-wake", "wait-return"}, 5, futex_requeue},
    {"sync.futex-robust", {"owner-dead", "consistent", "unlock", "relock"}, 4, futex_robust},
    {"sync.signals-restart", {"interrupt", "interrupt-child", "restart", "restart-child", "poll-interrupt", "poll-child"}, 6, signals_restart},
    {"sync.poll-modes", {"poll-empty", "select-empty", "poll-readable", "select-readable", "epoll-level", "epoll-edge", "epoll-oneshot", "epoll-rearm", "pipe-hangup", "pipe-eof"}, 10, poll_modes},
    {"sync.event-signal-timer", {"eventfd-empty", "eventfd-counter", "eventfd-semaphore", "signalfd-delivery", "timerfd-ready", "timerfd-expirations"}, 6, event_signal_timer},
    {"sync.scm-rights", {"send", "receive", "cloexec", "transferred-pipe"}, 4, rights},
};

static const struct sync_case *find_case(const char *id) {
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++)
        if (!strcmp(cases[i].id, id)) return &cases[i];
    return NULL;
}

bool sync_is_case(const char *case_id) { return find_case(case_id) != NULL; }

struct probe_result sync_run(const char *case_id, probe_emit_fn emit, void *context) {
    struct probe_result result = {0, PROBE_OK};
    const struct sync_case *test = find_case(case_id);
    if (!test) { result.error = PROBE_UNKNOWN_CASE; return result; }
    int descriptors[2];
    if (pipe(descriptors)) { result.error = PROBE_SETUP_FAILED; return result; }
    pid_t worker = fork();
    if (!worker) {
        close(descriptors[0]);
        if (setpgid(0, 0)) _exit(100);
        struct outcome observations = {0};
        test->run(&observations);
        ssize_t written = write(descriptors[1], &observations, sizeof(observations));
        _exit(written == sizeof(observations) ? 0 : 100);
    }
    close(descriptors[1]);
    if (worker < 0) { close(descriptors[0]); result.error = PROBE_SETUP_FAILED; return result; }
    (void)setpgid(worker, worker);
    struct outcome observations = {0};
    struct pollfd ready = { .fd = descriptors[0], .events = POLLIN };
    int polled = poll(&ready, 1, WORKER_TIMEOUT_MS);
    ssize_t received = polled > 0 ? read(descriptors[0], &observations, sizeof(observations)) : -1;
    close(descriptors[0]);
    if (received != sizeof(observations)) {
        kill(-worker, SIGKILL);
        kill(worker, SIGKILL);
    }
    siginfo_t worker_status = {0};
    for (int i = 0; i < 200; i++) {
        if (waitid(P_PID, (id_t)worker, &worker_status, WEXITED | WNOHANG | WNOWAIT) == 0 && worker_status.si_pid == worker) break;
        short_pause();
    }
    if (worker_status.si_pid != worker || worker_status.si_code != CLD_EXITED || worker_status.si_status != 0) {
        kill(-worker, SIGKILL);
        kill(worker, SIGKILL);
        result.error = PROBE_WORKER_FAILED;
    }
    int status = reap(worker);
    if (status != 1 || received != sizeof(observations)) result.error = PROBE_WORKER_FAILED;
    if (received != sizeof(observations)) memset(&observations, 0, sizeof(observations));
    for (size_t i = 0; i < test->count; i++) {
        if (!(observations.observed & (1u << i))) continue;
        struct probe_observation observation = {test->names[i], observations.value[i], observations.value[i] == 1};
        emit(context, &observation);
        result.emitted++;
    }
    bool cleanup_observed = false;
    bool children_reaped = false;
    if (getpid() == 1) {
        int child_status;
        for (int i = 0; i < 200; i++) {
            pid_t child = waitpid(-1, &child_status, WNOHANG);
            if (child > 0) continue;
            if (child < 0 && errno == ECHILD) { cleanup_observed = true; children_reaped = true; break; }
            if (child < 0 && errno != EINTR) break;
            if (!child) cleanup_observed = true;
            short_pause();
        }
    }
    if (cleanup_observed) {
        struct probe_observation cleanup = {"children-reaped", children_reaped, children_reaped};
        emit(context, &cleanup);
        result.emitted++;
    }
    if (result.error == PROBE_OK && result.emitted != test->count + 1) result.error = PROBE_INCOMPLETE;
    return result;
}
