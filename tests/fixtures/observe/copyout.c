/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Each first OBSERVE write owns a different page of the UFS executable.
 * Reading a guard before the call would fault the destination in early.
 */
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>
#include <raven_host_syscall.h>

enum { PAGE = 4096, CPU_BATCH = 64 };
struct page { uint64_t word[PAGE / 8]; };
static _Alignas(PAGE) struct page initialized[] = {
    {{11}}, {{12}}, {{13}}, {{14}}, {{15}}, {{16}}, {{17}}, {{18}}, {{19}}
};
static _Alignas(PAGE) struct page zeroed[3];

static long observe(long selector, long key, void *out, long capacity)
{
	return raven_syscall6(0x99, selector, key, (long)out, capacity, 0, 0);
}

#define CHECK(expr) do { if (!(expr)) { \
	printf("copyout: failed line %d: %s\n", __LINE__, #expr); return 1; \
} } while (0)

int main(void)
{
	struct page resident = {0};
	long pid = getpid();
	long cpus = observe(3, 0, &resident, CPU_BATCH);
	CHECK(cpus > 0 && cpus <= CPU_BATCH);
	int failures = 0;
	for (int i = 0; i < 9; i++) {
		int kind = i % 3 + 1;
		uint64_t *out = i < 6 ? initialized[i].word : zeroed[i - 6].word;
		if (i >= 3 && i < 6)
			*(volatile uint64_t *)out = 0;
		long result = observe(kind, kind == 1 ? pid : 0, out, kind == 3 ? CPU_BATCH : 1);
		printf("copyout: group=%d selector=%d result=%ld\n", i / 3, kind, result);
		if (result != (kind == 3 ? cpus : 1)) {
			failures++;
			continue;
		}
		if (kind == 1)
			CHECK(out[1] > 0 && out[17] == 0);
		if (kind == 2)
			CHECK(out[0] > 0 && out[2] >= out[3] && out[10] == 0);
		if (kind == 3) {
			for (long c = 0; c < cpus; c++)
				CHECK(out[4 * c] == resident.word[4 * c]);
			CHECK(out[4 * cpus] == 0);
		}
	}
	CHECK(!failures);
	CHECK(observe(0, 0, &initialized[6], 1) == 1 && initialized[6].word[0] == 1);
	CHECK(observe(4, pid, &initialized[7], 1) == 1 && initialized[7].word[6] == 0);
	CHECK(observe(6, pid, &initialized[8], 1) == 1 && initialized[8].word[0] == UINT64_MAX);
	CHECK(observe(0, UINT32_MAX, NULL, 1) == 0);
	CHECK(observe(3, CPU_BATCH, NULL, 1) == 0);
	CHECK(observe(3, 0, NULL, CPU_BATCH + 1) == -EINVAL);
	CHECK(observe(0, 0, NULL, 0) == -EINVAL);
	CHECK(observe(1, 0, NULL, 1) == -ESRCH);

	unsigned char *p = mmap(NULL, PAGE * 2, PROT_READ | PROT_WRITE,
	    MAP_ANON | MAP_PRIVATE, -1, 0);
	CHECK(p != MAP_FAILED);
	CHECK(observe(2, 0, p + PAGE - 8, 1) == 1);
	CHECK(mprotect(p + PAGE, PAGE, PROT_READ) == 0);
	CHECK(observe(2, 0, p + PAGE, 1) == -EFAULT);
	CHECK(munmap(p + PAGE, PAGE) == 0);
	CHECK(observe(2, 0, p + PAGE - 8, 1) == -EFAULT);
	CHECK(observe(3, cpus - 1, p + PAGE - 32, CPU_BATCH) == 1);
	CHECK(observe(0, 0, p + PAGE - 4, 1) == 1);
	*(volatile uint64_t *)p = 0;
	pid_t child = fork();
	CHECK(child >= 0);
	if (!child)
		_exit(observe(2, 0, p, 1) != 1 || !*(volatile uint64_t *)p);
	int status;
	CHECK(waitpid(child, &status, 0) == child && status == 0);
	CHECK(*(volatile uint64_t *)p == 0);
	CHECK(munmap(p, PAGE) == 0);
	printf("copyout: ok cpus=%ld\n", cpus);
	return 0;
}
