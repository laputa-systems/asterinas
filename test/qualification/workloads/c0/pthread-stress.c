// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <errno.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

#ifndef C0_LIBC
#error C0_LIBC must name the libc selected by the Nix lane
#endif

enum {
    WORKERS = 8,
    ITERATIONS = 2000,
};

static pthread_mutex_t gate_mutex = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t gate_condition = PTHREAD_COND_INITIALIZER;
static pthread_mutex_t count_mutex = PTHREAD_MUTEX_INITIALIZER;
static unsigned ready_count;
static unsigned completed_count;
static int released;
static uint64_t counter;

static int fail(const char *stage, int error)
{
    fprintf(stderr, "C0FAIL workload=pthread stage=%s error=%d\n", stage, error);
    return 1;
}

static void *increment_worker(void *unused)
{
    (void)unused;
    int error = pthread_mutex_lock(&gate_mutex);
    if (error != 0) {
        return (void *)(uintptr_t)error;
    }
    ready_count++;
    pthread_cond_broadcast(&gate_condition);
    while (!released) {
        error = pthread_cond_wait(&gate_condition, &gate_mutex);
        if (error != 0) {
            pthread_mutex_unlock(&gate_mutex);
            return (void *)(uintptr_t)error;
        }
    }
    error = pthread_mutex_unlock(&gate_mutex);
    if (error != 0) {
        return (void *)(uintptr_t)error;
    }

    for (unsigned i = 0; i < ITERATIONS; i++) {
        error = pthread_mutex_lock(&count_mutex);
        if (error != 0) {
            return (void *)(uintptr_t)error;
        }
        counter++;
        error = pthread_mutex_unlock(&count_mutex);
        if (error != 0) {
            return (void *)(uintptr_t)error;
        }
    }

    error = pthread_mutex_lock(&gate_mutex);
    if (error != 0) {
        return (void *)(uintptr_t)error;
    }
    completed_count++;
    pthread_cond_broadcast(&gate_condition);
    error = pthread_mutex_unlock(&gate_mutex);
    return (void *)(uintptr_t)error;
}

static void *die_with_robust_lock(void *unused)
{
    pthread_mutex_t *mutex = unused;
    int error = pthread_mutex_lock(mutex);
    return (void *)(uintptr_t)error;
}

int main(void)
{
    pthread_t workers[WORKERS];
    unsigned created = 0;
    for (; created < WORKERS; created++) {
        int error = pthread_create(&workers[created], NULL, increment_worker, NULL);
        if (error != 0) {
            break;
        }
    }

    int error = pthread_mutex_lock(&gate_mutex);
    if (error != 0) {
        return fail("gate-lock", error);
    }
    while (ready_count < created) {
        error = pthread_cond_wait(&gate_condition, &gate_mutex);
        if (error != 0) {
            pthread_mutex_unlock(&gate_mutex);
            return fail("ready-wait", error);
        }
    }
    released = 1;
    pthread_cond_broadcast(&gate_condition);
    error = pthread_mutex_unlock(&gate_mutex);
    if (error != 0) {
        return fail("gate-unlock", error);
    }

    int worker_error = created == WORKERS ? 0 : EAGAIN;
    for (unsigned i = 0; i < created; i++) {
        void *result = NULL;
        error = pthread_join(workers[i], &result);
        if (error != 0 && worker_error == 0) {
            worker_error = error;
        }
        if (result != NULL && worker_error == 0) {
            worker_error = (int)(uintptr_t)result;
        }
    }
    if (worker_error != 0) {
        return fail("worker", worker_error);
    }

    pthread_mutexattr_t attributes;
    error = pthread_mutexattr_init(&attributes);
    if (error != 0) {
        return fail("robust-attr-init", error);
    }
    error = pthread_mutexattr_setrobust(&attributes, PTHREAD_MUTEX_ROBUST);
    if (error != 0) {
        pthread_mutexattr_destroy(&attributes);
        return fail("robust-attr", error);
    }
    pthread_mutex_t robust_mutex;
    error = pthread_mutex_init(&robust_mutex, &attributes);
    pthread_mutexattr_destroy(&attributes);
    if (error != 0) {
        return fail("robust-init", error);
    }
    pthread_t owner;
    error = pthread_create(&owner, NULL, die_with_robust_lock, &robust_mutex);
    if (error != 0) {
        pthread_mutex_destroy(&robust_mutex);
        return fail("robust-owner-create", error);
    }
    void *owner_result = NULL;
    error = pthread_join(owner, &owner_result);
    if (error != 0 || owner_result != NULL) {
        pthread_mutex_destroy(&robust_mutex);
        return fail("robust-owner-join", error != 0 ? error : (int)(uintptr_t)owner_result);
    }
    error = pthread_mutex_lock(&robust_mutex);
    if (error != EOWNERDEAD) {
        pthread_mutex_destroy(&robust_mutex);
        return fail("robust-owner-death", error);
    }
    error = pthread_mutex_consistent(&robust_mutex);
    if (error == 0) {
        error = pthread_mutex_unlock(&robust_mutex);
    }
    int destroy_error = pthread_mutex_destroy(&robust_mutex);
    if (error != 0 || destroy_error != 0) {
        return fail("robust-recovery", error != 0 ? error : destroy_error);
    }

    uint64_t expected = (uint64_t)WORKERS * ITERATIONS;
    if (created != WORKERS || ready_count != WORKERS || completed_count != WORKERS || counter != expected) {
        return fail("accounting", EIO);
    }
    printf("C0PASS workload=pthread libc=%s workers=%u iterations=%u created=%u ready=%u joined=%u counter=%llu robust_recovered=1\n",
           C0_LIBC, WORKERS, ITERATIONS, created, ready_count, completed_count,
           (unsigned long long)counter);
    return 0;
}
