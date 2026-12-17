/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#include <raven_platform.h>
#include <raven_host_syscall.h>
#include <raven_host_wire.h>
#include <sys/wait.h>
#include <unistd.h>
#include <time.h>

void rump_host_printf(const char *format, ...)
{
	char text[256];
	va_list ap;
	va_start(ap, format);
	int n = vsnprintf(text, sizeof(text), format, ap);
	va_end(ap);
	if (n > 0)
		raven_syscall2(RAVEN_SYSCALL_DEBUG_WRITE, (long)text,
		    MIN((size_t)n, sizeof(text) - 1));
}
static int service(void)
{
	const uint8_t mac[6] = {2, 0, 0, 0, 0, 1};
	struct timespec delay = {0, 150000000};
	nanosleep(&delay, NULL);
	long server = raven_syscall6(RAVEN_SYSCALL_SCHEME_REGISTER,
	    (long)"plat", 4, 0, 0, 0, 0);
	if (server < 0)
		return 10;
	for (int closed = 0; closed < 2;) {
		struct SchemePacket request, reply;
		long handle = raven_syscall2(RAVEN_SYSCALL_RECV, (long)&request,
		    sizeof(request));
		if (handle < 0)
			return 11;
		reply = request;
		reply.status = 0;
		reply.data_len = reply.buffer_len = reply.attach_count = 0;
		if (request.opcode == 1) {
			const void *path = request.buffer_len ?
			    (const void *)(uintptr_t)request.buffer_addr : request.path;
			size_t n = request.buffer_len ? request.buffer_len : request.data_len;
			if (n != 3 || memcmp(path, "mac", 3) || request.flags != 1)
				return 12;
			reply.server_cookie = request.file_id;
		} else if (request.opcode == 2) {
			if (request.buffer_len != 6)
				return 13;
			memcpy((void *)(uintptr_t)request.buffer_addr, mac, 6);
			reply.buffer_len = 6;
		} else if (request.opcode == 4) {
			closed++;
		} else {
			return 14;
		}
		if (raven_syscall6(RAVEN_SYSCALL_SEND, handle, (long)&reply,
		    sizeof(reply), 0, 0, 0) < 0)
			return 15;
	}
	return 0;
}
int main(void)
{
	pid_t child = fork();
	if (child < 0)
		return 1;
	if (child == 0)
		_exit(service());
	for (int i = 0; i < 2; i++) {
		uint8_t mac[6];
		int error = rump_platform_mac(mac);
		if (error || memcmp(mac, "\2\0\0\0\0\1", 6)) {
			rump_host_printf("platform-guest: lookup error=%d\n", error);
			return 2;
		}
		rump_host_printf("platform-guest: %s native MAC passed\n",
		    i ? "immediate" : "delayed");
	}
	int status;
	if (waitpid(child, &status, 0) != child || status != 0)
		return 3;
	rump_host_printf("platform-guest: close ownership passed\n");
	return 0;
}
