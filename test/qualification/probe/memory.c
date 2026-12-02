// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include "memory.h"

#include <errno.h>
#include <fcntl.h>
#include <linux/membarrier.h>
#include <stdint.h>
#include <signal.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef MAP_FIXED_NOREPLACE
#define MAP_FIXED_NOREPLACE 0x100000
#endif
#ifndef F_ADD_SEALS
#define F_ADD_SEALS 1033
#define F_GET_SEALS 1034
#define F_SEAL_SEAL 0x0001
#define F_SEAL_SHRINK 0x0002
#define F_SEAL_GROW 0x0004
#define F_SEAL_WRITE 0x0008
#endif

#define PAGE_SIZE 4096
#define MAX_OBSERVATIONS 9

struct memory_outcome { unsigned int observed; long value[MAX_OBSERVATIONS]; };
struct memory_case { const char *id; const char *names[MAX_OBSERVATIONS]; const long expected[MAX_OBSERVATIONS]; size_t count; void (*run)(struct memory_outcome *); };

static void record(struct memory_outcome *out, size_t index, long value) {
    out->value[index] = value;
    out->observed |= 1u << index;
}

static void anonymous_map(struct memory_outcome *out) {
    unsigned char *page = mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE,
                               MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (page == MAP_FAILED) { record(out, 0, -1); return; }
    record(out, 0, 0);
    page[0] = 0x5a;
    record(out, 1, page[0]);
    munmap(page, PAGE_SIZE);
}

static void file_cow(struct memory_outcome *out) {
    int fd = memfd_create("qual-memory", 0);
    if (fd < 0 || ftruncate(fd, PAGE_SIZE)) { if (fd >= 0) close(fd); return; }
    unsigned char initial = 'a';
    if (pwrite(fd, &initial, 1, 0) != 1) { close(fd); return; }
    unsigned char *shared = mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    unsigned char *private = mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
    if (shared == MAP_FAILED || private == MAP_FAILED) {
        if (shared != MAP_FAILED) munmap(shared, PAGE_SIZE);
        if (private != MAP_FAILED) munmap(private, PAGE_SIZE);
        close(fd); return;
    }
    /* Dirty the private page before the fork so this check exercises private COW. */
    private[0] = 'p';
    unsigned char private_before = private[0];
    pid_t child = fork();
    if (!child) { shared[0] = 's'; private[0] = 'c'; _exit(0); }
    if (child > 0) {
        int status;
        if (waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0) {
            record(out, 0, private_before);
            record(out, 1, shared[0]);
            record(out, 2, private[0]);
        }
    }
    munmap(shared, PAGE_SIZE); munmap(private, PAGE_SIZE); close(fd);
}

static void protection_change(struct memory_outcome *out) {
    unsigned char *page = mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE,
                               MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (page == MAP_FAILED) return;
    page[0] = 0x31;
    int first = mprotect(page, PAGE_SIZE, PROT_READ);
    record(out, 0, first);
    if (!first) record(out, 1, page[0]);
    int second = mprotect(page, PAGE_SIZE, PROT_READ | PROT_WRITE);
    record(out, 2, second);
    if (!second) { page[0] = 0x42; record(out, 3, page[0]); }
    munmap(page, PAGE_SIZE);
}

static void fixed_noreplace(struct memory_outcome *out) {
    unsigned char *page = mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE,
                               MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (page == MAP_FAILED) return;
    page[0] = 0x66;
    errno = 0;
    void *duplicate = mmap(page, PAGE_SIZE, PROT_READ | PROT_WRITE,
                           MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE, -1, 0);
    int error = errno;
    record(out, 0, duplicate == MAP_FAILED ? -1 : 0);
    record(out, 1, error);
    record(out, 2, page[0]);
    if (duplicate != MAP_FAILED && duplicate != page) munmap(duplicate, PAGE_SIZE);
    munmap(page, PAGE_SIZE);
}

static void eof_sigbus(struct memory_outcome *out) {
    int fd = memfd_create("qual-eof", 0);
    if (fd < 0 || ftruncate(fd, PAGE_SIZE)) { if (fd >= 0) close(fd); return; }
    unsigned char *map = mmap(NULL, PAGE_SIZE * 2, PROT_READ, MAP_PRIVATE, fd, 0);
    if (map == MAP_FAILED) { close(fd); return; }
    pid_t child = fork();
    if (!child) { volatile unsigned char byte = map[PAGE_SIZE]; (void)byte; _exit(0); }
    if (child > 0) {
        int status;
        if (waitpid(child, &status, 0) == child && WIFSIGNALED(status)) record(out, 0, WTERMSIG(status));
    }
    munmap(map, PAGE_SIZE * 2); close(fd);
}

static void memfd_seals(struct memory_outcome *out) {
    int fd = memfd_create("qual-seals", MFD_ALLOW_SEALING);
    if (fd < 0) return;
    int sealed = fcntl(fd, F_ADD_SEALS, F_SEAL_WRITE | F_SEAL_GROW | F_SEAL_SHRINK);
    record(out, 0, sealed);
    errno = 0;
    ssize_t wrote = pwrite(fd, "x", 1, 0);
    int write_error = errno;
    record(out, 1, wrote);
    record(out, 2, write_error);
    errno = 0;
    int resized = ftruncate(fd, 1);
    int resize_error = errno;
    record(out, 3, resized);
    record(out, 4, resize_error);
    int mask = fcntl(fd, F_GET_SEALS);
    record(out, 5, mask);
    int add_seal = fcntl(fd, F_ADD_SEALS, F_SEAL_SEAL);
    record(out, 6, add_seal);
    errno = 0;
    int after = fcntl(fd, F_ADD_SEALS, F_SEAL_FUTURE_WRITE);
    int after_error = errno;
    record(out, 7, after);
    record(out, 8, after_error);
    close(fd);
}

static void mincore_page(struct memory_outcome *out) {
    unsigned char *page = mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE,
                               MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (page == MAP_FAILED) return;
    page[0] = 0x77;
    unsigned char residency = 0;
    int result = mincore(page, PAGE_SIZE, &residency);
    record(out, 0, result);
    if (!result) record(out, 1, residency & 1);
    munmap(page, PAGE_SIZE);
}

static void bounded_mlock(struct memory_outcome *out) {
    void *page = mmap(NULL, PAGE_SIZE, PROT_READ | PROT_WRITE,
                      MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (page == MAP_FAILED) return;
    int locked = mlock(page, PAGE_SIZE);
    record(out, 0, locked);
    int unlocked = munlock(page, PAGE_SIZE);
    record(out, 1, unlocked);
    munmap(page, PAGE_SIZE);
}

static void membarrier_private(struct memory_outcome *out) {
    long query = syscall(SYS_membarrier, MEMBARRIER_CMD_QUERY, 0, 0);
    long required = MEMBARRIER_CMD_PRIVATE_EXPEDITED | MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED;
    record(out, 0, query < 0 ? query : query & required);
    long registered = syscall(SYS_membarrier, MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED, 0, 0);
    record(out, 1, registered);
    long barrier = registered == 0 ? syscall(SYS_membarrier, MEMBARRIER_CMD_PRIVATE_EXPEDITED, 0, 0) : -1;
    record(out, 2, barrier);
}

static const struct memory_case cases[] = {
    {"memory.anonymous", {"map-result", "byte"}, {0, 90}, 2, anonymous_map},
    {"memory.file-cow", {"private-before", "shared-byte", "private-after"}, {'p', 's', 'p'}, 3, file_cow},
    {"memory.mprotect", {"read-protect", "read-byte", "write-protect", "write-byte"}, {0, 49, 0, 66}, 4, protection_change},
    {"memory.fixed-noreplace", {"result", "errno", "original-byte"}, {-1, EEXIST, 102}, 3, fixed_noreplace},
    {"memory.eof-sigbus", {"signal"}, {SIGBUS}, 1, eof_sigbus},
    {"memory.memfd-seals", {"add-seals", "write-result", "write-errno", "resize-result", "resize-errno", "seal-mask", "seal-seal", "after-seal-result", "after-seal-errno"}, {0, -1, EPERM, -1, EPERM, 14, 0, -1, EPERM}, 9, memfd_seals},
    {"memory.mincore", {"result", "resident"}, {0, 1}, 2, mincore_page},
    {"memory.mlock", {"lock", "unlock"}, {0, 0}, 2, bounded_mlock},
    {"memory.membarrier", {"query-capability-mask", "register", "barrier"}, {MEMBARRIER_CMD_PRIVATE_EXPEDITED | MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED, 0, 0}, 3, membarrier_private},
};

static const struct memory_case *find_case(const char *id) {
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++)
        if (!strcmp(id, cases[i].id)) return &cases[i];
    return NULL;
}

bool memory_is_case(const char *case_id) { return find_case(case_id) != NULL; }

struct probe_result memory_run(const char *case_id, probe_emit_fn emit, void *context) {
    struct probe_result result = {0, PROBE_OK};
    const struct memory_case *test = find_case(case_id);
    if (!test) { result.error = PROBE_UNKNOWN_CASE; return result; }
    struct memory_outcome outcome = {0};
    test->run(&outcome);
    for (size_t i = 0; i < test->count; i++) {
        if (!(outcome.observed & (1u << i))) { result.error = PROBE_INCOMPLETE; return result; }
        struct probe_observation observation = {
            .name = test->names[i], .value = outcome.value[i], .passed = outcome.value[i] == test->expected[i],
        };
        emit(context, &observation);
        result.emitted++;
    }
    return result;
}
