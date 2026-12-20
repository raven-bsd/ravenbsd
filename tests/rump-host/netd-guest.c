/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Run the image's netd against the production hosted NIC protocol, without
 * hardware. A separate sys: provider denies hostname publication while the
 * hosted NIC exercises DHCP and independent RX.
 */
#include "../../addons/drivers/rump/src/nic.c"
#include <rump_log_line.h>
#include <time.h>
#include <unistd.h>

static struct ifnet interface;
struct ifnet *rump_host_ifnet = &interface;
static unsigned discovers;
bool rump_host_trace;

static void debug_record(const char *text, size_t length)
{
	if (length < 2 || text[length - 1] != '\n')
		_exit(70);
	raven_syscall2(RAVEN_SYSCALL_DEBUG_WRITE, (long)text, length);
}

void rump_host_printf(const char *format, ...)
{
	static struct rump_log_line line;
	char text[512];
	va_list ap;
	va_start(ap, format);
	int n = vsnprintf(text, sizeof(text), format, ap);
	va_end(ap);
	if (n > 0)
		rump_log_append(&line, debug_record, text,
		    MIN((size_t)n, sizeof(text) - 1));
}

void getmicrouptime(struct timeval *tv)
{
	struct timespec now;
	clock_gettime(CLOCK_MONOTONIC, &now);
	tv->tv_sec = now.tv_sec;
	tv->tv_usec = now.tv_nsec / 1000;
}

const char *ether_sprintf(const uint8_t *mac)
{
	(void)mac;
	return "e4:5f:01:15:8e:d2";
}

static int inspect(void *context, const void *bytes, size_t length)
{
	(void)context;
	const uint8_t *p = bytes;
	if (length < 285 || memcmp(p, "\xff\xff\xff\xff\xff\xff", 6) ||
	    memcmp(p + 6, "\xe4\x5f\x01\x15\x8e\xd2", 6) ||
	    memcmp(p + 12, "\x08\x00", 2) ||
	    memcmp(p + 34, "\x00\x44\x00\x43", 4) ||
	    memcmp(p + 278, "\x63\x82\x53\x63", 4))
		return EPROTO;
	for (size_t i = 282; i + 2 < length; i++)
		if (!memcmp(p + i, "\x35\x01\x01", 3)) {
			discovers++;
			rump_host_printf("netd-guest: DHCP DISCOVER accepted len=%zu\n",
			    length);
			return 0;
		}
	return EPROTO;
}

static int deny_hostname(void)
{
	if (raven_syscall6(RAVEN_SYSCALL_SCHEME_REGISTER,
	    (long)"sys", 3, 0, 0, 0, 0) < 0)
		return 23;
	unsigned opens = 0;
	for (;;) {
		struct SchemePacket request;
		long handle = raven_syscall2(RAVEN_SYSCALL_RECV, (long)&request,
		    sizeof(request));
		if (handle < 0)
			return 24;
		/* init probes sys: with an empty read-only open before netd starts. */
		request.status = request.opcode == 4 ? 0 : EACCES;
		if (request.opcode == 1) {
			const void *path = request.buffer_len ?
			    (const void *)(uintptr_t)request.buffer_addr : request.path;
			size_t len = request.buffer_len ? request.buffer_len : request.data_len;
			if (len == 0 && request.flags == 1) {
				request.status = 0;
				request.server_cookie = request.file_id;
			} else if (len == 9 && !memcmp(path, "/hostname", 9))
				rump_host_printf("netd-guest: hostname open %u\n", ++opens);
		}
		request.buffer_len = request.data_len = request.attach_count = 0;
		if (raven_syscall6(RAVEN_SYSCALL_SEND, handle, (long)&request,
		    sizeof(request), 0, 0, 0) < 0)
			return 25;
	}
}

static long proof_open(const char *path, unsigned flags)
{
	return raven_syscall6(RAVEN_SYSCALL_OPEN, (long)path, strlen(path),
	    flags, 0, 0, 0);
}

static int file_equals(const char *path, const char *expected)
{
	char text[80];
	long file = proof_open(path, 1);
	if (file < 0)
		return 0;
	long n = raven_syscall6(RAVEN_SYSCALL_READ, file, (long)text,
	    sizeof(text), 0, 0, 0);
	raven_syscall1(RAVEN_SYSCALL_CLOSE, file);
	return n == (long)strlen(expected) && !memcmp(text, expected, n);
}

static long write_name(long file, const char *value)
{
	return raven_syscall6(RAVEN_SYSCALL_WRITE, file, (long)value,
	    strlen(value), 0, 0, 0);
}

static int hostname_provider_round_trip_after_restart(void)
{
	static const char path[] = "sys:/hostname";
	static const char valid[] =
	    "12345678901234567890123456789012.1234567890123456789012345678901\n";
	static const char too_long[] =
	    "12345678901234567890123456789012.12345678901234567890123456789012";
	long stale = proof_open(path, 3);
	if (stale < 0 || !file_equals("svc:/sysd.gen", "1\n"))
		return 30;
	if (write_name(stale, valid) != 65 || !file_equals(path, valid)) {
		rump_host_printf("hostname: 64-byte readback failed\n");
		return 31;
	}
	if (write_name(stale, "bad/name") != -EINVAL ||
	    write_name(stale, too_long) != -EINVAL || !file_equals(path, valid))
		return 32;
	rump_host_printf("hostname: 64-byte value survived invalid writes\n");

	/* raven_proto_svc::Op::RESTART. Wait for a new generation and the
	 * replacement's own default before testing the old handle. */
	long service = proof_open("svc:/sysd", 1);
	unsigned char restart = 3, reply;
	if (service < 0 || raven_syscall6(RAVEN_SYSCALL_CALL, service,
	    (long)&restart, 1, (long)&reply, 1, 0))
		return 33;
	raven_syscall1(RAVEN_SYSCALL_CLOSE, service);
	for (unsigned i = 0; i < 100; ++i) {
		if (file_equals("svc:/sysd.gen", "2\n") && file_equals(path, "raven\n"))
			break;
		if (i == 99)
			return 34;
		struct timespec delay = {0, 50000000};
		nanosleep(&delay, NULL);
	}
	if (write_name(stale, "stale") != -EIO || !file_equals(path, "raven\n"))
		return 35;
	raven_syscall1(RAVEN_SYSCALL_CLOSE, stale);
	long fresh = proof_open(path, 3);
	if (fresh < 0 || write_name(fresh, "raven-dhcp") != 10)
		return 36;
	raven_syscall1(RAVEN_SYSCALL_CLOSE, fresh);
	if (!file_equals(path, "raven-dhcp\n"))
		return 37;
	rump_host_printf("hostname: sysd generation 2, stale EIO, republished raven-dhcp\n");
	return 0;
}

/* Run after both the configured providers and netd reached readiness. */
static int check_hostname(const char *order)
{
	static const char path[] = "sys:/hostname";
	static const char expected[] = "raven-dhcp\n";
	char text[64];
	for (unsigned i = 0; i < 80; i++) {
		long file = raven_syscall6(RAVEN_SYSCALL_OPEN, (long)path,
		    sizeof(path) - 1, 1, 0, 0, 0);
		if (!strcmp(order, "absent") && file == -ENOENT) {
			rump_host_printf("hostname: absent, network ready\n");
			return 0;
		}
		if (file < 0)
			return 26;
		long n = raven_syscall6(RAVEN_SYSCALL_READ, file, (long)text,
		    sizeof(text), 0, 0, 0);
		raven_syscall1(RAVEN_SYSCALL_CLOSE, file);
		if (n == sizeof(expected) - 1 && !memcmp(text, expected, n)) {
			rump_host_printf("hostname: %s readback raven-dhcp\n", order);
			return !strcmp(order, "late") ?
			    hostname_provider_round_trip_after_restart() : 0;
		}
		struct timespec delay = {0, 50000000};
		nanosleep(&delay, NULL);
	}
	rump_host_printf("hostname: publication missing\n");
	return 27;
}

int main(int argc, char **argv)
{
	if (argc == 2 && strcmp(argv[1], "deny-hostname") == 0)
		return deny_hostname();
	if (argc >= 2 && strcmp(argv[1], "proof") == 0) {
		for (unsigned i = 0; i < 100; i++) {
			long handle = raven_syscall6(RAVEN_SYSCALL_OPEN,
			    (long)"proof:done", 10, 1, 0, 0, 0);
			if (handle >= 0) {
				raven_syscall1(RAVEN_SYSCALL_CLOSE, handle);
				return argc == 3 ? check_hostname(argv[2]) : 0;
			}
			struct timespec delay = {0, 50000000};
			nanosleep(&delay, NULL);
		}
		return 20;
	}
	struct sockaddr_dl sdl = {0};
	interface.if_sadl = &sdl;
	interface.if_link_state = LINK_STATE_UP;
	window_len = 1048576;
	ring_offset = 4096;
	long dma = raven_syscall6(RAVEN_SYSCALL_DMA_ALLOC, 3,
	    window_len, 4096, 32, 0, 0);
	if (dma < 0)
		return 10;
	ring_handle = dma;
	long memory = raven_syscall6(RAVEN_SYSCALL_MAP, 0, dma,
	    0, 0, window_len, 3);
	if (memory < 0)
		return 11;
	raven_nic_ring_init(&ring, (void *)(memory + ring_offset));
	long server = raven_syscall6(RAVEN_SYSCALL_SCHEME_REGISTER,
	    (long)"nic", 3, 0, 0, 0, 0);
	long queue = raven_syscall1(RAVEN_SYSCALL_EVQ_CREATE, 0);
	if (server < 0 || queue < 0 ||
	    raven_syscall6(RAVEN_SYSCALL_EVQ_CTL, queue, 1, server, 1, 1, 0) < 0 ||
	    register_doorbells(queue))
		return 12;
	rump_host_printf("netd-guest: production NIC service ready\n");
	int error = 0;
	struct timeval begin, now;
	getmicrouptime(&begin);
	unsigned bells = 0;
	for (; !discovers && !error;) {
		getmicrouptime(&now);
		if (now.tv_sec - begin.tv_sec >= 12)
			break;
		struct { uint64_t cookie; uint32_t events, pad; } event;
		long count = raven_syscall6(RAVEN_SYSCALL_EVQ_WAIT, queue,
		    (long)&event, 1, 100000000, 0, 0);
		if (count == 1 && event.cookie == 3) {
			bells++;
			if (started)
				error = raven_nic_ring_transmit(&ring, inspect, NULL);
		} else if (count == 1)
			error = serve_request();
		else if (count < 0 && count != -EINTR)
			error = -count;
	}
	if (!discovers || error || !bells)
		return 16;
	/* No scheme request accompanies this RX. A blocking RECV on the
	 * doorbell would strand the frame in the shared ring. */
	static const uint8_t frame[64];
	struct timespec settle = {0, 30000000};
	nanosleep(&settle, NULL);
	rump_nic_input(frame, sizeof(frame));
	notify_client();
	struct raven_nic_header *shared = (void *)ring.memory;
	for (unsigned i = 0; i < 100; i++) {
		if (__atomic_load_n(&shared->rx_cons, __ATOMIC_ACQUIRE) == 1)
			break;
		struct timespec delay = {0, 1000000};
		nanosleep(&delay, NULL);
	}
	struct raven_nic_header h;
	memcpy(&h, ring.memory, sizeof(h));
	rump_host_printf("netd-guest: ring rx=%u/%u tx=%u/%u error=%d\n",
	    h.rx_prod, h.rx_cons, h.tx_prod, h.tx_cons, error);
	if (h.rx_prod != 1 || h.rx_cons != 1)
		return 17;
	rump_host_printf("netd-guest: TX doorbell and independent RX passed\n");
	/* Exercise a device-style prefix and standalone newline on ARM. */
	rump_host_printf("netd-guest: ");
	rump_host_printf("production netd to C NIC DHCP passed");
	rump_host_printf("\n");
	if (raven_syscall6(RAVEN_SYSCALL_SCHEME_REGISTER,
	    (long)"proof", 5, 0, 0, 0, 0) < 0)
		return 19;
	for (;;) {
		struct SchemePacket request, reply;
		long handle = raven_syscall2(RAVEN_SYSCALL_RECV, (long)&request,
		    sizeof(request));
		if (handle < 0)
			return 21;
		/* In the late case pcid started before sysd. The proof client
		 * opens this endpoint only after init has observed sys: ready. */
		if (request.opcode == 1 && argc == 2 && !strcmp(argv[1], "late")) {
			long file = raven_syscall6(RAVEN_SYSCALL_OPEN,
			    (long)"sys:", 4, 1, 0, 0, 0);
			if (file != -EACCES)
				return 28;
			rump_host_printf("hostname: unrelated early service denied\n");
		}
		reply = request;
		reply.status = request.opcode == 1 || request.opcode == 4 ? 0 : ENOSYS;
		reply.server_cookie = request.file_id;
		reply.buffer_len = reply.data_len = reply.attach_count = 0;
		if (raven_syscall6(RAVEN_SYSCALL_SEND, handle, (long)&reply,
		    sizeof(reply), 0, 0, 0) < 0)
			return 22;
	}
}
