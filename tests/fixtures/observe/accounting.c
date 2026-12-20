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

/* Bracket nonblocking SVCs with independent monotonic and rusage
 * readings. The inner clock interval excludes both rusage calls.
 * Allow IRQ work and guest timer noise, but reject losing most of
 * every SVC to the gap between EL0 and dispatcher accounting. */
static int svc_boundary_time(void)
{
	struct ticks a[64], b[64];
	struct rusage before, after;
	int cpus = snapshot(a);
	long outer = now_us();
	if (getrusage(RUSAGE_SELF, &before))
		return 34;
	long start = now_us();
	for (int i = 0; i < 2000; ++i)
		(void)now_us();
	long wall = now_us() - start;
	if (getrusage(RUSAGE_SELF, &after))
		return 35;
	long limit = now_us() - outer;
	if (snapshot(b) != cpus)
		return 36;
	long charge = cpu_us(&after) - cpu_us(&before);
	long v = after.ru_nvcsw - before.ru_nvcsw;
	long i = after.ru_nivcsw - before.ru_nivcsw;
	report("clock", wall, charge, 0, us(after.ru_utime) - us(before.ru_utime), v, i);
	/* Only enforce a lower bound with uninterrupted residency. An
	 * involuntary switch can leave an arbitrary gap in elapsed time. */
	if (wall <= 0 || v || charge > limit + 3 || (!i && charge * 3 < wall * 2))
		return 37;
	return 0;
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

/* A separate initfs case keeps this longer phase control out of the
 * interactive utilities test. Workers share an absolute start and end.
 * Avoid serial output and allocations while collecting a window. */
static int runnable_phase_sweep(void)
{
	const long periods[] = {1000, 10000, 50000, 100000, 250000, 500000};
	const int counts[] = {0, 1, 4, 9, 6, 6, 6};
	const char *names[] = {"sleep", "one", "four", "backlog", "periodic", "shift", "jitter"};
	for (int phase = 0; phase < 7; ++phase) {
		pid_t children[9];
		long start = now_us() + 500000;
		long end = start + 5100000;
		for (int i = 0; i < counts[phase]; ++i) {
			pid_t pid = fork();
			if (pid < 0)
				return 27;
			if (pid) {
				children[i] = pid;
				continue;
			}
			if (now_us() >= start)
				_exit(28);
			long period = phase < 4 ? 0 : periods[i];
			long next = start + (phase == 5 ? period / 2 : 0);
			unsigned seed = 0x52415645u + i;
			while (next < end) {
				long delay = next - now_us();
				if (delay > 0 && raven_syscall1(RAVEN_SYSCALL_NANOSLEEP, delay * 1000))
					_exit(29);
				if (!period) {
					busy(end - now_us());
					break;
				}
				busy(100);
				long now = now_us();
				do {
					seed = 1664525u * seed + 1013904223u;
					long jitter = phase == 6 ? ((long)(seed % 201) - 100) * period / 1000 : 0;
					next += period + jitter;
				} while (next <= now);
			}
			_exit(0);
		}
		long remaining = end - now_us();
		if (remaining <= 0 || raven_syscall1(RAVEN_SYSCALL_NANOSLEEP, remaining * 1000))
			return 30;
		for (int i = 0; i < counts[phase]; ++i) {
			int status;
			if (waitpid(children[i], &status, 0) != children[i] ||
			    !WIFEXITED(status) || WEXITSTATUS(status))
				return 31;
		}
		unsigned long stats[10];
		if (raven_syscall6(0x99, 2, 0, (long)stats, 1, 0, 0) != 1)
			return 32;
		char line[192];
		int n = snprintf(line, sizeof(line),
		    "sweep: %s start=%ld end=%ld workers=%d load100=%lu,%lu,%lu run=%lu\n",
		    names[phase], start, end, counts[phase], stats[4], stats[5], stats[6], stats[7]);
		if (n <= 0 || (size_t)n >= sizeof(line))
			return 33;
		line_out(line, n);
	}
	return 0;
}

int main(void)
{
	if (LOAD_SWEEP)
		return runnable_phase_sweep();
	int result = svc_boundary_time();
	if (result)
		return result;
	for (int mode = -1; mode <= HANDOFF; ++mode) {
		int error = cpu_intervals_partition_wall_time(mode);
		if (error)
			return error;
	}
	static const char ok[] = "accounting: ok\n";
	line_out(ok, sizeof(ok) - 1);
	return 0;
}
