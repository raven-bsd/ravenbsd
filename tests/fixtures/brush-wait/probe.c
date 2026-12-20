/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Observe the shell from its child. No sampling loop runs during a timed wait.
 */
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#include <raven_host_syscall.h>

/* OBSERVE PROCESS_V1 and WAIT_V1, crates/raven-abi/src/observe.rs. */
struct stats {
	unsigned long state, threads, nice, start, user, system, other[8], v, i;
	long foreground;
};

static void report(const char *s)
{
	if (raven_syscall2(RAVEN_SYSCALL_DEBUG_WRITE, (long)s, strlen(s)) < 0)
		_exit(90);
}

static void require(int ok, int line)
{
	if (!ok) {
		char text[80];
		snprintf(text, sizeof(text), "brush-wait: FAIL line=%d errno=%d\n", line, errno);
		report(text);
		_exit(91);
	}
}
#define CHECK(expr) require((expr), __LINE__)

static void delay_ms(int ms)
{
	struct timespec ts = {ms / 1000, (ms % 1000) * 1000000L};
	while (nanosleep(&ts, &ts))
		CHECK(errno == EINTR);
}

static struct stats snapshot(pid_t pid)
{
	struct stats s;
	CHECK(raven_syscall6(0x99, 1, pid, (long)&s, 1, 0, 0) == 1);
	return s;
}

static long now_ms(void)
{
	struct timespec ts;
	CHECK(clock_gettime(CLOCK_MONOTONIC, &ts) == 0);
	return ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}

static int foreground_wait_cost_is_duration_independent(int seconds)
{
	pid_t shell = getppid(), job = getpgrp();
	if (!seconds) {
		/* The shell reaps the direct child and goes back to its prompt.
		 * The orphan samples through OBSERVE, without touching the tty. */
		pid_t monitor = fork();
		CHECK(monitor >= 0);
		if (monitor)
			return 0;
	}
	delay_ms(300);
	struct stats a = snapshot(shell);
	int duration = (seconds ? seconds : 3) * 1000;
	long start = now_ms();
	delay_ms(duration);
	CHECK(now_ms() - start >= duration);
	struct stats b = snapshot(shell);
	char text[160];
	snprintf(text, sizeof(text),
	    "brush-wait: seconds=%d pid=%d job=%d fg=%ld V=%lu I=%lu cpu_us=%lu\n",
	    seconds, shell, job, b.foreground, b.v - a.v, b.i - a.i,
	    (b.user - a.user + b.system - a.system) / 1000);
	report(text);
	CHECK(a.start == b.start && a.foreground == b.foreground);
	CHECK(a.foreground == (seconds ? job : getpgid(shell)));
	CHECK(job != getpgid(shell));
	if (!seconds) {
		report("brush-wait: prompt reclaimed\n");
		_exit(0);
	}
	/* Allow runtime housekeeping (including idle worker retirement).
	 * Both durations have the same budget; the old loop switches ~265/s. */
	return b.v - a.v <= 24 ? 0 : 92;
}

static volatile sig_atomic_t caught;
static void interrupt(int sig) { caught = sig; }

static void wait_until_blocked(pid_t parent)
{
	for (int i = 0; i < 500; ++i) {
		unsigned long number;
		CHECK(raven_syscall6(0x99, 6, parent, (long)&number, 1, 0, 0) == 1);
		if (number == RAVEN_SYSCALL_PROC_WAIT6)
			return;
		delay_ms(2);
	}
	CHECK(0);
}

static void exit_before_subscription_is_reaped_once(void)
{
	struct sigaction action = {0};
	action.sa_handler = interrupt;
	CHECK(sigemptyset(&action.sa_mask) == 0 && sigaction(SIGUSR1, &action, NULL) == 0);
	enum { BEFORE, RACE, AFTER, INTERRUPT };
	for (int mode = BEFORE; mode <= INTERRUPT; ++mode) {
		int gate[2], status;
		CHECK(pipe(gate) == 0);
		pid_t child = fork();
		CHECK(child >= 0);
		if (!child) {
			char token;
			CHECK(read(gate[0], &token, 1) == 1);
			if (mode >= AFTER)
				wait_until_blocked(getppid());
			if (mode == INTERRUPT) {
				CHECK(kill(getppid(), SIGUSR1) == 0);
				CHECK(read(gate[0], &token, 1) == 1);
			}
			_exit(41 + mode);
		}
		CHECK(write(gate[1], "x", 1) == 1);
		if (mode == BEFORE) {
			for (int i = 0; i < 500 && snapshot(child).state != 'Z'; ++i)
				delay_ms(2);
			CHECK(snapshot(child).state == 'Z');
		}
		/* RACE releases the child and enters waitpid without another barrier. */
		if (mode == INTERRUPT) {
			CHECK(waitpid(child, &status, 0) == -1 && errno == EINTR);
			CHECK(caught == SIGUSR1 && write(gate[1], "x", 1) == 1);
		}
		pid_t got;
		do {
			got = waitpid(child, &status, 0);
		} while (got < 0 && errno == EINTR);
		CHECK(got == child && WIFEXITED(status) && WEXITSTATUS(status) == 41 + mode);
		CHECK(waitpid(child, &status, WNOHANG) == -1 && errno == ECHILD);
		close(gate[0]);
		close(gate[1]);
	}
	report("brush-wait: exit barriers, EINTR and single reap passed\n");
}

int main(int argc, char **argv)
{
	if (argc <= 1) {
		exit_before_subscription_is_reaped_once();
		return 0;
	}
	if (!strcmp(argv[1], "cost") && argc == 3)
		return foreground_wait_cost_is_duration_independent(atoi(argv[2]));
	if (!strcmp(argv[1], "signal")) {
		kill(getpid(), SIGKILL);
		return 93;
	}
	if (!strcmp(argv[1], "confirm")) {
		CHECK(argc == 3 && atoi(argv[2]) == 17);
		report("brush-wait: background status 17\n");
		return 0;
	}
	if (!strcmp(argv[1], "fast") || !strcmp(argv[1], "slow")) {
		int fast = !strcmp(argv[1], "fast");
		int fd = open(fast ? "/tmp/bw.fast" : "/tmp/bw.slow",
		    O_CREAT | O_WRONLY | O_TRUNC, 0600);
		pid_t me = getpid();
		CHECK(fd >= 0 && write(fd, &me, sizeof(me)) == sizeof(me));
		close(fd);
		delay_ms(fast ? 100 : 2000);
		if (!fast)
			report("brush-wait: slow finished\n");
		return fast ? 17 : 19;
	}
	if (!strcmp(argv[1], "reaped")) {
		for (int fast = 0; fast <= 1; ++fast) {
			const char *path = fast ? "/tmp/bw.fast" : "/tmp/bw.slow";
			int fd = open(path, O_RDONLY);
			pid_t pid = 0;
			CHECK(fd >= 0 && read(fd, &pid, sizeof(pid)) == sizeof(pid) && pid > 0);
			close(fd);
			unlink(path);
			struct stats stats;
			CHECK(raven_syscall6(0x99, 1, pid, (long)&stats, 1, 0, 0) == -ESRCH);
		}
		report("brush-wait: both jobs reaped\n");
		return 0;
	}
	return atoi(argv[1]);
}
