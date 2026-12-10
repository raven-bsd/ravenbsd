/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * S1014 (audit LC-44): abort(3) must deliver SIGABRT and leave the parent a signal wait status.
 *
 * The probe forks one child per case. The child calls abort() and the parent asserts
 * WIFSIGNALED/WTERMSIG against SIGABRT. A returning SIGABRT handler writes one byte to a pipe so
 * the parent can prove the handler actually ran before abort reset the disposition and raised
 * again. The masked and ignored cases prove the donor sequence overrides inherited state.
 *
 * Expectations are read from FreeBSD lib/libc/stdlib/abort.c @
 * 133344405f532bd54ff3629a77d4c4e062f01fdb (BSD-3-Clause) and POSIX.1-2024 abort().
 */

#define _GNU_SOURCE

#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

#define TOPIC "abort-signal"

static int handler_fd = -1;

static void on_abort(int signo)
{
	const char byte = 'H';

	(void)signo;
	if (handler_fd >= 0)
		(void)write(handler_fd, &byte, 1);
}

enum case_kind {
	CASE_DEFAULT,
	CASE_HANDLER,
	CASE_MASKED,
	CASE_IGNORED
};

struct result {
	int signaled;
	int signo;
	int exited;
	int code;
};

static void child_abort(enum case_kind kind, int write_fd)
{
	handler_fd = write_fd;

	if (kind == CASE_HANDLER) {
		struct sigaction action;

		memset(&action, 0, sizeof(action));
		action.sa_handler = on_abort;
		sigemptyset(&action.sa_mask);
		if (sigaction(SIGABRT, &action, NULL) != 0)
			_exit(90);
	} else if (kind == CASE_MASKED) {
		sigset_t set;

		sigemptyset(&set);
		sigaddset(&set, SIGABRT);
		if (sigprocmask(SIG_BLOCK, &set, NULL) != 0)
			_exit(91);
	} else if (kind == CASE_IGNORED) {
		if (signal(SIGABRT, SIG_IGN) == SIG_ERR)
			_exit(92);
	}

	abort();
	_exit(70);
}

static int run_case(enum case_kind kind, struct result *out, int *handler_bytes)
{
	int pipefd[2] = { -1, -1 };
	char buffer[8];
	pid_t pid;
	int status = 0;
	int use_pipe = kind == CASE_HANDLER;
	ssize_t got;

	memset(out, 0, sizeof(*out));
	*handler_bytes = 0;
	if (use_pipe && pipe(pipefd) != 0)
		return 0;

	pid = fork();
	if (pid < 0) {
		if (use_pipe) {
			(void)close(pipefd[0]);
			(void)close(pipefd[1]);
		}
		return 0;
	}
	if (pid == 0) {
		if (use_pipe)
			(void)close(pipefd[0]);
		child_abort(kind, use_pipe ? pipefd[1] : -1);
	}
	if (use_pipe)
		(void)close(pipefd[1]);
	if (waitpid(pid, &status, 0) != pid) {
		if (use_pipe)
			(void)close(pipefd[0]);
		return 0;
	}
	out->exited = WIFEXITED(status) ? 1 : 0;
	out->code = WIFEXITED(status) ? WEXITSTATUS(status) : 0;
	out->signaled = WIFSIGNALED(status) ? 1 : 0;
	out->signo = out->signaled ? WTERMSIG(status) : 0;
	if (use_pipe) {
		while ((got = read(pipefd[0], buffer, sizeof(buffer))) > 0)
			*handler_bytes += (int)got;
		(void)close(pipefd[0]);
	}
	return 1;
}

static int check_case(const char *name, enum case_kind kind, int want_handler)
{
	struct result result;
	int handler_bytes = 0;
	int ok;

	if (!run_case(kind, &result, &handler_bytes)) {
		printf(TOPIC ": %s setup failed\n", name);
		fflush(stdout);
		return 0;
	}
	ok = result.signaled && result.signo == SIGABRT && !result.exited &&
	    handler_bytes == want_handler;
	printf(TOPIC ": %s signaled=%d sig=%d exited=%d code=%d handler=%d\n", name,
	       result.signaled, result.signo, result.exited, result.code, handler_bytes);
	fflush(stdout);
	return ok;
}

int main(void)
{
	int failures = 0;

	printf(TOPIC ": start\n");
	fflush(stdout);

	failures += !check_case("default", CASE_DEFAULT, 0);
	failures += !check_case("handler", CASE_HANDLER, 1);
	failures += !check_case("masked", CASE_MASKED, 0);
	failures += !check_case("ignored", CASE_IGNORED, 0);

	printf(TOPIC ": summary cases=4 failures=%d\n", failures);
	if (failures == 0) {
		printf(TOPIC ": ok\n");
		fflush(stdout);
		return 0;
	}
	printf(TOPIC ": fail\n");
	fflush(stdout);
	return 1;
}
