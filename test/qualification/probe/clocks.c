// SPDX-License-Identifier: MPL-2.0
#define _GNU_SOURCE
#include "clocks.h"

#include <elf.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdint.h>
#include <string.h>
#include <sys/auxv.h>
#include <sys/random.h>
#include <sys/syscall.h>
#include <sys/timerfd.h>
#include <sys/timex.h>
#include <time.h>
#include <unistd.h>

#define NS_PER_SECOND 1000000000LL
#define CLOCK_TOLERANCE_NS 100000000LL

struct clock_stream { probe_emit_fn emit; void *context; size_t count; };

static void check(struct clock_stream *stream, const char *name, bool passed) {
    struct probe_observation observation = {name, passed, passed};
    stream->emit(stream->context, &observation);
    stream->count++;
}

static int64_t ns(struct timespec value) {
    return (int64_t)value.tv_sec * NS_PER_SECOND + value.tv_nsec;
}

static bool valid(struct timespec value) {
    return value.tv_sec >= 0 && value.tv_nsec >= 0 && value.tv_nsec < NS_PER_SECOND;
}

static void clock_readings(struct clock_stream *stream) {
    const clockid_t ids[] = {CLOCK_REALTIME, CLOCK_MONOTONIC, CLOCK_BOOTTIME};
    const char *names[] = {"realtime-valid", "monotonic-valid", "boottime-valid"};
    struct timespec first[3], second[3];
    bool ok[3];
    for (size_t i = 0; i < 3; i++) {
        ok[i] = clock_gettime(ids[i], &first[i]) == 0 && valid(first[i]);
        check(stream, names[i], ok[i]);
    }
    struct timespec delay = {.tv_nsec = 20000000};
    bool slept = nanosleep(&delay, NULL) == 0;
    for (size_t i = 0; i < 3; i++)
        ok[i] = ok[i] && clock_gettime(ids[i], &second[i]) == 0 && valid(second[i]);
    check(stream, "clocks-advance", slept && ok[0] && ok[1] && ok[2] &&
          ns(second[0]) > ns(first[0]) && ns(second[1]) > ns(first[1]) && ns(second[2]) > ns(first[2]));
    check(stream, "boottime-not-before-monotonic", ok[1] && ok[2] && ns(second[2]) + CLOCK_TOLERANCE_NS >= ns(second[1]));
}

static int (*vdso_clock_gettime(void))(clockid_t, struct timespec *) {
    uintptr_t base = getauxval(AT_SYSINFO_EHDR);
    if (!base) return NULL;
    const Elf64_Ehdr *header = (const Elf64_Ehdr *)base;
    const Elf64_Phdr *programs = (const Elf64_Phdr *)(base + header->e_phoff);
    const Elf64_Dyn *dynamic = NULL;
    for (Elf64_Half i = 0; i < header->e_phnum; i++)
        if (programs[i].p_type == PT_DYNAMIC) dynamic = (const Elf64_Dyn *)(base + programs[i].p_vaddr);
    if (!dynamic) return NULL;
    const Elf64_Sym *symbols = NULL;
    const char *strings = NULL;
    const uint32_t *hash = NULL;
    for (const Elf64_Dyn *entry = dynamic; entry->d_tag != DT_NULL; entry++) {
        if (entry->d_tag == DT_SYMTAB) symbols = (const Elf64_Sym *)(base + entry->d_un.d_ptr);
        if (entry->d_tag == DT_STRTAB) strings = (const char *)(base + entry->d_un.d_ptr);
        if (entry->d_tag == DT_HASH) hash = (const uint32_t *)(base + entry->d_un.d_ptr);
    }
    if (!symbols || !strings || !hash) return NULL;
    for (uint32_t i = 0; i < hash[1]; i++)
        if (strcmp(strings + symbols[i].st_name, "__vdso_clock_gettime") == 0)
            return (int (*)(clockid_t, struct timespec *))(base + symbols[i].st_value);
    return NULL;
}

static void vdso_consistency(struct clock_stream *stream) {
    int (*vdso)(clockid_t, struct timespec *) = vdso_clock_gettime();
    const clockid_t ids[] = {CLOCK_REALTIME, CLOCK_MONOTONIC, CLOCK_BOOTTIME};
    const char *names[] = {"realtime-consistent", "monotonic-consistent", "boottime-consistent"};
    for (size_t i = 0; i < 3; i++) {
        struct timespec before, direct, after;
        bool ok = syscall(SYS_clock_gettime, ids[i], &before) == 0 &&
                  vdso && vdso(ids[i], &direct) == 0 &&
                  syscall(SYS_clock_gettime, ids[i], &after) == 0;
        check(stream, names[i], ok && valid(before) && valid(direct) && valid(after) &&
              ns(direct) + CLOCK_TOLERANCE_NS >= ns(before) && ns(direct) <= ns(after) + CLOCK_TOLERANCE_NS);
    }
}

static void clock_step(struct clock_stream *stream) {
    struct timespec original, mono_start, mono_end, now;
    int timer = -1;
    bool set = false, restored = false, fired = false, stepped = false;
    bool setup = clock_gettime(CLOCK_REALTIME, &original) == 0 && clock_gettime(CLOCK_MONOTONIC, &mono_start) == 0;
    if (setup) {
        timer = timerfd_create(CLOCK_REALTIME, TFD_CLOEXEC | TFD_NONBLOCK);
        struct itimerspec spec = {.it_value = original};
        spec.it_value.tv_sec += 10;
        setup = timer >= 0 && timerfd_settime(timer, TFD_TIMER_ABSTIME, &spec, NULL) == 0;
    }
    if (setup) {
        struct timespec target = original;
        target.tv_sec += 30;
        set = clock_settime(CLOCK_REALTIME, &target) == 0;
        stepped = set && clock_gettime(CLOCK_REALTIME, &now) == 0 && ns(now) >= ns(target);
        if (set) {
            struct pollfd pfd = {.fd = timer, .events = POLLIN};
            uint64_t expirations = 0;
            fired = poll(&pfd, 1, 2000) == 1 && (pfd.revents & POLLIN) &&
                    read(timer, &expirations, sizeof(expirations)) == sizeof(expirations) && expirations == 1;
            bool elapsed_known = clock_gettime(CLOCK_MONOTONIC, &mono_end) == 0;
            int64_t restored_ns = ns(original) + (elapsed_known ? ns(mono_end) - ns(mono_start) : 0);
            struct timespec target_restore = {.tv_sec = restored_ns / NS_PER_SECOND, .tv_nsec = restored_ns % NS_PER_SECOND};
            struct timespec readback, mono_after;
            restored = clock_settime(CLOCK_REALTIME, &target_restore) == 0 && elapsed_known &&
                       clock_gettime(CLOCK_REALTIME, &readback) == 0 &&
                       clock_gettime(CLOCK_MONOTONIC, &mono_after) == 0 &&
                       ns(readback) >= restored_ns &&
                       ns(readback) <= restored_ns + ns(mono_after) - ns(mono_end) + CLOCK_TOLERANCE_NS;
        }
    }
    if (timer >= 0 && close(timer) != 0) setup = false;
    check(stream, "timer-armed", setup);
    check(stream, "clock-step", stepped);
    check(stream, "absolute-timer-fired", fired);
    check(stream, "clock-restored", restored);
}

static void clock_adjust(struct clock_stream *stream) {
    struct timex original = {0}, queried = {0}, restored_state = {0};
    bool initial = adjtimex(&original) >= 0 && clock_adjtime(CLOCK_REALTIME, &queried) >= 0;
    bool consistent = initial && original.freq == queried.freq && original.status == queried.status &&
                      original.tick == queried.tick;
    struct timespec real_before = {0}, mono_before = {0}, real_after = {0}, mono_after = {0};
    bool sampled = clock_gettime(CLOCK_REALTIME, &real_before) == 0 &&
                   clock_gettime(CLOCK_MONOTONIC, &mono_before) == 0;
    struct timex forward = {.modes = ADJ_SETOFFSET | ADJ_NANO, .time = {.tv_sec = 2}};
    bool adjusted = initial && sampled && clock_adjtime(CLOCK_REALTIME, &forward) >= 0;
    bool measured = adjusted && clock_gettime(CLOCK_REALTIME, &real_after) == 0 &&
                    clock_gettime(CLOCK_MONOTONIC, &mono_after) == 0;
    int64_t effect_ns = (ns(real_after) - ns(real_before)) - (ns(mono_after) - ns(mono_before));
    bool effect = measured && effect_ns > 1900000000LL && effect_ns < 2100000000LL;
    bool restored = false;
    if (adjusted) {
        struct timex reverse = {.modes = ADJ_SETOFFSET | ADJ_NANO, .time = {.tv_sec = -2}};
        bool reversed = adjtimex(&reverse) >= 0;
        struct timex resolution = {.modes = (original.status & STA_NANO) ? ADJ_NANO : ADJ_MICRO};
        bool mode_restored = adjtimex(&resolution) >= 0;
        struct timespec real_restored = {0}, mono_restored = {0};
        bool restored_sample = clock_gettime(CLOCK_REALTIME, &real_restored) == 0 &&
                               clock_gettime(CLOCK_MONOTONIC, &mono_restored) == 0;
        int64_t remaining_ns = (ns(real_restored) - ns(real_before)) -
                               (ns(mono_restored) - ns(mono_before));
        restored = reversed && mode_restored && restored_sample &&
                   remaining_ns > -CLOCK_TOLERANCE_NS && remaining_ns < CLOCK_TOLERANCE_NS &&
                   adjtimex(&restored_state) >= 0 && restored_state.freq == original.freq &&
                   restored_state.status == original.status && restored_state.tick == original.tick;
    }
    check(stream, "state-consistent", consistent);
    check(stream, "adjustment-applied", adjusted);
    check(stream, "realtime-adjusted", effect);
    check(stream, "state-restored", restored);
}

static void devices(struct clock_stream *stream) {
    int console = open("/dev/console", O_WRONLY | O_CLOEXEC);
    bool console_ok = console >= 0 && write(console, "qualification console\n", 22) == 22;
    if (console >= 0 && close(console) != 0) console_ok = false;
    console = open("/dev/console", O_WRONLY | O_CLOEXEC);
    console_ok = console_ok && console >= 0;
    if (console >= 0 && close(console) != 0) console_ok = false;
    check(stream, "console-reopen", console_ok);
    const char *paths[] = {"/dev/random", "/dev/urandom"};
    const char *names[] = {"random-reopen", "urandom-reopen"};
    for (size_t i = 0; i < 2; i++) {
        unsigned char bytes[16];
        int fd = open(paths[i], O_RDONLY | O_NONBLOCK | O_CLOEXEC);
        bool ok = fd >= 0 && read(fd, bytes, sizeof(bytes)) == sizeof(bytes);
        if (fd >= 0 && close(fd) != 0) ok = false;
        fd = open(paths[i], O_RDONLY | O_NONBLOCK | O_CLOEXEC);
        ok = ok && fd >= 0 && read(fd, bytes, sizeof(bytes)) == sizeof(bytes);
        if (fd >= 0 && close(fd) != 0) ok = false;
        check(stream, names[i], ok);
    }
    unsigned char bytes[16];
    check(stream, "getrandom", getrandom(bytes, sizeof(bytes), 0) == sizeof(bytes));
}

static void pause_resume(struct clock_stream *stream) {
    struct timespec before = {0}, after;
    int timer = timerfd_create(CLOCK_MONOTONIC, TFD_CLOEXEC);
    bool ready = timer >= 0 && clock_gettime(CLOCK_MONOTONIC, &before) == 0;
    struct itimerspec spec = {.it_value = before};
    spec.it_value.tv_sec += 5;
    ready = ready && timerfd_settime(timer, TFD_TIMER_ABSTIME, &spec, NULL) == 0;
    check(stream, "pause-ready", ready);
    uint64_t expirations = 0;
    bool fired = ready && read(timer, &expirations, sizeof(expirations)) == sizeof(expirations) && expirations == 1;
    bool read_after = clock_gettime(CLOCK_MONOTONIC, &after) == 0;
    if (timer >= 0 && close(timer) != 0) fired = false;
    check(stream, "pause-finished", fired && read_after && ns(after) >= ns(spec.it_value));
}

struct clock_case { const char *id; void (*run)(struct clock_stream *); };
static const struct clock_case cases[] = {
    {"time.readings", clock_readings},
    {"time.vdso", vdso_consistency},
    {"time.step", clock_step},
    {"time.adjust", clock_adjust},
    {"time.devices", devices},
    {"time.pause-resume", pause_resume},
};

bool clocks_is_case(const char *case_id) {
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++)
        if (strcmp(case_id, cases[i].id) == 0) return true;
    return false;
}

struct probe_result clocks_run(const char *case_id, probe_emit_fn emit, void *context) {
    struct clock_stream stream = {emit, context, 0};
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        if (strcmp(case_id, cases[i].id) == 0) {
            cases[i].run(&stream);
            return (struct probe_result){stream.count, PROBE_OK};
        }
    }
    return (struct probe_result){0, PROBE_UNKNOWN_CASE};
}
