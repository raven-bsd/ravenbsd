/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * AArch64 guest test only. Generate independent, reproducible streams or
 * watch the last session through OBSERVE from the local QEMU console.
 */
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>
#include <unistd.h>
#include <raven_host_syscall.h>

static void emit(int fd, const unsigned char *p, size_t count)
{
	while (count) {
		ssize_t n = write(fd, p, count);
		if (n < 0 && errno == EINTR)
			continue;
		if (n <= 0)
			_exit(10);
		p += n;
		count -= n;
	}
}

static void streams(void)
{
	unsigned char block[4096];
	for (int i = 0; i < 64; ++i) {
		for (unsigned j = 0; j < sizeof(block); ++j)
			block[j] = (i + j) & 255;
		emit(1, block, sizeof(block));
		emit(2, block, 1024);
	}
}

static long now(void)
{
	struct timespec ts;
	if (clock_gettime(CLOCK_MONOTONIC, &ts))
		_exit(11);
	return ts.tv_sec * 1000000 + ts.tv_nsec / 1000;
}

/* OBSERVE PROCESS_V1. ESRCH is the only evidence of collection. */
static long state(int pid, unsigned long *start)
{
	unsigned long stats[17];
	long rc = raven_syscall6(0x99, 1, pid, (long)stats, 1, 0, 0);
	if (rc == -ESRCH)
		return -1;
	if (rc != 1 || (*start && *start != stats[3]))
		_exit(12);
	*start = stats[3];
	return stats[0];
}

static void line(const char *event, long a, long b)
{
	char text[128];
	int n = snprintf(text, sizeof(text), "observer: %s %ld %ld\n", event, a, b);
	if (n < 1 || (size_t)n >= sizeof(text) ||
	    raven_syscall2(RAVEN_SYSCALL_DEBUG_WRITE, (long)text, n) < 0)
		_exit(13);
}

static int observe(int listener, int monitor, int session)
{
	unsigned long ids[3] = {0};
	long begin = now(), previous = begin, worst = 0;
	long first_exit = 0, monitor_gone = 0, session_gone = 0;
	for (;;) {
		long l = state(listener, ids);
		long m = state(monitor, ids + 1);
		long s = state(session, ids + 2);
		long t = now();
		if (l < 0 || l == 'Z')
			return 14;
		if (previous == begin) {
			if (m < 0 || s < 0 || m == 'Z' || s == 'Z')
				return 15;
			line("armed", listener, t);
		}
		if (t - previous > worst)
			worst = t - previous;
		previous = t;
		if (!first_exit && (m < 0 || s < 0 || m == 'Z' || s == 'Z'))
			first_exit = t;
		if (!monitor_gone && m < 0)
			monitor_gone = t;
		if (!session_gone && s < 0)
			session_gone = t;
		if (monitor_gone && session_gone) {
			line("gone", monitor_gone, session_gone);
			line("elapsed-us", t - first_exit, worst);
			return 0;
		}
		if (t - begin > 5000000) {
			line("remaining", m, s);
			return 16;
		}
		struct timespec delay = {0, 20000000};
		if (nanosleep(&delay, NULL) && errno != EINTR)
			return 17;
	}
}

/* Collect both snapshots before printing. Traffic on the measured SSH
 * connection must come exclusively from the interactive application. */
static int sample(char **pids)
{
	unsigned long stats[2][4][17];
	long start = now();
	for (int pass = 0; pass < 2; ++pass) {
		if (pass) {
			struct timespec delay = {4, 0};
			if (nanosleep(&delay, NULL))
				return 18;
		}
		for (int i = 0; i < 4; ++i)
			if (raven_syscall6(0x99, 1, atoi(pids[i]), (long)stats[pass][i],
			    1, 0, 0) != 1)
				return 19;
	}
	line("interval-us", now() - start, 0);
	for (int i = 0; i < 4; ++i) {
		unsigned long *a = stats[0][i], *b = stats[1][i];
		if (a[3] != b[3] || b[0] == 'Z')
			return 20;
		line("switches", atoi(pids[i]), b[14] - a[14]);
		line("cpu-us", atoi(pids[i]), (b[4] + b[5] - a[4] - a[5]) / 1000);
	}
	return 0;
}

int main(int argc, char **argv)
{
	if (argc == 1) {
		streams();
		return 0;
	}
	if (argc == 4)
		return observe(atoi(argv[1]), atoi(argv[2]), atoi(argv[3]));
	if (argc == 5)
		return sample(argv + 1);
	return 2;
}
