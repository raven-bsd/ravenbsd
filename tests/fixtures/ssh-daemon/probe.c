// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// K600-143 two-sided reproduction for the OpenSSH daemon rexec shape.
//
// The probe runs the real guest ssh client against three listeners and captures
// both sides of each attempt:
//   1. the release `sshd` service on port 22 (the product control);
//   2. `sshd -d -p 2222` (single process, no per-connection fork);
//   3. `sshd -D -p 2223` (service daemon shape: the listener forks and the
//      child execs /usr/libexec/sshd-session).
//
// Each sshd is started exactly like the service shell line: a detached
// subshell with HUP ignored that execs sshd with stdin from /dev/null and
// stdout/stderr in one log file. The client runs `/bin/ssh ... true` through
// the ELF askpass helper. The probe prints the client exit status, the client
// log and the server log; the qtest case requires exit 0 and the banner for
// every shape.

#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <poll.h>
#include <signal.h>
#include <stdarg.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define DEBUG_PORT 2222
#define DAEMON_PORT 2223
#define SERVICE_PORT 22
#define BANNER_MAX 64

// poll(NULL, 0, ms) returns immediately on this libc, so a real sleep is needed
// to pace the retries.
static void
sleep_ms(long milliseconds)
{
	struct timespec requested;

	requested.tv_sec = milliseconds / 1000;
	requested.tv_nsec = (milliseconds % 1000) * 1000000L;
	(void)nanosleep(&requested, NULL);
}

// raven-abi Syscall::DEBUG_WRITE (0x03): debug_write(ptr, len) -> bytes written.
static long
raven_debug_write(const char *bytes, size_t len)
{
	register long number asm("rax") = 3;
	register const char *pointer asm("rdi") = bytes;
	register size_t length asm("rsi") = len;

	__asm__ volatile("syscall"
	                 : "+r"(number)
	                 : "r"(pointer), "r"(length)
	                 : "rcx", "r11", "memory");
	return number;
}

static void
sayf(const char *format, ...)
{
	char line[512];
	va_list arguments;
	int length;

	va_start(arguments, format);
	length = vsnprintf(line, sizeof(line), format, arguments);
	va_end(arguments);
	if (length <= 0)
		return;
	if ((size_t)length >= sizeof(line))
		length = (int)sizeof(line) - 1;
	(void)raven_debug_write(line, (size_t)length);
}

static void
say_errno(const char *what)
{
	sayf("ssh-daemon: %s errno=%d\n", what, errno);
}

static void
describe(const char *path)
{
	struct stat info;

	if (stat(path, &info) != 0) {
		say_errno(path);
		return;
	}
	sayf("ssh-daemon: stat %s mode=0%o size=%ld\n", path,
	    (unsigned)info.st_mode, (long)info.st_size);
}

// The console is slow, so only the lines that carry the two-sided evidence are
// printed: listener, rexec/fork, the protocol version exchange, authentication
// and exit on the client side.
static const char *const log_markers[] = {
	"Server listening",
	"rexec start",
	"Forked child",
	"recv_rexec_state",
	"Local version string",
	"Connection from",
	"Accepted",
	"remote software version",
	"Authenticated to",
	"Exit status",
	"Connecting to",
	"Permission denied",
	"Connection closed",
	"fatal:",
	"error:",
};

static int
line_matters(const char *line)
{
	size_t index;

	for (index = 0; index < sizeof(log_markers) / sizeof(log_markers[0]);
	    index++)
		if (strstr(line, log_markers[index]) != NULL)
			return 1;
	return 0;
}

static void
dump_log(const char *name, const char *path)
{
	char line[512];
	char current[512];
	size_t used = 0;
	int fd;
	int keep = 0;
	int length;

	fd = open(path, O_RDONLY);
	if (fd < 0) {
		sayf("ssh-daemon: %s log missing %s errno=%d\n", name, path,
		    errno);
		return;
	}
	sayf("ssh-daemon: %s log begin %s\n", name, path);
	for (;;) {
		length = (int)read(fd, current + used,
		    sizeof(current) - 1 - used);
		if (length <= 0)
			break;
		used += (size_t)length;
		current[used] = '\0';
		{
			char *start = current;
			char *newline;
			while ((newline = strchr(start, '\n')) != NULL) {
				size_t size;
				*newline = '\0';
				size = strlen(start);
				if (size > 0 && start[size - 1] == '\r')
					start[size - 1] = '\0';
				if (line_matters(start) && keep < 120) {
					snprintf(line, sizeof(line), "log: %s\n",
					    start);
					(void)raven_debug_write(line,
					    strlen(line));
					keep++;
				}
				start = newline + 1;
			}
			used = strlen(start);
			memmove(current, start, used + 1);
		}
	}
	(void)close(fd);
	sayf("ssh-daemon: %s log end lines=%d\n", name, keep);
}

static int
file_has_line(const char *path, const char *needle)
{
	char buffer[4096];
	char line[4096];
	int fd;
	int length;

	fd = open(path, O_RDONLY);
	if (fd < 0)
		return 0;
	length = (int)read(fd, buffer, sizeof(buffer) - 1);
	(void)close(fd);
	if (length <= 0)
		return 0;
	buffer[length] = '\0';
	{
		char *start = buffer;
		char *newline;
		while ((newline = strchr(start, '\n')) != NULL) {
			size_t size = (size_t)(newline - start);
			if (size >= sizeof(line))
				size = sizeof(line) - 1;
			memcpy(line, start, size);
			line[size] = '\0';
			if (strstr(line, needle) != NULL)
				return 1;
			start = newline + 1;
		}
	}
	return strstr(buffer, needle) != NULL;
}

// Start one sshd with the exact service-side launch properties: a detached
// child that ignores SIGHUP, reads stdin from /dev/null and writes stdout and
// stderr into one log file, then execs sshd itself. This is the shell line
// `( trap '' HUP; exec /sbin/sshd ... ) &` without depending on a shell that
// runs background subshells.
static pid_t
start_sshd(const char *name, const char *shape, int port, const char *log)
{
	char port_text[16];
	char *argv[14];
	const char *mutation = getenv("SSH_DAEMON_PROBE_MUTATION");
	pid_t child;
	int index = 0;

	(void)unlink(log);
	snprintf(port_text, sizeof(port_text), "%d", port);
	argv[index++] = (char *)"/sbin/sshd";
	argv[index++] = (char *)shape;
	argv[index++] = (char *)"-e";
	argv[index++] = (char *)"-p";
	if (mutation != NULL && strcmp(mutation, "port") == 0) {
		snprintf(port_text, sizeof(port_text), "%d", port + 100);
	}
	argv[index++] = port_text;
	argv[index++] = (char *)"-f";
	if (mutation != NULL && strcmp(mutation, "config") == 0)
		argv[index++] = (char *)"/nonexistent/sshd_config";
	else
		argv[index++] = (char *)"/etc/ssh/sshd_config";
	argv[index++] = (char *)"-o";
	argv[index++] = (char *)"LogLevel=DEBUG3";
	argv[index] = NULL;

	child = fork();
	if (child < 0) {
		say_errno("fork");
		return -1;
	}
	if (child == 0) {
		int null_in = open("/dev/null", O_RDONLY);
		int log_out = open(log, O_WRONLY | O_CREAT | O_TRUNC, 0644);
		char *environment[6];
		(void)signal(SIGHUP, SIG_IGN);
		if (null_in >= 0) {
			(void)dup2(null_in, STDIN_FILENO);
			(void)close(null_in);
		}
		if (log_out >= 0) {
			(void)dup2(log_out, STDOUT_FILENO);
			(void)dup2(log_out, STDERR_FILENO);
			(void)close(log_out);
		}
		environment[0] = (char *)"PATH=/bin:/sbin";
		environment[1] = (char *)"HOME=/root";
		environment[2] = (char *)"TMPDIR=/tmp";
		environment[3] = (char *)"OPENSSL_CONF=/dev/null";
		environment[4] = (char *)"OPENSSL_MODULES=/nonexistent";
		environment[5] = NULL;
		execve(argv[0], argv, environment);
		_exit(127);
	}
	sayf("ssh-daemon: %s started shape=%s port=%d pid=%d log=%s\n", name,
	    shape, port, (int)child, log);
	return child;
}

static void
stop_sshd(const char *name, pid_t child)
{
	int attempts;
	int status = 0;

	if (child <= 0) {
		sayf("ssh-daemon: %s stop pid=none\n", name);
		return;
	}
	(void)kill(child, SIGTERM);
	for (attempts = 0; attempts < 50; attempts++) {
		if (waitpid(child, &status, WNOHANG) == child)
			break;
		sleep_ms(100);
	}
	if (WIFEXITED(status))
		sayf("ssh-daemon: %s exit=%d\n", name, WEXITSTATUS(status));
	else if (WIFSIGNALED(status))
		sayf("ssh-daemon: %s signalled=%d\n", name, WTERMSIG(status));
	else
		sayf("ssh-daemon: %s still running=true\n", name);
}

// Run the real guest ssh client against one port with the ELF askpass helper.
static int
run_client(const char *name, int port)
{
	char port_text[16];
	char log_path[64];
	char *argv[24];
	pid_t child;
	int status = 0;
	int fd;
	int index = 0;
	int attempts;

	snprintf(port_text, sizeof(port_text), "%d", port);
	snprintf(log_path, sizeof(log_path), "/tmp/ssh-client-%s.log", name);
	(void)unlink(log_path);
	argv[index++] = (char *)"/bin/ssh";
	argv[index++] = (char *)"-v";
	argv[index++] = (char *)"-p";
	argv[index++] = port_text;
	argv[index++] = (char *)"-o";
	argv[index++] = (char *)"StrictHostKeyChecking=no";
	argv[index++] = (char *)"-o";
	argv[index++] = (char *)"UserKnownHostsFile=/dev/null";
	argv[index++] = (char *)"-o";
	argv[index++] = (char *)"PreferredAuthentications=password";
	argv[index++] = (char *)"-o";
	argv[index++] = (char *)"PubkeyAuthentication=no";
	argv[index++] = (char *)"-o";
	argv[index++] = (char *)"ConnectTimeout=10";
	argv[index++] = (char *)"-o";
	argv[index++] = (char *)"NumberOfPasswordPrompts=1";
	argv[index++] = (char *)"root@127.0.0.1";
	argv[index++] = (char *)"true";
	argv[index] = NULL;

	fd = open(log_path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
	if (fd < 0) {
		say_errno("client log open");
		return -1;
	}
	child = fork();
	if (child < 0) {
		(void)close(fd);
		say_errno("client fork");
		return -1;
	}
	if (child == 0) {
		int null_in = open("/dev/null", O_RDONLY);
		char *environment[8];
		environment[0] = (char *)"PATH=/bin:/sbin";
		environment[1] = (char *)"HOME=/root";
		environment[2] = (char *)"DISPLAY=:0";
		environment[3] = (char *)"SSH_ASKPASS=/bin/sshd-daemon-askpass";
		environment[4] = (char *)"SSH_ASKPASS_REQUIRE=force";
		environment[5] = (char *)"OPENSSL_CONF=/dev/null";
		environment[6] = (char *)"OPENSSL_MODULES=/nonexistent";
		environment[7] = NULL;
		if (null_in >= 0) {
			(void)dup2(null_in, STDIN_FILENO);
			(void)close(null_in);
		}
		(void)dup2(fd, STDOUT_FILENO);
		(void)dup2(fd, STDERR_FILENO);
		(void)close(fd);
		execve(argv[0], argv, environment);
		_exit(127);
	}
	(void)close(fd);
	for (attempts = 0; attempts < 400; attempts++) {
		if (waitpid(child, &status, WNOHANG) == child)
			break;
		sleep_ms(100);
	}
	if (attempts == 400) {
		sayf("ssh-daemon: %s client still running=true\n", name);
		(void)kill(child, SIGKILL);
		for (attempts = 0; attempts < 20; attempts++) {
			if (waitpid(child, &status, WNOHANG) == child)
				break;
			sleep_ms(100);
		}
		return -1;
	}
	if (WIFEXITED(status))
		sayf("ssh-daemon: %s client exit=%d\n", name,
		    WEXITSTATUS(status));
	else if (WIFSIGNALED(status))
		sayf("ssh-daemon: %s client signalled=%d\n", name,
		    WTERMSIG(status));
	dump_log(name, log_path);
	return WIFEXITED(status) ? WEXITSTATUS(status) : -1;
}

static int
wait_for_listen(const char *log, int attempts)
{
	int index;

	for (index = 0; index < attempts; index++) {
		if (file_has_line(log, "Server listening"))
			return 1;
		sleep_ms(100);
	}
	return 0;
}

static void
wait_for_file(const char *path, int attempts)
{
	struct stat info;
	int index;

	for (index = 0; index < attempts; index++) {
		if (stat(path, &info) == 0)
			return;
		sleep_ms(100);
	}
}

static void
probe_shape(const char *name, const char *shape, int port, const char *log)
{
	pid_t child = start_sshd(name, shape, port, log);

	if (child < 0)
		return;
	if (!wait_for_listen(log, 100))
		sayf("ssh-daemon: %s no listener\n", name);
	else
		sayf("ssh-daemon: %s listening\n", name);
	(void)run_client(name, port);
	stop_sshd(name, child);
}

int
main(void)
{
	char cwd[128];

	sayf("ssh-daemon: probe start\n");
	if (getcwd(cwd, sizeof(cwd)) != NULL)
		sayf("ssh-daemon: uid=%d euid=%d cwd=%s\n", (int)getuid(),
		    (int)geteuid(), cwd);
	else
		sayf("ssh-daemon: uid=%d euid=%d cwd-error=%d\n", (int)getuid(),
		    (int)geteuid(), errno);
	describe("/sbin/sshd");
	describe("/usr/libexec/sshd-session");
	describe("/usr/libexec/sshd-auth");
	describe("/etc/ssh/sshd_config");
	wait_for_file("/tmp/ssh/ssh_host_ed25519_key", 100);
	describe("/tmp/ssh/ssh_host_ed25519_key");

	(void)wait_for_listen("/tmp/sshd.log", 100);
	(void)run_client("service", SERVICE_PORT);
	probe_shape("debug", "-d", DEBUG_PORT, "/tmp/sshd-debug.log");
	probe_shape("daemon", "-D", DAEMON_PORT, "/tmp/sshd-daemon.log");

	dump_log("debug", "/tmp/sshd-debug.log");
	dump_log("daemon", "/tmp/sshd-daemon.log");
	dump_log("service", "/tmp/sshd.log");
	sayf("ssh-daemon: probe done\n");
	return 0;
}
