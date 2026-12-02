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
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

#define DEBUG_PORT 2222
#define DAEMON_PORT 2223
#define READY_TICKS 300
#define BANNER_MAX 64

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

static int
wait_listener(int port, int ticks)
{
	int index;

	for (index = 0; index < ticks; index++) {
		int fd = connect_loopback(port);
		if (fd >= 0) {
			(void)close(fd);
			return index;
		}
		(void)poll(NULL, 0, 100);
	}
	return -1;
}

static pid_t
start_sshd(const char *shape, int port, const char *log)
{
	char port_text[16];
	char log_option[64];
	char *argv[12];
	pid_t child;
	int index = 0;

	snprintf(port_text, sizeof(port_text), "%d", port);
	snprintf(log_option, sizeof(log_option), "LogLevel=DEBUG3");
	argv[index++] = (char *)"/sbin/sshd";
	argv[index++] = (char *)shape;
	argv[index++] = (char *)"-E";
	argv[index++] = (char *)log;
	argv[index++] = (char *)"-p";
	argv[index++] = port_text;
	argv[index++] = (char *)"-f";
	argv[index++] = (char *)"/etc/ssh/sshd_config";
	argv[index++] = (char *)"-o";
	argv[index++] = log_option;
	argv[index++] = (char *)"-o";
	argv[index++] = (char *)"PidFile=/tmp/sshd-daemon.pid";
	argv[index] = NULL;

	child = fork();
	if (child < 0) {
		say_errno("fork");
		return -1;
	}
	if (child == 0) {
		char *environment[2];
		environment[0] = (char *)"PATH=/bin:/sbin";
		environment[1] = NULL;
		sayf("ssh-daemon: child %s argv:", shape);
		for (int position = 0; argv[position] != NULL; position++)
			sayf(" %s", argv[position]);
		sayf("\n");
		execve(argv[0], argv, environment);
		say_errno("execve");
		_exit(127);
	}
	return child;
}

static void
probe_shape(const char *name, const char *shape, int port, const char *log)
{
	unsigned char banner[BANNER_MAX];
	char hex[BANNER_MAX * 3 + 1];
	char text[BANNER_MAX + 1];
	pid_t child;
	int ready;
	int fd;
	int polled;
	int length;
	int index;

	(void)unlink(log);
	child = start_sshd(shape, port, log);
	if (child < 0) {
		sayf("ssh-daemon: %s start failed\n", name);
		return;
	}
	ready = wait_listener(port, READY_TICKS);
	sayf("ssh-daemon: %s ready tick=%d pid=%d\n", name, ready, (int)child);
	if (ready < 0) {
		sayf("ssh-daemon: %s no listener\n", name);
		goto stop;
	}
	fd = connect_loopback(port);
	if (fd < 0) {
		say_errno("connect");
		goto stop;
	}
	sayf("ssh-daemon: %s connected fd=%d\n", name, fd);
	{
		struct pollfd item;
		item.fd = fd;
		item.events = POLLIN;
		item.revents = 0;
		polled = poll(&item, 1, 5000);
		sayf("ssh-daemon: %s poll=%d revents=0x%x errno=%d\n", name, polled,
		    (unsigned)item.revents, errno);
	}
	length = (int)read(fd, banner, sizeof(banner));
	if (length < 0) {
		say_errno("read");
		length = 0;
	}
	sayf("ssh-daemon: %s banner len=%d\n", name, length);
	if (length > 0) {
		for (index = 0; index < length; index++)
			snprintf(hex + index * 3, sizeof(hex) - (size_t)index * 3,
			    "%02x ", banner[index]);
		memcpy(text, banner, (size_t)length);
		text[length] = '\0';
		for (index = 0; index < length; index++)
			if (text[index] == '\r' || text[index] == '\n')
				text[index] = ' ';
		sayf("ssh-daemon: %s banner hex=%s\n", name, hex);
		sayf("ssh-daemon: %s banner text=%s\n", name, text);
	}
	(void)close(fd);

stop:
	(void)kill(child, SIGTERM);
	for (index = 0; index < 50; index++) {
		if (waitpid(child, NULL, WNOHANG) == child)
			break;
		(void)poll(NULL, 0, 100);
	}
	(void)waitpid(child, NULL, WNOHANG);
}

static const char *const log_markers[] = {
	"Server listening",
	"rexec",
	"sshd-session",
	"fork",
	"Forked",
	"child ",
	"startup pipe",
	"setsid",
	"pipe",
	"fatal",
	"error",
	"Connection from",
	"Accepted",
	"connection",
	"LOCAL",
	"network sockets",
	"debug",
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
	size_t used = 0;
	int fd;
	int keep = 0;
	char current[512];
	int length;

	fd = open(path, O_RDONLY);
	if (fd < 0) {
		say_errno("log open");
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
				*newline = '\0';
				if (line_matters(start) && keep < 60) {
					snprintf(line, sizeof(line), "%s\n", start);
					(void)raven_debug_write(line, strlen(line));
					keep++;
				}
				start = newline + 1;
			}
			used = strlen(start);
			memmove(current, start, used + 1);
		}
	}
	if (used > 0 && keep < 60) {
		current[used] = '\0';
		if (line_matters(current)) {
			snprintf(line, sizeof(line), "%s\n", current);
			(void)raven_debug_write(line, strlen(line));
		}
	}
	(void)close(fd);
	sayf("ssh-daemon: %s log end\n", name);
}

int
main(void)
{
	sayf("ssh-daemon: probe start\n");
	sayf("ssh-daemon: uid=%d euid=%d cwd-probe\n", (int)getuid(), (int)geteuid());
	probe_shape("debug", "-d", DEBUG_PORT, "/tmp/sshd-debug.log");
	probe_shape("daemon", "-D", DAEMON_PORT, "/tmp/sshd-daemon.log");
	dump_log("debug", "/tmp/sshd-debug.log");
	dump_log("daemon", "/tmp/sshd-daemon.log");
	sayf("ssh-daemon: probe done\n");
	return 0;
}
