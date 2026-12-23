/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#include <raven_nic.h>
#ifdef RUMP_HOST_BWFM
#include <raven_bwfm.h>
#endif
#include <raven_nic_ring.h>
#include <raven_host_syscall.h>
#include <raven_host_wire.h>
#include <net/if_ether.h>
#include <sys/callout.h>
#include <sys/intr.h>
#include <sys/workqueue.h>

static struct raven_nic_ring ring;
static bool started;
static bool test_mode, quit;
static int ring_fault;
static int ring_handle;
static int (*irq_hook)(void *);
static void *irq_hook_ctx;
static long rx_event = -1, tx_event = -1, link_event = -1;
static int reported_link;
static bool notified_tx;
static uint32_t reported_rx_prod, reported_tx_cons;
static size_t window_len, ring_offset;
static bool reported_rx, reported_tx;
static bool reported_start, reported_status;
static uint64_t started_us;
#ifdef RUMP_HOST_BWFM
static bool direct_consumer;
#endif
static struct {
	bool used;
	uint64_t id;
	unsigned kind; /* 0: text, 1: start, 2: stop, 3: test shutdown */
	size_t length, cursor;
	char text[256];
} files[64];

/* User events are process-local handles. Transfer each direction separately
 * with only the right needed by the client. Never trust a handle in DMA. */
static int
register_doorbells(long queue)
{
	rx_event = raven_syscall1(RAVEN_SYSCALL_EVENT_CREATE, 0);
	tx_event = raven_syscall1(RAVEN_SYSCALL_EVENT_CREATE, 0);
	/* Optional for compatibility with the polling client. */
	link_event = raven_syscall1(RAVEN_SYSCALL_EVENT_CREATE, 0);
	reported_link = rump_host_ifnet->if_link_state;
	if (rx_event < 0 || tx_event < 0 ||
	    raven_syscall6(RAVEN_SYSCALL_EVQ_CTL, queue, 1, tx_event, 8, 3, 0) < 0)
		return EIO;
	return 0;
}

static void
report_ring(void)
{
	const struct raven_nic_header *h = (const void *)ring.memory;
	/* Only the consumer's RX index and producer's TX index belong to the
	 * peer. Use the same publication ordering as the packet path. */
	uint32_t rx_cons = __atomic_load_n(&h->rx_cons, __ATOMIC_ACQUIRE);
	uint32_t tx_prod = __atomic_load_n(&h->tx_prod, __ATOMIC_ACQUIRE);
	rump_host_printf("rump-host: ring rx=%u/%u tx=%u/%u "
	    "drops=%llu bad=%llu fault=%d\n", ring.rx_prod, rx_cons,
	    tx_prod, ring.tx_cons, (unsigned long long)ring.rx_drops,
	    (unsigned long long)ring.tx_bad, ring_fault);
}

static void
notify_client(void)
{
	/* Link changes can occur with both rings idle. Keep a separate event
	 * so the client need not open :info on every packet completion. */
	int link = rump_host_ifnet->if_link_state;
	bool changed = link_event >= 0 && reported_link != link &&
	    raven_syscall2(RAVEN_SYSCALL_EVENT_SIGNAL, link_event, 1) >= 0;
	if (changed)
		reported_link = link;
	/* One wake per batch, after both packet and completion publication. */
	if ((reported_rx_prod != ring.rx_prod || reported_tx_cons != ring.tx_cons) &&
	    raven_syscall2(RAVEN_SYSCALL_EVENT_SIGNAL, rx_event, 1) >= 0) {
		reported_rx_prod = ring.rx_prod;
		reported_tx_cons = ring.tx_cons;
	}
	if (changed && started)
		report_ring();
}

static uint64_t
wait_ns(void)
{
	struct raven_nic_header *h = (void *)ring.memory;
	/* Legacy clients publish silently. Also retry promptly if the driver
	 * left a descriptor queued for lack of private TX clusters. */
	/* A failed doorbell leaves the last published counters behind. Retry
	 * that notification even when the TX ring has already drained. */
	bool retry = started && (!notified_tx ||
	    (link_event >= 0 && reported_link != rump_host_ifnet->if_link_state) ||
	    reported_rx_prod != ring.rx_prod || reported_tx_cons != ring.tx_cons ||
	    __atomic_load_n(&h->tx_prod, __ATOMIC_ACQUIRE) != ring.tx_cons);
	return rump_host_callout_wait_ns(retry ? 1000000 : 250000000);
}

void
rump_nic_input(const void *frame, size_t n)
{
#ifdef RUMP_HOST_BWFM
	if (!raven_bwfm_online())
		return;
#endif
	if (!started || ring.memory == NULL || ring_fault)
		return;
	int error = raven_nic_ring_receive(&ring, frame, n);
	if (rump_host_trace && !error && !reported_rx) {
		rump_host_printf("rump-host: first RX delivered len=%zu\n", n);
		reported_rx = true;
	}
	if (error == EPROTO)
		ring_fault = error;
}

static int
transmit(void *context, const void *frame, size_t n)
{
#ifdef RUMP_HOST_BWFM
	const uint8_t *p = frame;
	if (!raven_bwfm_online() || n < ETHER_HDR_LEN ||
	    (p[12] == 0x88 && (p[13] == 0x8e || p[13] == 0x6c)))
		return 0; /* discard revoked traffic and private protocol frames */
#endif
	struct ifnet *ifp = context;
	if (ifp->if_snd.ifq_len >= ifp->if_snd.ifq_maxlen)
		return ENOBUFS;
	struct mbuf *m = rump_m_getcl_tx();
	if (m == NULL)
		return ENOBUFS;
	memcpy(m->m_data, frame, n);
	m->m_len = m->m_pkthdr.len = n;
	int error = ifq_enqueue(ifp, m);
	if (!error)
		if_schedule_deferred_start(ifp);
	if (rump_host_trace && !error && !reported_tx) {
		rump_host_printf("rump-host: first TX accepted len=%zu\n", n);
		reported_tx = true;
	}
	return error;
}

static int
open_file(struct SchemePacket *request, struct SchemePacket *reply)
{
	char path[32];
	const void *bytes = request->path;
	size_t length = request->data_len;
	if (request->buffer_len) {
		bytes = (const void *)(uintptr_t)request->buffer_addr;
		length = request->buffer_len;
	}
	if (bytes == NULL || length >= sizeof(path))
		return ENAMETOOLONG;
	memcpy(path, bytes, length);
	path[length] = 0;
	if (memchr(path, 0, length) != NULL)
		return EINVAL;
#ifdef RUMP_HOST_BWFM
	if (!raven_bwfm_access(path, request->euid, direct_consumer))
		return EACCES;
#endif
	bool tx = strcmp(path, "tx-event") == 0;
	bool rx = strcmp(path, "rx-event") == 0;
	bool carrier = strcmp(path, "link-event") == 0;
	bool writable = tx || strcmp(path, "start") == 0 ||
	    strcmp(path, "stop") == 0 || strcmp(path, "quit") == 0;
	if (!(request->flags & (writable ? 2 : 1)))
		return EACCES;
	if (tx || rx || carrier || strcmp(path, "ring") == 0) {
		long source = tx ? tx_event : rx ? rx_event : carrier ? link_event : ring_handle;
		if (source < 0)
			return ENOENT;
		long dup = raven_syscall2(RAVEN_SYSCALL_HANDLE_DUP, source, UINT32_MAX);
		if (dup < 0)
			return -dup;
		reply->flags |= 0x8000;
		reply->attach_count = 1;
		reply->attach[0].handle = dup;
		/* SIGNAL, READ, or the existing DMA rights respectively. */
		reply->attach[0].rights_mask = tx ? (1u << 6) : (rx || carrier) ? 1u : 0;
		return 0;
	}
	unsigned i;
	for (i = 0; i < __arraycount(files); i++)
		if (!files[i].used)
			break;
	if (i == __arraycount(files))
		return EMFILE;
	const char *link = rump_host_ifnet->if_link_state == LINK_STATE_UP ?
	    "up" : "down";
	const char *mac = ether_sprintf(CLLADDR(rump_host_ifnet->if_sadl));
	int n;
	files[i].kind = 0;
#ifdef RUMP_HOST_BWFM
	if (!strcmp(path, "manage")) {
		files[i].kind = 4;
		n = 0;
	} else
#endif
	if (strcmp(path, "info") == 0) {
		n = snprintf(files[i].text, sizeof(files[i].text),
		    "mac=%s\nmtu=1500\nlink=%s\nring_offset=%zu\n"
		    "ring_len=%d\nrx=%d\ntx=%d\npool=%d\ndma=%zu\n",
		    mac, link, ring_offset, RUMP_NIC_RING_LEN, RUMP_NIC_RING_COUNT,
		    RUMP_NIC_RING_COUNT, RUMP_NIC_POOL_LEN, window_len);
	} else if (strcmp(path, "mac") == 0) {
		n = snprintf(files[i].text, sizeof(files[i].text), "%s\n", mac);
	} else if (strcmp(path, "mtu") == 0) {
		n = snprintf(files[i].text, sizeof(files[i].text), "1500\n");
	} else if (strcmp(path, "link") == 0) {
		n = snprintf(files[i].text, sizeof(files[i].text), "%s\n", link);
	} else if (path[0] == 0 || strcmp(path, "/") == 0) {
		n = snprintf(files[i].text, sizeof(files[i].text),
		    "info\nmac\nmtu\nlink\nring\nrx-event\ntx-event\nlink-event\nstart\nstop\n");
	} else if (writable) {
		if (strcmp(path, "quit") == 0 && !test_mode)
			return EPERM;
		n = 0;
		files[i].kind = strcmp(path, "start") == 0 ? 1 :
		    strcmp(path, "stop") == 0 ? 2 : 3;
	} else {
		return ENOENT;
	}
	if (n < 0 || (size_t)n >= sizeof(files[i].text))
		return EOVERFLOW;
	files[i].length = n;
	files[i].cursor = 0;
	files[i].id = request->file_id;
	files[i].used = true;
	reply->server_cookie = request->file_id;
	return 0;
}

static int
dispatch(struct SchemePacket *request, struct SchemePacket *reply)
{
	if (request->version != 1 || request->data_len > MAX_PATH ||
	    request->buffer_len > 4 * 1024 * 1024)
		return EPROTO;
	if (request->opcode == 1)
		return open_file(request, reply);
	unsigned i;
	for (i = 0; i < __arraycount(files); i++)
		if (files[i].used && files[i].id == request->file_id)
			break;
	if (i == __arraycount(files))
		return EBADF;
#ifdef RUMP_HOST_BWFM
	if (files[i].kind == 4 && request->opcode != 4) {
		if (request->euid != 0)
			return EACCES;
		void *buf = (void *)(uintptr_t)request->buffer_addr;
		if (!buf || !request->buffer_len)
			return EINVAL;
		if (request->opcode == 2) {
			size_t written = 0;
			int error = raven_bwfm_status(buf, request->buffer_len, &written);
			reply->buffer_len = written;
			return error;
		}
		if (request->opcode != 3 || request->buffer_len > 100)
			return EINVAL;
		int error = raven_bwfm_command(buf, request->buffer_len);
		if (!error)
			reply->buffer_len = request->buffer_len;
		return error;
	}
	if (request->opcode == 3 && !direct_consumer)
		return EACCES;
#endif
	switch (request->opcode) {
	case 2: {
		if (files[i].kind != 0)
			return EBADF;
		size_t pos = request->flags & 1 ? request->offset : files[i].cursor;
		size_t n = pos < files[i].length ?
		    MIN(files[i].length - pos, request->buffer_len) : 0;
		if (n && !request->buffer_addr)
			return EFAULT;
		if (n)
			memcpy((void *)(uintptr_t)request->buffer_addr,
			    files[i].text + pos, n);
		if (!(request->flags & 1))
			files[i].cursor += n;
		reply->buffer_len = n;
		return 0;
	}
	case 3:
		if (!files[i].kind)
			return EBADF;
		started = files[i].kind == 1;
		notified_tx = false;
		if (started && !reported_start) {
			struct timeval now;
			getmicrouptime(&now);
			started_us = (uint64_t)now.tv_sec * 1000000 + now.tv_usec;
			if (rump_host_trace)
				rump_host_printf("rump-host: nic client started\n");
			reported_start = true;
		}
		if (files[i].kind == 3)
			quit = true;
		reply->buffer_len = request->buffer_len;
		return 0;
	case 4:
		files[i].used = false;
		return 0;
	case 6: {
		uint64_t ino = request->file_id, size = files[i].length;
		uint64_t blocks = (size + 511) / 512;
		uint32_t mode = 0100000 | (files[i].kind ? 0222 : 0444), nlink = 1;
		memset(reply->data, 0, sizeof(reply->data));
		memcpy(reply->data, &ino, 8);
		memcpy(reply->data + 8, &size, 8);
		memcpy(reply->data + 16, &blocks, 8);
		memcpy(reply->data + 48, &mode, 4);
		memcpy(reply->data + 52, &nlink, 4);
		reply->data_len = 64;
		return 0;
	}
	default:
		return ENOSYS;
	}
}

static int
serve_request(void)
{
	struct SchemePacket request, reply;
	memset(&request, 0, sizeof(request));
	long handle = raven_syscall2(RAVEN_SYSCALL_RECV, (long)&request,
	    sizeof(request));
	if (handle < 0)
		return -handle;
	reply = request;
	reply.buffer_len = reply.data_len = reply.attach_count = 0;
	reply.flags &= ~0x8000;
#ifdef RUMP_HOST_BWFM
	direct_consumer = raven_syscall6(RAVEN_SYSCALL_PROC_NAMESPACE,
	    handle, RAVEN_REQUIRE_EXACT, (long)"wlan", sizeof("wlan") - 1, 0, 0) == 0;
#endif
	reply.status = dispatch(&request, &reply);
	long result = raven_syscall6(RAVEN_SYSCALL_SEND, handle, (long)&reply,
	    sizeof(reply), 0, 0, 0);
	if (reply.attach_count)
		raven_syscall1(RAVEN_SYSCALL_HANDLE_CLOSE, reply.attach[0].handle);
	if (result < 0 && request.opcode == 1 && !reply.attach_count) {
		for (unsigned i = 0; i < __arraycount(files); i++)
			if (files[i].used && files[i].id == request.file_id)
				files[i].used = false;
	}
	/* A cancelled/dead client is isolated from the hardware service. */
	return 0;
}

void
rump_nic_set_irq_hook(int (*hook)(void *), void *ctx)
{
	irq_hook = hook;
	irq_hook_ctx = ctx;
}

int
rump_nic_serve_mem(int mem_handle, void *memory, size_t mem_len,
    int irq_handle, const char *scheme_name, bool test)
{
	if (!rump_host_ifnet || !rump_host_ifnet->if_init ||
	    memory == NULL || mem_len < RUMP_NIC_RING_LEN || scheme_name == NULL)
		return ENXIO;
	ring_handle = mem_handle;
	test_mode = test;
	window_len = mem_len;
	ring_offset = 0;
	raven_nic_ring_init(&ring, memory);
	struct ifnet *ifp = rump_host_ifnet;
	if (rump_host_trace)
		rump_host_printf("rump-host: %s interface init\n", ifp->if_xname);
	IFNET_LOCK(ifp);
	ifp->if_flags |= IFF_UP;
	int error = ifp->if_init(ifp);
	IFNET_UNLOCK(ifp);
#ifdef RUMP_HOST_BWFM
	/* Keep the management endpoint available for retry after correcting
	 * a rejected runtime configuration. No link until WPA completes. */
	if (error)
		rump_host_printf("bwfm: station init failed error=%d\n", error);
#else
	if (error)
		return error;
#endif
	long server = raven_syscall6(RAVEN_SYSCALL_SCHEME_REGISTER,
	    (long)scheme_name, (long)strlen(scheme_name), 0, 0, 0, 0);
	if (server < 0)
		return -server;
	long queue = raven_syscall1(RAVEN_SYSCALL_EVQ_CREATE, 0);
	if (queue < 0)
		return -queue;
	if (raven_syscall6(RAVEN_SYSCALL_EVQ_CTL, queue, 1, server, 1, 1, 0) < 0 ||
	    raven_syscall6(RAVEN_SYSCALL_EVQ_CTL, queue, 1, irq_handle, 8, 2, 0) < 0 ||
	    register_doorbells(queue))
		return EIO;
	if (raven_syscall1(RAVEN_SYSCALL_IRQ_ACK, irq_handle) < 0)
		return EIO;
	rump_host_printf("rump-host: serving %s: through %s\n", scheme_name, ifp->if_xname);
	for (;;) {
		struct { uint64_t cookie; uint32_t events, pad; } events[1];
		long count = raven_syscall6(RAVEN_SYSCALL_EVQ_WAIT, queue,
		    (long)events, 1, wait_ns(), 0, 0);
		if (count < 0 && count != -EINTR)
			return -count;
		for (long i = 0; i < count && i < 1; i++) {
			if (events[i].cookie == 1)
				serve_request();
			else if (events[i].cookie == 2) {
				if (irq_hook != NULL) {
					int err = irq_hook(irq_hook_ctx);
					if (err != 0 && err != EINTR)
						return err;
				} else {
					rump_host_intr_wait(1);
				}
			} else if (events[i].cookie == 3 && started)
				notified_tx = true;
		}
		rump_host_callout_run();
#ifdef RUMP_HOST_BWFM
		raven_bwfm_poll();
#endif
		if (started && !ring_fault)
			ring_fault = raven_nic_ring_transmit(&ring, transmit, ifp);
		rump_host_softint_run();
		rump_host_workqueue_run();
		notify_client();
		if (ring_fault || quit) {
			IFNET_LOCK(ifp);
			ifp->if_stop(ifp, 1);
			IFNET_UNLOCK(ifp);
			rump_host_printf("rump-host: %s: service stopped error=%d\n",
			    scheme_name, ring_fault);
			return ring_fault;
		}
	}
}

int
rump_nic_serve(bus_dma_tag_t tag, int dma_handle, size_t dma_len, int irq_handle,
    bool test)
{
	bus_dma_segment_t segment;
	int segments;
	void *memory;
	struct { uint64_t bus, length; uint32_t flags, pad; } info;
	if (!rump_host_ifnet || !rump_host_ifnet->if_init)
		return ENXIO;
	int error = bus_dmamem_alloc(tag, RUMP_NIC_RING_LEN, 4096, 0,
	    &segment, 1, &segments, BUS_DMA_WAITOK);
	if (error)
		return error;
	error = bus_dmamem_map(tag, &segment, 1, RUMP_NIC_RING_LEN, &memory, 0);
	if (error)
		return error;
	if (raven_syscall2(RAVEN_SYSCALL_DMA_INFO, dma_handle, (long)&info) < 0 ||
	    info.length != dma_len || segment.ds_addr < info.bus ||
	    segment.ds_addr - info.bus > dma_len - RUMP_NIC_RING_LEN)
		return EINVAL;
	ring_handle = dma_handle;
	test_mode = test;
	window_len = dma_len;
	ring_offset = segment.ds_addr - info.bus;
	raven_nic_ring_init(&ring, memory);
	/* Keep one private TX cluster per shared TX buffer out of the RX refill pool. */
	error = rump_dma_reserve_tx(RUMP_NIC_TX_BUFFERS);
	if (error)
		return error;
	struct ifnet *ifp = rump_host_ifnet;
	if (rump_host_trace)
		rump_host_printf("rump-host: %s interface init\n", ifp->if_xname);
	IFNET_LOCK(ifp);
	ifp->if_flags |= IFF_UP;
	error = ifp->if_init(ifp);
	IFNET_UNLOCK(ifp);
	if (error)
		return error;
	if (rump_host_trace)
		rump_host_printf("rump-host: %s interface initialized; register nic:\n",
		    ifp->if_xname);
	long server = raven_syscall6(RAVEN_SYSCALL_SCHEME_REGISTER,
	    (long)"nic", 3, 0, 0, 0, 0);
	if (server < 0)
		return -server;
	long queue = raven_syscall1(RAVEN_SYSCALL_EVQ_CREATE, 0);
	if (queue < 0)
		return -queue;
	if (raven_syscall6(RAVEN_SYSCALL_EVQ_CTL, queue, 1, server, 1, 1, 0) < 0 ||
	    raven_syscall6(RAVEN_SYSCALL_EVQ_CTL, queue, 1, irq_handle, 8, 2, 0) < 0 ||
	    register_doorbells(queue))
		return EIO;
	/* Legacy IRQ grants start masked; EVQ subscription does not arm them. */
	if (raven_syscall1(RAVEN_SYSCALL_IRQ_ACK, irq_handle) < 0)
		return EIO;
	rump_host_printf("rump-host: serving nic: through %s\n", ifp->if_xname);
	for (;;) {
		/* Level-ready scheme sources can appear repeatedly in one EVQ batch.
		 * Receive exactly once per readiness observation. */
		struct { uint64_t cookie; uint32_t events, pad; } events[1];
		long count = raven_syscall6(RAVEN_SYSCALL_EVQ_WAIT, queue,
		    (long)events, 1, wait_ns(), 0, 0);
		if (count < 0 && count != -EINTR)
			return -count;
		for (long i = 0; i < count && i < 1; i++) {
			if (events[i].cookie == 1)
				serve_request();
			else if (events[i].cookie == 2)
				rump_host_intr_wait(1);
			else if (events[i].cookie == 3 && started)
				notified_tx = true;
		}
		rump_host_callout_run();
		if (started && !ring_fault)
			ring_fault = raven_nic_ring_transmit(&ring, transmit, ifp);
		if (rump_host_trace && started && !reported_status) {
			struct timeval now;
			getmicrouptime(&now);
			uint64_t us = (uint64_t)now.tv_sec * 1000000 + now.tv_usec;
			if (us - started_us >= 5000000) {
				report_ring();
				reported_status = true;
			}
		}
		rump_host_softint_run();
		rump_host_workqueue_run();
		notify_client();
		if (ring_fault || quit) {
			IFNET_LOCK(ifp);
			ifp->if_stop(ifp, 1);
			IFNET_UNLOCK(ifp);
			rump_host_printf("rump-host: nic service stopped error=%d\n", ring_fault);
			return ring_fault;
		}
	}
}
