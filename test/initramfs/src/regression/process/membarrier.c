// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE
#include <assert.h>
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define MB_PRIVATE_EXPEDITED (1 << 3)
#define MB_REGISTER_PRIVATE_EXPEDITED (1 << 4)
#define ITERATIONS 256

static long mb(int command, int flags)
{
	return syscall(SYS_membarrier, command, flags, 0);
}

static int kernel_cpu(void)
{
	unsigned int cpu;
	if (syscall(SYS_getcpu, &cpu, NULL, NULL) < 0)
		return -1;
	return (int)cpu;
}

static void *compare_cpu(void *arg)
{
	int expected = *(int *)arg;
	unsigned int cpu;
	assert(syscall(SYS_getcpu, &cpu, NULL, NULL) == 0);
	assert(cpu == (unsigned int)expected);
	assert(sched_getcpu() == expected);
	return NULL;
}

static void test_cpus(const cpu_set_t *available)
{
	for (int cpu = 0; cpu < CPU_SETSIZE; cpu++) {
		if (!CPU_ISSET(cpu, available))
			continue;
		cpu_set_t single;
		CPU_ZERO(&single);
		CPU_SET(cpu, &single);
		assert(sched_setaffinity(0, sizeof(single), &single) == 0);
		pthread_t thread;
		assert(pthread_create(&thread, NULL, compare_cpu, &cpu) == 0);
		assert(pthread_join(thread, NULL) == 0);
	}
	assert(sched_setaffinity(0, sizeof(*available), available) == 0);
}

static void require_errno(int command, int flags, int expected)
{
	errno = 0;
	assert(mb(command, flags) == -1 && errno == expected);
}

static int clone_vm_register(void *unused)
{
	(void)unused;
	return mb(MB_REGISTER_PRIVATE_EXPEDITED, 0) != 0;
}

static int clone_vm_child(void *unused)
{
	(void)unused;
	return mb(MB_PRIVATE_EXPEDITED, 0) != 0;
}

static void wait_success(pid_t child)
{
	int status;
	assert(waitpid(child, &status, 0) == child);
	assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

static pthread_barrier_t start, done;
static _Atomic int x, y, worker_result, worker_cpu;

static void *worker(void *unused)
{
	(void)unused;
	for (int i = 0; i < ITERATIONS; i++) {
		pthread_barrier_wait(&start);
		atomic_store_explicit(&worker_cpu, kernel_cpu(), memory_order_relaxed);
		atomic_store_explicit(&x, 1, memory_order_relaxed);
		__asm__ __volatile__("" ::: "memory");
		if (i & 1)
			sched_yield();
		atomic_store_explicit(&worker_result,
			atomic_load_explicit(&y, memory_order_relaxed), memory_order_relaxed);
		pthread_barrier_wait(&done);
	}
	return NULL;
}

static pthread_barrier_t registration_start;

static void *register_concurrently(void *unused)
{
	(void)unused;
	pthread_barrier_wait(&registration_start);
	assert(mb(MB_REGISTER_PRIVATE_EXPEDITED, 0) == 0);
	return NULL;
}

static void test_concurrent_registration(void)
{
	assert(pthread_barrier_init(&registration_start, NULL, 3) == 0);
	pthread_t callers[2];
	for (int i = 0; i < 2; i++)
		assert(pthread_create(&callers[i], NULL, register_concurrently, NULL) == 0);
	pthread_barrier_wait(&registration_start);
	assert(mb(MB_REGISTER_PRIVATE_EXPEDITED, 0) == 0);
	for (int i = 0; i < 2; i++)
		assert(pthread_join(callers[i], NULL) == 0);
	assert(mb(MB_PRIVATE_EXPEDITED, 0) == 0);
	assert(pthread_barrier_destroy(&registration_start) == 0);
}

static void *concurrent_barriers(void *unused)
{
	(void)unused;
	for (int i = 0; i < 64; i++)
		assert(mb(MB_PRIVATE_EXPEDITED, 0) == 0);
	return NULL;
}

int main(int argc, char **argv)
{
	if (argc == 2 && strcmp(argv[1], "exec-check") == 0) {
		require_errno(MB_PRIVATE_EXPEDITED, 0, EPERM);
		return 0;
	}
	assert((mb(0, 0) & (MB_PRIVATE_EXPEDITED | MB_REGISTER_PRIVATE_EXPEDITED)) ==
	       (MB_PRIVATE_EXPEDITED | MB_REGISTER_PRIVATE_EXPEDITED));
	require_errno(0, 1, EINVAL);
	require_errno(1 << 29, 0, EINVAL);
	require_errno(MB_PRIVATE_EXPEDITED, 0, EPERM);
	pid_t registration_child = fork();
	assert(registration_child >= 0);
	if (registration_child == 0) {
		test_concurrent_registration();
		_exit(0);
	}
	wait_success(registration_child);
	require_errno(MB_PRIVATE_EXPEDITED, 0, EPERM);
	void *stack = mmap(NULL, 1024 * 1024, PROT_READ | PROT_WRITE,
			   MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	assert(stack != MAP_FAILED);
	pid_t child = clone(clone_vm_register, (char *)stack + 1024 * 1024,
			    CLONE_VM | SIGCHLD, NULL);
	assert(child > 0);
	wait_success(child);
	assert(mb(MB_PRIVATE_EXPEDITED, 0) == 0);
	assert(mb(MB_REGISTER_PRIVATE_EXPEDITED, 0) == 0);
	assert(mb(MB_REGISTER_PRIVATE_EXPEDITED, 0) == 0);
	assert(mb(MB_PRIVATE_EXPEDITED, 0) == 0);

	child = clone(clone_vm_child, (char *)stack + 1024 * 1024,
			    CLONE_VM | SIGCHLD, NULL);
	assert(child > 0);
	wait_success(child);
	assert(munmap(stack, 1024 * 1024) == 0);
	child = fork();
	assert(child >= 0);
	if (child == 0) {
		if (mb(MB_PRIVATE_EXPEDITED, 0) != 0)
			_exit(1);
		execl(argv[0], argv[0], "exec-check", NULL);
		_exit(2);
	}
	wait_success(child);

	cpu_set_t available;
	CPU_ZERO(&available);
	long affinity_bytes = syscall(SYS_sched_getaffinity, 0, sizeof(available), &available);
	assert(affinity_bytes > 0 && (size_t)affinity_bytes <= sizeof(available));
	int allowed_cpus = CPU_COUNT(&available);
	long online_cpus = sysconf(_SC_NPROCESSORS_ONLN);
	int original_cpu = kernel_cpu();
	int libc_cpu = sched_getcpu();
	unsigned long mask0;
	memcpy(&mask0, &available, sizeof(mask0));
	printf("membarrier CPU probe: online=%ld allowed=%d affinity_bytes=%ld raw_cpu=%d libc_cpu=%d mask0=%#lx\n",
	       online_cpus, allowed_cpus, affinity_bytes, original_cpu, libc_cpu,
	       mask0);
	fflush(stdout);
	assert(original_cpu >= 0 && original_cpu < CPU_SETSIZE);
	assert(CPU_ISSET(original_cpu, &available));
	test_cpus(&available);
	original_cpu = kernel_cpu();
	assert(original_cpu >= 0 && original_cpu < CPU_SETSIZE);
	assert(CPU_ISSET(original_cpu, &available));
	int remote_cpu = -1;
	for (int cpu = 0; cpu < CPU_SETSIZE; cpu++) {
		if (cpu != original_cpu && CPU_ISSET(cpu, &available)) {
			remote_cpu = cpu;
			break;
		}
	}
	assert(allowed_cpus == 1 || remote_cpu >= 0);
	assert(pthread_barrier_init(&start, NULL, 2) == 0);
	assert(pthread_barrier_init(&done, NULL, 2) == 0);
	if (remote_cpu >= 0) {
		cpu_set_t worker_affinity;
		CPU_ZERO(&worker_affinity);
		CPU_SET(remote_cpu, &worker_affinity);
		assert(sched_setaffinity(0, sizeof(worker_affinity), &worker_affinity) == 0);
	}
	pthread_t thread;
	assert(pthread_create(&thread, NULL, worker, NULL) == 0);
	if (remote_cpu >= 0) {
		cpu_set_t caller_affinity;
		CPU_ZERO(&caller_affinity);
		CPU_SET(original_cpu, &caller_affinity);
		assert(sched_setaffinity(0, sizeof(caller_affinity), &caller_affinity) == 0);
	}
	int observed_remote_cpu = 0;
	for (int i = 0; i < ITERATIONS; i++) {
		atomic_store_explicit(&x, 0, memory_order_relaxed);
		atomic_store_explicit(&y, 0, memory_order_relaxed);
		pthread_barrier_wait(&start);
		int caller_cpu = kernel_cpu();
		atomic_store_explicit(&y, 1, memory_order_relaxed);
		assert(mb(MB_PRIVATE_EXPEDITED, 0) == 0);
		int observed = atomic_load_explicit(&x, memory_order_relaxed);
		pthread_barrier_wait(&done);
		int other_cpu = atomic_load_explicit(&worker_cpu, memory_order_relaxed);
		if (caller_cpu >= 0 && other_cpu >= 0 && caller_cpu != other_cpu)
			observed_remote_cpu = 1;
		assert(observed || atomic_load_explicit(&worker_result, memory_order_relaxed));
	}
	assert(pthread_join(thread, NULL) == 0);
	assert(sched_setaffinity(0, sizeof(available), &available) == 0);
	if (remote_cpu >= 0)
		assert(observed_remote_cpu);
	assert(pthread_barrier_destroy(&start) == 0);
	assert(pthread_barrier_destroy(&done) == 0);
	pthread_t callers[2];
	for (int i = 0; i < 2; i++)
		assert(pthread_create(&callers[i], NULL, concurrent_barriers, NULL) == 0);
	for (int i = 0; i < 64; i++)
		assert(mb(MB_PRIVATE_EXPEDITED, 0) == 0);
	for (int i = 0; i < 2; i++)
		assert(pthread_join(callers[i], NULL) == 0);
	printf("membarrier private expedited: PASS (online CPUs: %ld; allowed CPUs: %d; distinct CPUs observed: %s)\n",
	       online_cpus, allowed_cpus, observed_remote_cpu ? "yes" : "no");
	return 0;
}
