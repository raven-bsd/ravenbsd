/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * rump host entry point.  devd matched a PCI function, opened its BAR, its
 * configuration page and one IRQ object and transferred those handles to this
 * separate add-on process.  The process maps the two memory objects, starts
 * the unmodified NetBSD lib/librumpuser runtime, and runs the NetBSD
 * autoconf chain mainbus -> pci -> driver in the rump shim.
 *
 * Console output uses the kernel debug sink: a driver-host process has no
 * inherited stdio descriptor, and aprint(9) is routed through the same sink
 * in the shim.
 */

#include <rump_kpi.h>
#include <sys/bus.h>
#include <dev/pci/pcivar.h>

#include <rump/rumpuser.h>
#include <raven_host_syscall.h>
#include <raven_nic.h>
#ifdef RUMP_HOST_GENET
#include <raven_platform.h>
#endif
#ifdef RUMP_HOST_BWFM
#include <raven_bwfm.h>
#endif

#define RUMP_HOST_BAR_HANDLE 3
#define RUMP_HOST_CONFIG_HANDLE 4
#define RUMP_HOST_DMA_HANDLE 5
#define RUMP_HOST_IRQ_HANDLE_NO_DMA 5
#define RUMP_HOST_IRQ_HANDLE_DMA 6

struct raven_dma_info {
	uint64_t bus_addr;
	uint64_t len;
	uint32_t flags;
	uint32_t pad;
};

#define RUMP_HOST_CONFIG_SIZE 4096
#define RUMP_HOST_CONF_PATH "/etc/rump-host.conf"

extern struct cfdata rump_cfdata[];

struct pci_chipset rump_host_pc;

static const char *
host_argument(int argc, char **argv, const char *prefix)
{
	int i;
	size_t len = strlen(prefix);

	for (i = 1; i < argc; i++) {
		if (strncmp(argv[i], prefix, len) == 0)
			return argv[i] + len;
	}
	return NULL;
}

/*
 * The devd-test profile runs init, pcid, devd and svcctl only: there is no
 * VFS or devfs server in this profile, so an absolute open reaches the host
 * kernel and returns ENOENT.  The probe proves the unmodified rumpuser file
 * descriptor path is wired into the process; it does not claim file data
 * access, which needs a mounted file system served by a VFS.
 */
static int
host_probe_fd(void)
{
	static const char *const paths[] = {
		RUMP_HOST_CONF_PATH,
		"/dev/null",
		NULL,
	};
	struct rumpuser_iovec iov;
	char buf[64];
	size_t done;
	int i, fd, error;

	for (i = 0; paths[i] != NULL; i++) {
		error = rumpuser_open(paths[i], RUMPUSER_OPEN_RDONLY, &fd);
		if (error != 0) {
			rump_host_printf("rump-host: fd path=%s open=%d\n",
			    paths[i], error);
			continue;
		}
		memset(buf, 0, sizeof(buf));
		iov.iov_base = buf;
		iov.iov_len = sizeof(buf) - 1;
		done = 0;
		error = rumpuser_iovread(fd, &iov, 1, RUMPUSER_IOV_NOSEEK,
		    &done);
		(void)rumpuser_close(fd);
		rump_host_printf("rump-host: fd path=%s open=0 read=%d "
		    "bytes=%zu text=%s\n", paths[i], error, done, buf);
	}
	return 0;
}

static void
host_fill_attach_args(struct pci_attach_args *pa, unsigned int bus,
    unsigned int device, unsigned int function, unsigned int irq_line)
{
	memset(pa, 0, sizeof(*pa));
	pa->pa_pc = &rump_host_pc;
	pa->pa_bus = bus;
	pa->pa_device = device;
	pa->pa_function = function;
	pa->pa_tag = pci_make_tag(&rump_host_pc, (int)bus, (int)device,
	    (int)function);
	pa->pa_id = pci_conf_read(&rump_host_pc, pa->pa_tag, PCI_ID_REG);
	pa->pa_class = pci_conf_read(&rump_host_pc, pa->pa_tag, PCI_CLASS_REG);
	pa->pa_intrline = irq_line;
	pa->pa_rawintrpin = 1;
	pa->pa_intrpin = 1;
	pa->pa_flags = PCI_FLAGS_MEM_OKAY;
}

int
main(int argc, char **argv)
{
	for (int i = 1; i < argc; i++)
		if (strcmp(argv[i], "trace=1") == 0)
			rump_host_trace = true;
#ifdef RUMP_HOST_GENET
	int error = rump_genet_main(argc, argv);
	rump_host_printf("rump-host: GENET exit error=%d\n", error);
	return error;
#elif defined(RUMP_HOST_BWFM)
	int error = rump_bwfm_main(argc, argv);
	rump_host_printf("rump-host: bwfm exit error=%d\n", error);
	return error;
#else
	const char *device_text = host_argument(argc, argv, "device=");
	const char *bar_text = host_argument(argc, argv, "bar_size=");
	const char *bar_index_text = host_argument(argc, argv, "bar=");
	const char *irq_text = host_argument(argc, argv, "irq=");
	const char *dma_text = host_argument(argc, argv, "dma=");
	int vioif_mode = host_argument(argc, argv, "vioif=1") != NULL;
	unsigned long bar_size = bar_text != NULL ?
	    strtoul(bar_text, NULL, 10) : 0;
	unsigned int irq_line = irq_text != NULL ?
	    (unsigned int)strtoul(irq_text, NULL, 10) : 0;
	unsigned int bus = 0, device_no = 0, function = 0;
	struct rump_host_bar bar;
	struct pci_attach_args pa;
	struct pcibus_attach_args pba;
	struct raven_dma_info dma_info;
	bus_dma_tag_t dma_tag = NULL;
	device_t mainbus, pci, attached;
	void *config, *dma = NULL;
	int irq_handle, error;

	if (device_text == NULL)
		device_text = "00:04.0";
	if (host_argument(argc, argv, "msix=1") != NULL) {
		rump_host_printf("rump-host: MSI-X is not supported by the legacy core\n");
		return 2;
	}
	if (bar_size == 0 || bar_size > 16 * 1024 * 1024) {
		rump_host_printf("rump-host: invalid bar_size=%s\n",
		    bar_text != NULL ? bar_text : "absent");
		return 2;
	}
	if (sscanf(device_text, "%x:%x.%x", &bus, &device_no, &function) != 3) {
		rump_host_printf("rump-host: invalid device=%s\n", device_text);
		return 2;
	}
	irq_handle = dma_text != NULL ? RUMP_HOST_IRQ_HANDLE_DMA :
	    RUMP_HOST_IRQ_HANDLE_NO_DMA;
	if (bar_index_text != NULL)
		rump_host_set_bar((int)strtoul(bar_index_text, NULL, 10));

	bar.base = rump_host_map(RUMP_HOST_BAR_HANDLE, (bus_size_t)bar_size, 1);
	if (bar.base == NULL) {
		rump_host_printf("rump-host: BAR map failed\n");
		return 1;
	}
	bar.size = (bus_size_t)bar_size;
	config = rump_host_map(RUMP_HOST_CONFIG_HANDLE, RUMP_HOST_CONFIG_SIZE, 1);	if (config == NULL) {
		rump_host_printf("rump-host: config map failed\n");
		return 1;
	}
	if (dma_text != NULL) {
		unsigned long dma_len = strtoul(dma_text, NULL, 10);

		dma = rump_host_map(RUMP_HOST_DMA_HANDLE, (bus_size_t)dma_len, 1);
		if (dma == NULL) {
			rump_host_printf("rump-host: DMA map failed\n");
			return 1;
		}
		memset(&dma_info, 0, sizeof(dma_info));
		if (raven_syscall2(RAVEN_SYSCALL_DMA_INFO,
		    RUMP_HOST_DMA_HANDLE, (long)&dma_info) < 0) {
			rump_host_printf("rump-host: DMA info failed\n");
			return 1;
		}
		rump_host_dma_configure(RUMP_HOST_DMA_HANDLE, dma,
		    (bus_size_t)dma_info.len, dma_info.bus_addr);
		error = bus_dma_tag_create(NULL, 0, 0, 0, BUS_SPACE_MAXADDR,
		    NULL, NULL, (bus_size_t)dma_info.len, 64,
		    (bus_size_t)dma_info.len, 0, NULL, NULL, &dma_tag);
		if (error != 0) {
			rump_host_printf("rump-host: DMA tag failed error=%d\n",
			    error);
			return 1;
		}
		rump_host_printf("rump-vioif: dma handle=%d bus=0x%llx len=%llu "
		    "flags=0x%x\n", RUMP_HOST_DMA_HANDLE,
		    (unsigned long long)dma_info.bus_addr,
		    (unsigned long long)dma_info.len, dma_info.flags);
		if (rump_bus_dma_selftest(dma_tag) != 0) {
			rump_host_printf("rump-vioif: dma selftest failed\n");
			return 1;
		}
	}
	rump_host_printf("rump-host: device=%s bar_size=%lu bar=%p config=%p "
	    "irq=%u irq_handle=%d\n", device_text, bar_size, bar.base, config,
	    irq_line, irq_handle);

	error = rump_host_attach_backend(device_text, "pci", device_no,
	    function, irq_line, &bar, config, RUMP_HOST_CONFIG_SIZE);
	if (error != 0) {
		rump_host_printf("rump-host: backend attach failed error=%d\n",
		    error);
		return 1;
	}
	rump_host_set_irq_handle(irq_handle);

	error = rump_host_runtime_init();
	if (error != 0) {
		rump_host_printf("rump-host: rump runtime init failed error=%d\n",
		    error);
		return 1;
	}
	config_init(rump_cfdata);
	(void)host_probe_fd();

	mainbus = config_rootfound("mainbus", NULL);
	if (mainbus == NULL) {
		rump_host_printf("rump-host: mainbus did not attach\n");
		return 1;
	}

	memset(&pba, 0, sizeof(pba));
	pba.pba_pc = &rump_host_pc;
	pba.pba_bus = (int)bus;
	pba.pba_sub = (int)bus;
	pci = config_found(mainbus, &pba, NULL, NULL);
	if (pci == NULL) {
		rump_host_printf("rump-host: pci bus did not attach\n");
		return 1;
	}

	host_fill_attach_args(&pa, bus, device_no, function, irq_line);
	pa.pa_dmat = dma_tag;
	pa.pa_dmat64 = dma_tag;
	rump_host_printf("rump-host: pci id=0x%08x class=0x%08x\n", pa.pa_id,
	    pa.pa_class);
	attached = config_found(pci, &pa, NULL, NULL);
	if (attached == NULL) {
		rump_host_printf("rump-host: driver did not attach\n");
		return 1;
	}
	if (vioif_mode)
		return rump_vioif_prove();
	if (host_argument(argc, argv, "serve") != NULL && dma != NULL)
		return rump_nic_serve(dma_tag, RUMP_HOST_DMA_HANDLE,
		    dma_info.len, irq_handle, host_argument(argc, argv, "test=1") != NULL);
	if (rump_host_interrupts() != 1) {
		rump_host_printf("rump-host: interrupt count=%d\n",
		    rump_host_interrupts());
		return 1;
	}
	rump_host_printf("rump-host: pass\n");
	return 0;
#endif
}
