// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// K600-143 minimal reproducer for the OpenSSH daemon rexec shape. The probe
// starts the unmodified upstream sshd twice on loopback - once as `-d` (single
// process, no per-connection fork) and once as `-D` (service daemon shape, the
// listener forks and the child execs /usr/libexec/sshd-session) - then reads the
// first banner bytes of each accepted connection. `-o LogLevel=DEBUG3` raises
// the log without setting debug_flag, so the -D run keeps its real fork shape.
//
// The probe writes through the kernel debug writer, not stdio, so the serial
// console carries the exact bytes and the sshd log lines that matter.

#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <poll.h>
#include <signal.h>
#include <stdarg.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define DEBUG_PORT 2222
#define DAEMON_PORT 2223
#define READY_TICKS 80
#define BANNER_MAX 64

// poll(NULL, 0, ms) returns immediately on this libc, so a real sleep is needed
// to let a forked child run and to pace the connect retries.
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

static int
connect_loopback(int port)
{
	struct sockaddr_in address;
	int fd;

	memset(&address, 0, sizeof(address));
	address.sin_family = AF_INET;
	address.sin_port = htons((uint16_t)port);
	address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
	fd = socket(AF_INET, SOCK_STREAM, 0);
	if (fd < 0)
		return -1;
	if (connect(fd, (struct sockaddr *)&address, sizeof(address)) != 0) {
		int error = errno;
		(void)close(fd);
		errno = error;
		return -1;
	}
	return fd;
}

// Read the first banner bytes. A loopback connect may be accepted before the
// listener exists, so readiness is the banner itself, never a bare connect. One
// accepted connection is held for the full window: the rexec session must be
// allowed to finish its own startup before the client gives up on it.
static int
read_banner(int port, int ticks, unsigned char *banner, int max, int *tick_out,
    int *poll_out, int *errno_out)
{
	int index;

	for (index = 0; index < ticks; index++) {
		struct pollfd item;
		int fd = connect_loopback(port);
		int waited = 0;
		int length = 0;
		int retry = 0;

		if (fd < 0) {
			*errno_out = errno;
			*poll_out = 0;
			sleep_ms(100);
			continue;
		}
		while (waited < 10000) {
			item.fd = fd;
			item.events = POLLIN;
			item.revents = 0;
			if (poll(&item, 1, 500) > 0) {
				if ((item.revents & POLLIN) != 0) {
					length = (int)read(fd, banner,
					    (size_t)max);
					if (length > 0) {
						*tick_out = index;
						*poll_out = item.revents;
						*errno_out = errno;
						(void)close(fd);
						return length;
					}
					if (length == 0) {
						retry = 1;
						break;
					}
				}
				if ((item.revents &
				    (POLLERR | POLLHUP)) != 0) {
					retry = 1;
					break;
				}
			}
			waited += 500;
		}
		*errno_out = errno;
		*poll_out = item.revents;
		(void)close(fd);
		if (!retry)
			break;
		sleep_ms(100);
	}
	*tick_out = -1;
	return 0;
}

static void dump_log(const char *name, const char *path);

static void
probe_existing(const char *name, int port, int ticks)
{
	unsigned char banner[BANNER_MAX];
	int tick = -1;
	int revents = 0;
	int error = 0;
	int length;

	length = read_banner(port, ticks, banner, BANNER_MAX, &tick, &revents,
	    &error);
	if (length <= 0)
		sayf("ssh-daemon: %s no banner ticks=%d revents=0x%x errno=%d\n",
		    name, tick, (unsigned)revents, error);
	else
		sayf("ssh-daemon: %s banner len=%d text=%.*s\n", name, length,
		    length, banner);
}

static pid_t
start_sshd(const char *shape, int port, const char *log, int quiet)
{
	char port_text[16];
	char *argv[14];
	pid_t child;
	int index = 0;

	snprintf(port_text, sizeof(port_text), "%d", port);
	argv[index++] = (char *)"/sbin/sshd";
	argv[index++] = (char *)shape;
	if (log != NULL) {
		argv[index++] = (char *)"-E";
		argv[index++] = (char *)log;
	}
	argv[index++] = (char *)"-p";
	argv[index++] = port_text;
	argv[index++] = (char *)"-f";
	argv[index++] = (char *)"/etc/ssh/sshd_config";
	argv[index++] = (char *)"-o";
	argv[index++] = (char *)"LogLevel=DEBUG3";
	argv[index++] = (char *)"-o";
	argv[index++] = (char *)"PidFile=/tmp/sshd-daemon.pid";
	argv[index] = NULL;

	child = fork();
	if (child < 0) {
		say_errno("fork");
		return -1;
	}
	if (child == 0) {
		if (quiet) {
			// The svcd service shape: no inherited stdio. The release
			// manifest starts sshd from rsh with 0/1/2 closed.
			int null_in = open("/dev/null", O_RDONLY);
			int null_out = open("/dev/null", O_WRONLY);
			if (null_in >= 0)
				(void)dup2(null_in, STDIN_FILENO);
			if (null_out >= 0) {
				(void)dup2(null_out, STDOUT_FILENO);
				(void)dup2(null_out, STDERR_FILENO);
			}
			if (null_in > STDERR_FILENO)
				(void)close(null_in);
			if (null_out > STDERR_FILENO)
				(void)close(null_out);
		}
		// The release service environment. The K200 configure baked a host
		// build path into libcrypto's default config lookup, so the guest
		// pins both OpenSSL paths to non-existent values.
		char *environment[6];
		environment[0] = (char *)"PATH=/bin:/sbin";
		environment[1] = (char *)"HOME=/root";
		environment[2] = (char *)"TMPDIR=/tmp";
		environment[3] = (char *)"OPENSSL_CONF=/dev/null";
		environment[4] = (char *)"OPENSSL_MODULES=/nonexistent";
		environment[5] = NULL;
		execve(argv[0], argv, environment);
		say_errno("execve sshd");
		_exit(127);
	}
	return child;
}

static void
probe_shape(const char *name, const char *shape, int port, const char *log,
    int ticks, int quiet)
{
	unsigned char banner[BANNER_MAX];
	char hex[BANNER_MAX * 3 + 1];
	char text[BANNER_MAX + 1];
	pid_t child;
	int tick = -1;
	int revents = 0;
	int error = 0;
	int length;
	int status = 0;
	int index;

	if (log != NULL)
		(void)unlink(log);
	child = start_sshd(shape, port, log, quiet);
	if (child < 0) {
		sayf("ssh-daemon: %s start failed\n", name);
		return;
	}
	sayf("ssh-daemon: %s pid=%d quiet=%d\n", name, (int)child, quiet);
	length = read_banner(port, ticks, banner, BANNER_MAX, &tick, &revents,
	    &error);
	if (length <= 0) {
		sayf("ssh-daemon: %s no banner ticks=%d revents=0x%x errno=%d\n",
		    name, tick, (unsigned)revents, error);
	} else {
		for (index = 0; index < length; index++)
			snprintf(hex + index * 3, sizeof(hex) - (size_t)index * 3,
			    "%02x ", banner[index]);
		memcpy(text, banner, (size_t)length);
		text[length] = '\0';
		for (index = 0; index < length; index++)
			if (text[index] == '\r' || text[index] == '\n')
				text[index] = ' ';
		sayf("ssh-daemon: %s ready tick=%d poll=0x%x\n", name, tick,
		    (unsigned)revents);
		sayf("ssh-daemon: %s banner len=%d\n", name, length);
		sayf("ssh-daemon: %s banner hex=%s\n", name, hex);
		sayf("ssh-daemon: %s banner text=%s\n", name, text);
	}
	(void)kill(child, SIGTERM);
	for (index = 0; index < 50; index++) {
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


// Run one argv with its output captured to a file, so a failed or blocked
// startup is visible without depending on the probe's inherited stdio.
static void
run_captured(const char *name, char *const argv[], const char *path)
{
	pid_t child;
	int status = 0;
	int fd;
	int index;

	(void)unlink(path);
	fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
	if (fd < 0) {
		say_errno("capture open");
		return;
	}
	child = fork();
	if (child == 0) {
		(void)dup2(fd, STDOUT_FILENO);
		(void)dup2(fd, STDERR_FILENO);
		(void)close(fd);
		char *environment[1];
		environment[0] = NULL;
		execve(argv[0], argv, environment);
		_exit(127);
	}
	(void)close(fd);
	if (child < 0) {
		say_errno("capture fork");
		return;
	}
	for (index = 0; index < 100; index++) {
		pid_t seen = waitpid(child, &status, WNOHANG);
		if (seen == child)
			break;
		sleep_ms(100);
	}
	if (index == 100) {
		sayf("ssh-daemon: %s still running=true\n", name);
		return;
	}
	sayf("ssh-daemon: %s status=%d\n", name, status);
	dump_log(name, path);
}

static void
dump_log(const char *name, const char *path)
{
	char line[512];
	size_t used = 0;
	int fd;
	int keep = 0;
	char current[512];
	int length;

	fd = open(path, O_RDONLY);
	if (fd < 0) {
		sayf("ssh-daemon: %s log missing %s errno=%d\n", name, path,
		    errno);
		return;
	}
	sayf("ssh-daemon: %s log begin %s\n", name, path);
	for (;;) {
		length = (int)read(fd, current + used, sizeof(current) - 1 - used);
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
				if (size > 0 && keep < 220) {
					start[size - 1] = start[size - 1] == '\r' ?
					    '\0' : start[size - 1];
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

// Primitive checks for the launch context: /dev/null, a captured stdio file
// and a raw write. They separate a blocked sshd prologue from a blocked
// stdio/exit path.
static void
primitive_checks(void)
{
	pid_t child;
	int status = 0;
	int index;
	int null_fd;

	null_fd = open("/dev/null", O_RDWR);
	sayf("ssh-daemon: prim devnull=%d errno=%d\n", null_fd, errno);
	if (null_fd >= 0)
		(void)close(null_fd);

	child = fork();
	if (child == 0) {
		int fd = open("/tmp/probe-stdio.log",
		    O_WRONLY | O_CREAT | O_TRUNC, 0644);
		if (fd >= 0) {
			(void)dup2(fd, STDOUT_FILENO);
			(void)dup2(fd, STDERR_FILENO);
			(void)close(fd);
		}
		fprintf(stdout, "PROBE-STDOUT-LINE\n");
		fprintf(stderr, "PROBE-STDERR-LINE\n");
		exit(0);
	}
	for (index = 0; index < 50; index++) {
		if (waitpid(child, &status, WNOHANG) == child)
			break;
		sleep_ms(100);
	}
	if (index == 50) {
		sayf("ssh-daemon: prim stdio-exit still running=true\n");
		(void)kill(child, SIGTERM);
		for (index = 0; index < 20; index++) {
			if (waitpid(child, &status, WNOHANG) == child)
				break;
			sleep_ms(100);
		}
	} else {
		sayf("ssh-daemon: prim stdio-exit status=%d\n", status);
	}
	dump_log("prim", "/tmp/probe-stdio.log");
}

int
main(void)
{
	char cwd[128];
	char *config_argv[5];
	pid_t config_child;
	int config_status = 0;

	sayf("ssh-daemon: probe start\n");
	if (getcwd(cwd, sizeof(cwd)) != NULL)
		sayf("ssh-daemon: uid=%d euid=%d cwd=%s\n", (int)getuid(),
		    (int)geteuid(), cwd);
	else
		sayf("ssh-daemon: uid=%d euid=%d cwd-error=%d\n", (int)getuid(),
		    (int)geteuid(), errno);
	describe("/sbin/sshd");
	describe("/usr/libexec/sshd-session");
	describe("/etc/ssh/sshd_config");
	describe("/tmp/ssh/ssh_host_ed25519_key");
	config_argv[0] = (char *)"/sbin/sshd";
	config_argv[1] = (char *)"-t";
	config_argv[2] = (char *)"-f";
	config_argv[3] = (char *)"/etc/ssh/sshd_config";
	config_argv[4] = NULL;
	config_child = fork();
	if (config_child == 0) {
		char *environment[2];
		environment[0] = (char *)"PATH=/bin:/sbin";
		environment[1] = NULL;
		execve(config_argv[0], config_argv, environment);
		_exit(127);
	}
	if (config_child > 0) {
		(void)waitpid(config_child, &config_status, 0);
		sayf("ssh-daemon: config-test status=%d\n", config_status);
	}
	primitive_checks();
	describe("/tmp/sshd.log");
	dump_log("service", "/tmp/sshd.log");
	{
		char *version_argv[3];
		version_argv[0] = (char *)"/sbin/sshd";
		version_argv[1] = (char *)"-V";
		version_argv[2] = NULL;
		run_captured("version", version_argv, "/tmp/sshd-version.log");
	}
	probe_existing("reference", 22, 20);
	probe_shape("quiet", "-d", 2225, "/tmp/sshd-quiet.log", 30, 1);
	probe_shape("stderr", "-d", 2224, NULL, 30, 0);
	probe_shape("debug", "-d", DEBUG_PORT, "/tmp/sshd-debug.log", 30, 0);
	probe_shape("daemon", "-D", DAEMON_PORT, "/tmp/sshd-daemon.log", 30, 0);
	dump_log("quiet", "/tmp/sshd-quiet.log");
	dump_log("debug", "/tmp/sshd-debug.log");
	dump_log("daemon", "/tmp/sshd-daemon.log");
	sayf("ssh-daemon: probe done\n");
	return 0;
}
