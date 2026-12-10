// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// Entry point of the Linux KPI host process. devd transfers the e1000 BAR,
// configuration page, one DMA buffer and the legacy IRQ handle; this program
// maps them, opens the additional DMA windows the 256-entry RX ring needs, and
// invokes the unmodified driver through the KPI shim.

#include <linux/kpi_all.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define RAVEN_MAP 0x40
#define RAVEN_OPEN 0x61
#define RAVEN_DMA_INFO 0x73
#define RAVEN_DMA_SYNC 0x77
#define RAVEN_SELF_PROC 0
#define RAVEN_HANDLE_NONE 0xffffffffu
#define RAVEN_PROT_READ 1
#define RAVEN_PROT_WRITE 2
#define RAVEN_MAP_PACK(prot) ((prot) | (0 << 8))
#define RAVEN_OPEN_READ 1
#define KPI_DMA_WINDOWS 12

struct raven_dma_info {
	uint64_t bus_addr;
	uint64_t len;
	uint32_t flags;
	uint32_t pad;
};

static long raven_syscall6(long nr, long a0, long a1, long a2, long a3,
			   long a4, long a5)
{
	register long r10 __asm__("r10") = a3;
	register long r8 __asm__("r8") = a4;
	register long r9 __asm__("r9") = a5;
	long ret;

	__asm__ __volatile__("syscall"
			     : "=a"(ret)
			     : "a"(nr), "D"(a0), "S"(a1), "d"(a2),
			       "r"(r10), "r"(r8), "r"(r9)
			     : "rcx", "r11", "memory");
	return ret;
}

static long raven_syscall2(long nr, long a0, long a1)
{
	long ret;

	__asm__ __volatile__("syscall"
			     : "=a"(ret)
			     : "a"(nr), "D"(a0), "S"(a1)
			     : "rcx", "r11", "memory");
	return ret;
}

static long raven_syscall3(long nr, long a0, long a1, long a2)
{
	long ret;

	__asm__ __volatile__("syscall"
			     : "=a"(ret)
			     : "a"(nr), "D"(a0), "S"(a1), "d"(a2)
			     : "rcx", "r11", "memory");
	return ret;
}

static long raven_map(void *handle, unsigned long length, int write)
{
	long address;
	int prot = RAVEN_PROT_READ | (write ? RAVEN_PROT_WRITE : 0);

	address = raven_syscall6(RAVEN_MAP, RAVEN_SELF_PROC, (long)handle, 0, 0,
				 (long)length, RAVEN_MAP_PACK(prot));
	if (address < 0)
		return -1;
	return address;
}

int kpi_host_dma_sync(int handle, uint64_t offset, uint64_t len, int op)
{
	return (int)raven_syscall6(RAVEN_DMA_SYNC, handle, (long)offset,
				   (long)len, op, 0, 0);
}

static long raven_open(const char *path, int flags)
{
	return raven_syscall3(RAVEN_OPEN, (long)path, (long)strlen(path), flags);
}

static struct raven_dma_info *kpi_dma_info(int handle)
{
	static struct raven_dma_info info;

	memset(&info, 0, sizeof(info));
	if (raven_syscall2(RAVEN_DMA_INFO, handle, (long)&info) < 0)
		return NULL;
	return &info;
}

static void add_dma_window(int handle)
{
	struct raven_dma_info *info = kpi_dma_info(handle);
	long address;

	if (info == NULL) {
		kpi_log("linux-kpi: dma info failed for handle %d\n", handle);
		return;
	}
	address = raven_map((void *)(long)handle, (unsigned long)info->len, 1);
	if (address < 0) {
		kpi_log("linux-kpi: dma map failed for handle %d\n", handle);
		return;
	}
	kpi_add_dma_window(handle, (unsigned char *)address, info->bus_addr,
			   info->len);
	kpi_log("linux-kpi: dma window bus=0x%llx len=%llu\n",
	       (unsigned long long)info->bus_addr,
	       (unsigned long long)info->len);
}

static int open_extra_windows(const char *device)
{
	char path[96];
	int opened = 1;
	int index;

	for (index = 0; index < KPI_DMA_WINDOWS - 1; index++) {
		long handle;

		snprintf(path, sizeof(path), "pci:/%s/dma", device);
		handle = raven_open(path, RAVEN_OPEN_READ);
		if (handle < 0) {
			kpi_log("linux-kpi: extra dma open failed after %d: %ld\n",
			       opened, handle);
			break;
		}
		add_dma_window((int)handle);
		opened++;
	}
	return opened;
}

static const char *argument(int argc, char **argv, const char *prefix)
{
	int index;

	for (index = 1; index < argc; index++) {
		if (strncmp(argv[index], prefix, strlen(prefix)) == 0)
			return argv[index] + strlen(prefix);
	}
	return NULL;
}

int main(int argc, char **argv)
{
	const char *bar_text = argument(argc, argv, "bar_size=");
	const char *dma_text = argument(argc, argv, "dma=");
	const char *irq_text = argument(argc, argv, "irq=");
	const char *device = argument(argc, argv, "device=");
	unsigned long bar_size = bar_text != NULL ? strtoul(bar_text, NULL, 10) : 131072;
	unsigned long dma_size = dma_text != NULL ? strtoul(dma_text, NULL, 10) : 65536;
	int irq_line = irq_text != NULL ? (int)strtol(irq_text, NULL, 10) : 11;
	unsigned long config_size = 4096;
	long bar;
	long config;
	int extra;

	if (device == NULL)
		device = "00:04.0";
	kpi_log("linux-kpi: device=%s bar_size=%lu dma=%lu irq=%d\n", device,
	       bar_size, dma_size, irq_line);
	add_dma_window(5);
	extra = open_extra_windows(device);
	kpi_log("linux-kpi: dma windows=%d\n", extra);
	bar = raven_map((void *)3, bar_size, 1);
	if (bar < 0) {
		kpi_log("linux-kpi: BAR map failed\n");
		return 1;
	}
	config = raven_map((void *)4, config_size, 0);
	if (config < 0) {
		kpi_log("linux-kpi: config map failed\n");
		return 1;
	}
	kpi_log("linux-kpi: bar=0x%lx config=0x%lx\n", bar, config);
	kpi_set_resources((unsigned long)bar, bar_size, (unsigned long)config,
			  config_size, 6, irq_line);
	return kpi_run_driver();
}
