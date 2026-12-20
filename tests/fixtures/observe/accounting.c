/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * The two processes on a single vCPU cannot consume more than the
 * enclosing wall interval, even if a syscall suspends its caller.
 */
#include <sys/resource.h>
#include <sys/wait.h>
#include <sched.h>
#include <stdio.h>
#include <time.h>
#include <unistd.h>
#include <raven_host_syscall.h>

/* OBSERVE CPU_V1 (crates/raven-abi/src/observe.rs), in nanoseconds. */
struct ticks { unsigned long cpu, user, system, idle; };

static int snapshot(struct ticks *rows)
{
	long count = raven_syscall6(0x99, 3, 0, (long)rows, 64, 0, 0);
	if (count < 1 || count > 64)
		_exit(20);
	return count;
}

static void line_out(const char *line, size_t size)
{
	if (raven_syscall2(RAVEN_SYSCALL_DEBUG_WRITE, (long)line, size) < 0)
		_exit(11);
}

static long now_us(void)
{
	struct timespec ts;
	if (clock_gettime(CLOCK_MONOTONIC, &ts))
		_exit(10);
	return ts.tv_sec * 1000000 + ts.tv_nsec / 1000;
}

static long us(struct timeval t)
{
	return t.tv_sec * 1000000 + t.tv_usec;
}

static long cpu_us(const struct rusage *r)
{
	return us(r->ru_utime) + us(r->ru_stime);
}

static void report(const char *test, long wall, long self, long child, long user,
    long voluntary, long involuntary)
{
	char line[192];
	int n = snprintf(line, sizeof(line),
	    "accounting: %s wall=%ld self=%ld child=%ld user=%ld sys=%ld V=%ld I=%ld\n",
	    test, wall, self, child, user, self + child - user, voluntary, involuntary);
	if (n <= 0 || (size_t)n >= sizeof(line))
		_exit(11);
	line_out(line, n);
}

static void busy(long us)
{
	long end = now_us() + us;
	do {
		for (unsigned i = 0; i < 32768; ++i)
			__asm__ volatile("" ::: "memory");
	} while (now_us() < end);
}

static int blocked_syscall_excludes_off_cpu_time(void)
{
	struct rusage before, after;
	const struct timespec delay = {0, 80000000};
	long start = now_us();
	if (getrusage(RUSAGE_SELF, &before) || nanosleep(&delay, NULL) ||
	    getrusage(RUSAGE_SELF, &after))
		return 12;
	long wall = now_us() - start;
	long self = cpu_us(&after) - cpu_us(&before);
	long v = after.ru_nvcsw - before.ru_nvcsw;
	report("sleep", wall, self, 0, us(after.ru_utime) - us(before.ru_utime),
	    v, after.ru_nivcsw - before.ru_nivcsw);
	/* The deadline is set before the switch. Allow one 1 kHz tick
	 * for sleep setup plus three microseconds for clock truncation. */
	return v > 0 && wall >= 80000 && wall - self + 1003 >= 80000 ? 0 : 13;
}

enum workload { PREEMPT, YIELD, HANDOFF };

static void send_token(int fd)
{
	if (write(fd, "r", 1) != 1)
		_exit(21);
}

static void receive_token(int fd)
{
	char token;
	if (read(fd, &token, 1) != 1 || token != 'r')
		_exit(22);
}

static int preempted_syscall_excludes_off_cpu_time(enum workload mode, int cpus)
{
	const char *names[] = {"preempt", "yield", "ipc"};
	struct rusage p0, p1, c0, c1;
	int request[2], reply[2];
	if (pipe(request) || pipe(reply))
		return 23;
	long start = now_us();
	if (getrusage(RUSAGE_SELF, &p0) || getrusage(RUSAGE_CHILDREN, &c0))
		return 14;
	pid_t pid = fork();
	if (pid < 0)
		return 15;
	int tx = pid ? request[1] : reply[1], rx = pid ? reply[0] : request[0];
	if (pid)
		send_token(tx);
	else
		receive_token(rx);
	if (mode == HANDOFF) {
		for (int i = 0; i < 32; ++i) {
			if (pid)
				receive_token(rx);
			send_token(tx);
			if (!pid)
				receive_token(rx);
		}
	} else if (mode == YIELD) {
		for (int i = 0; i < 32; ++i) {
			busy(2000);
			if (sched_yield())
				_exit(16);
		}
	} else {
		busy(120000);
	}
	if (pid == 0) {
		send_token(tx);
		_exit(0);
	}
	receive_token(rx);
	int status;
	if (waitpid(pid, &status, 0) != pid || !WIFEXITED(status) ||
	    WEXITSTATUS(status) != 0 || getrusage(RUSAGE_CHILDREN, &c1) ||
	    getrusage(RUSAGE_SELF, &p1))
		return 17;
	long wall = now_us() - start;
	long self = cpu_us(&p1) - cpu_us(&p0);
	long child = cpu_us(&c1) - cpu_us(&c0);
	long v = p1.ru_nvcsw - p0.ru_nvcsw + c1.ru_nvcsw - c0.ru_nvcsw;
	long i = p1.ru_nivcsw - p0.ru_nivcsw + c1.ru_nivcsw - c0.ru_nivcsw;
	close(request[0]);
	close(request[1]);
	close(reply[0]);
	close(reply[1]);
	long user = us(p1.ru_utime) - us(p0.ru_utime) + us(c1.ru_utime) - us(c0.ru_utime);
	report(names[mode], wall, self, child, user, v, i);
	if (self <= 0 || child <= 0 || (mode == HANDOFF && v < 16))
		return 18;
	if (cpus == 1 && ((mode == YIELD && v < 16) || (mode == PREEMPT && i == 0)))
		return 18;
	/* Four independently truncated timeval deltas plus the wall clock.
	 * All probes, fork and waitpid are inside the measured interval. */
	return self + child <= wall * (cpus == 1 ? 1 : 2) + 6 ? 0 : 19;
}

static int cpu_intervals_partition_wall_time(int mode)
{
	struct ticks a[64], b[64];
	long start = now_us();
	int count = snapshot(a);
	long begin = now_us();
	int error = mode < 0 ? blocked_syscall_excludes_off_cpu_time() :
	    preempted_syscall_excludes_off_cpu_time(mode, count);
	long end = now_us();
	if (snapshot(b) != count)
		return 24;
	long stop = now_us();
	for (int i = 0; i < count; ++i) {
		if (a[i].cpu != b[i].cpu)
			return 25;
		char line[192];
		int n = snprintf(line, sizeof(line),
		    "ticks: cpu=%lu wall=%ld edges=%ld,%ld user=%lu sys=%lu idle=%lu us\n",
		    a[i].cpu, stop - start, begin - start, stop - end,
		    (b[i].user - a[i].user) / 1000, (b[i].system - a[i].system) / 1000,
		    (b[i].idle - a[i].idle) / 1000);
		if (n <= 0 || (size_t)n >= sizeof(line))
			return 26;
		line_out(line, n);
	}
	return error;
}

int main(void)
{
	for (int mode = -1; mode <= HANDOFF; ++mode) {
		int error = cpu_intervals_partition_wall_time(mode);
		if (error)
			return error;
	}
	static const char ok[] = "accounting: ok\n";
	line_out(ok, sizeof(ok) - 1);
	return 0;
}
