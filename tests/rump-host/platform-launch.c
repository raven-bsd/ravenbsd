/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#include <raven_platform.h>
#include <raven_host_syscall.h>
#include <raven_host_wire.h>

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

int main(void)
{
	rump_host_printf("platform-launch: devd child MAC lookup\n");
	for (int i = 0; i < 2; i++) {
		uint8_t mac[6];
		int error = rump_platform_mac(mac);
		if (error || memcmp(mac, "\2\0\0\0\0\1", sizeof(mac))) {
			rump_host_printf("platform-launch: MAC failed error=%d\n", error);
			return error ? error : 1;
		}
	}
	rump_host_printf("platform-launch: real platd MAC passed twice\n");
	long server = raven_syscall6(RAVEN_SYSCALL_SCHEME_REGISTER,
	    (long)"macproof", 8, 0, 0, 0, 0);
	if (server < 0) {
		rump_host_printf("platform-launch: readiness failed error=%ld\n", -server);
		return 1;
	}
	/* Keep the driver alive, like GENET. svcd opens this marker only after
	 * both production-adapter reads succeeded, then runs the platform client. */
	for (;;) {
		struct SchemePacket request, reply;
		long handle = raven_syscall2(RAVEN_SYSCALL_RECV, (long)&request,
		    sizeof(request));
		if (handle < 0)
			return 1;
		reply = request;
		reply.status = request.opcode == 1 || request.opcode == 4 ? 0 : ENOSYS;
		reply.server_cookie = request.file_id;
		reply.data_len = reply.buffer_len = reply.attach_count = 0;
		if (raven_syscall6(RAVEN_SYSCALL_SEND, handle, (long)&reply,
		    sizeof(reply), 0, 0, 0) < 0)
			return 1;
	}
}
