/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#include <assert.h>
#include "../../../addons/drivers/rump/src/nic.c"

static struct ifnet interface;
struct ifnet *rump_host_ifnet = &interface;
static long duplicated = -1;
static unsigned prints;
bool rump_host_trace;
void rump_host_printf(const char *fmt, ...) { (void)fmt; prints++; }
void getmicrouptime(struct timeval *tv) { tv->tv_sec = 10; tv->tv_usec = 0; }
long raven_syscall2(long nr, long h, long rights)
{
	assert(nr == RAVEN_SYSCALL_HANDLE_DUP && rights == UINT32_MAX);
	duplicated = h;
	return 99;
}
const char *ether_sprintf(const uint8_t *mac)
{
	(void)mac;
	return "02:00:00:00:00:01";
}

int main(void)
{
	struct sockaddr_dl sdl = {0};
	interface.if_sadl = &sdl;
	interface.if_link_state = LINK_STATE_UP;
	window_len = 1048576;
	ring_offset = 4096;
	ring_handle = 4;
	struct SchemePacket request = {.version = 1, .opcode = 1,
	    .flags = 1, .file_id = 42, .data_len = 4};
	struct SchemePacket reply = {0};
	memcpy(request.path, "info", 4);
	assert(dispatch(&request, &reply) == 0 && reply.server_cookie == 42);
	char output[256] = {0};
	request.opcode = 2;
	request.flags = 0;
	request.buffer_addr = (uintptr_t)output;
	request.buffer_len = sizeof(output);
	assert(dispatch(&request, &reply) == 0);
	assert(strstr(output, "link=up\nring_offset=4096\nring_len=34816\n"));
	assert(strstr(output, "rx=8\ntx=8\npool=32768\ndma=1048576\n"));
	assert(reply.buffer_len == strlen(output));
	assert(dispatch(&request, &reply) == 0 && reply.buffer_len == 0);
	request.flags = 1;
	request.offset = 4;
	request.buffer_len = 17;
	assert(dispatch(&request, &reply) == 0 && reply.buffer_len == 17);
	assert(memcmp(output, "02:00:00:00:00:01", 17) == 0);
	request.opcode = 4;
	assert(dispatch(&request, &reply) == 0);
	assert(dispatch(&request, &reply) == EBADF);

	request = (struct SchemePacket){.version = 1, .opcode = 1,
	    .flags = 1, .file_id = 43, .data_len = 5};
	memcpy(request.path, "start", 5);
	assert(dispatch(&request, &reply) == EACCES);
	request.flags = 2;
	assert(dispatch(&request, &reply) == 0);
	request.opcode = 3;
	request.buffer_len = 1;
	assert(dispatch(&request, &reply) == 0 && started);
	assert(prints == 0 && started_us == 10000000);
	for (unsigned i = 0; i < 1024; i++)
		assert(dispatch(&request, &reply) == 0 && started);
	assert(prints == 0);
	rump_host_trace = true;
	reported_start = false;
	assert(dispatch(&request, &reply) == 0 && started);
	assert(prints == 1);
	request.opcode = 4;
	assert(dispatch(&request, &reply) == 0);
	request.opcode = 1;
	request.flags = 1;
	request.buffer_len = 0;
	request.data_len = 4;
	memcpy(request.path, "ring", 4);
	assert(dispatch(&request, &reply) == 0);
	assert(duplicated == 4 && reply.attach_count == 1);
	assert(reply.attach[0].handle == 99 && reply.flags & 0x8000);
	request.data_len = 8;
	memcpy(request.path, "rx-event", 8);
	assert(dispatch(&request, &reply) == ENOENT);
	rx_event = 11;
	tx_event = 12;
	assert(dispatch(&request, &reply) == 0 && duplicated == 11);
	assert(reply.attach[0].rights_mask == 1);
	memcpy(request.path, "tx-event", 8);
	assert(dispatch(&request, &reply) == EACCES);
	request.flags = 2;
	assert(dispatch(&request, &reply) == 0 && duplicated == 12);
	assert(reply.attach[0].rights_mask == 64);
	request.data_len = 10;
	memcpy(request.path, "link-event", 10);
	assert(dispatch(&request, &reply) == EACCES);
	request.flags = 1;
	link_event = 13;
	assert(dispatch(&request, &reply) == 0 && duplicated == 13);
	assert(reply.attach[0].rights_mask == 1);
	request.data_len = MAX_PATH + 1;
	assert(dispatch(&request, &reply) == EPROTO);
	puts("nic control: info, read/EOF/pread, rights, start, ring attachment passed");
	return 0;
}
