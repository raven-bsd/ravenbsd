/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original compatibility header for the ATA/IDE geometry ioctl used
 * by the floppy and disk tools. The ioctl number and record layout are the
 * published Linux ABI; no UAPI text is copied.
 */
#ifndef _LINUX_HDREG_H
#define _LINUX_HDREG_H

#include <sys/ioctl.h>

struct hd_geometry {
	unsigned char heads;
	unsigned char sectors;
	unsigned short cylinders;
	unsigned long start;
};

#define HDIO_DRIVE_CMD_HDR_SIZE (4 * sizeof(unsigned char))
#define HDIO_DRIVE_HOB_HDR_SIZE (8 * sizeof(unsigned char))
#define HDIO_DRIVE_TASK_HDR_SIZE (8 * sizeof(unsigned char))

#define HDIO_GETGEO 0x0301
#define HDIO_GET_UNMASKINTR 0x0302
#define HDIO_GET_MULTCOUNT 0x0304
#define HDIO_GET_QDMA 0x0305
#define HDIO_SET_XFER 0x0306
#define HDIO_OBSOLETE_IDENTITY 0x0307
#define HDIO_GET_KEEPSETTINGS 0x0308
#define HDIO_GET_32BIT 0x0309
#define HDIO_GET_NOWERR 0x030a
#define HDIO_GET_DMA 0x030b
#define HDIO_GET_NICE 0x030c
#define HDIO_GET_IDENTITY 0x030d
#define HDIO_GET_WCACHE 0x030e
#define HDIO_GET_ACOUSTIC 0x030f
#define HDIO_GET_BUSSTATE 0x031a
#define HDIO_TRISTATE_HWIF 0x031b
#define HDIO_DRIVE_RESET 0x031c
#define HDIO_DRIVE_TASKFILE 0x031d
#define HDIO_DRIVE_TASK 0x031e
#define HDIO_DRIVE_CMD 0x031f
#define HDIO_DRIVE_CMD_AEB HDIO_DRIVE_TASK
#define HDIO_SET_MULTCOUNT 0x0321
#define HDIO_SET_UNMASKINTR 0x0322
#define HDIO_SET_KEEPSETTINGS 0x0323
#define HDIO_SET_32BIT 0x0324
#define HDIO_SET_NOWERR 0x0325
#define HDIO_SET_DMA 0x0326
#define HDIO_SET_PIO_MODE 0x0327
#define HDIO_SCAN_HWIF 0x0328
#define HDIO_SET_NICE 0x0329
#define HDIO_UNREGISTER_HWIF 0x032a
#define HDIO_SET_WCACHE 0x032b
#define HDIO_SET_ACOUSTIC 0x032c
#define HDIO_SET_BUSSTATE 0x032d
#define HDIO_SET_QDMA 0x032e
#define HDIO_SET_ADDRESS 0x032f

/* Bus states for HDIO_GET/SET_BUSSTATE. */
enum {
	BUSSTATE_OFF = 0,
	BUSSTATE_ON,
	BUSSTATE_TRISTATE
};

/* ATA task-file command codes used by the drive-control tools. */
#define WIN_NOP 0x00
#define WIN_SRST 0x08
#define WIN_DEVICE_RESET 0x08
#define WIN_RECAL 0x10
#define WIN_RESTORE WIN_RECAL
#define WIN_READ 0x20
#define WIN_READ_ONCE 0x21
#define WIN_READ_LONG 0x22
#define WIN_READ_LONG_ONCE 0x23
#define WIN_READ_EXT 0x24
#define WIN_READDMA_EXT 0x25
#define WIN_READDMA_QUEUED_EXT 0x26
#define WIN_READ_NATIVE_MAX_EXT 0x27
#define WIN_MULTREAD_EXT 0x29
#define WIN_WRITE 0x30
#define WIN_WRITE_ONCE 0x31
#define WIN_WRITE_LONG 0x32
#define WIN_WRITE_LONG_ONCE 0x33
#define WIN_WRITE_EXT 0x34
#define WIN_WRITEDMA_EXT 0x35
#define WIN_WRITEDMA_QUEUED_EXT 0x36
#define WIN_SET_MAX_EXT 0x37
#define WIN_MULTWRITE_EXT 0x39
#define WIN_WRITE_VERIFY 0x3c
#define WIN_VERIFY 0x40
#define WIN_VERIFY_ONCE 0x41
#define WIN_VERIFY_EXT 0x42
#define WIN_FORMAT 0x50
#define WIN_INIT 0x60
#define WIN_SEEK 0x70
#define WIN_DIAGNOSE 0x90
#define WIN_SPECIFY 0x91
#define WIN_DOWNLOAD_MICROCODE 0x92
#define WIN_STANDBYNOW2 0x94
#define WIN_STANDBY2 0x96
#define WIN_SETIDLE2 0x97
#define WIN_CHECKPOWERMODE2 0x98
#define WIN_SLEEPNOW2 0x99
#define WIN_PACKETCMD 0xa0
#define WIN_PIDENTIFY 0xa1
#define WIN_QUEUED_SERVICE 0xa2
#define WIN_SMART 0xb0
#define WIN_MULTREAD 0xc4
#define WIN_MULTWRITE 0xc5
#define WIN_SETMULT 0xc6
#define WIN_READDMA_QUEUED 0xc7
#define WIN_READDMA 0xc8
#define WIN_READDMA_ONCE 0xc9
#define WIN_WRITEDMA 0xca
#define WIN_WRITEDMA_ONCE 0xcb
#define WIN_WRITEDMA_QUEUED 0xcc
#define WIN_GETMEDIASTATUS 0xda
#define WIN_ACKMEDIACHANGE 0xdb
#define WIN_POSTBOOT 0xdc
#define WIN_PREBOOT 0xdd
#define WIN_DOORLOCK 0xde
#define WIN_DOORUNLOCK 0xdf
#define WIN_STANDBYNOW1 0xe0
#define WIN_IDLEIMMEDIATE 0xe1
#define WIN_STANDBY 0xe2
#define WIN_SETIDLE1 0xe3
#define WIN_READ_BUFFER 0xe4
#define WIN_CHECKPOWERMODE1 0xe5
#define WIN_SLEEPNOW1 0xe6
#define WIN_FLUSH_CACHE 0xe7
#define WIN_FLUSHCACHE WIN_FLUSH_CACHE
#define WIN_WRITE_BUFFER 0xe8
#define WIN_WRITE_SAME 0xe9
#define WIN_FLUSH_CACHE_EXT 0xea
#define WIN_IDENTIFY 0xec
#define WIN_MEDIAEJECT 0xed
#define WIN_IDENTIFY_DMA 0xee
#define WIN_SETFEATURES 0xef
#define WIN_SECURITY_SET_PASS 0xf1
#define WIN_SECURITY_UNLOCK 0xf2
#define WIN_SECURITY_ERASE_PREPARE 0xf3
#define WIN_SECURITY_ERASE_UNIT 0xf4
#define WIN_SECURITY_FREEZE_LOCK 0xf5
#define WIN_SECURITY_DISABLE 0xf6
#define WIN_READ_NATIVE_MAX 0xf8
#define WIN_SET_MAX 0xf9

/* The modern identity layout carries hw_config in place of the retired word93. */
#define __NEW_HD_DRIVE_ID

struct hd_driveid {
	unsigned short	config;
	unsigned short	cyls;
	unsigned short	reserved2;
	unsigned short	heads;
	unsigned short	track_bytes;
	unsigned short	sector_bytes;
	unsigned short	sectors;
	unsigned short	vendor0;
	unsigned short	vendor1;
	unsigned short	vendor2;
	unsigned char	serial_no[20];
	unsigned short	buf_type;
	unsigned short	buf_size;
	unsigned short	ecc_bytes;
	unsigned char	fw_rev[8];
	unsigned char	model[40];
	unsigned char	max_multsect;
	unsigned char	vendor3;
	unsigned short	dword_io;
	unsigned char	vendor4;
	unsigned char	capability;
	unsigned short	reserved50;
	unsigned char	vendor5;
	unsigned char	tPIO;
	unsigned char	vendor6;
	unsigned char	tDMA;
	unsigned short	field_valid;
	unsigned short	cur_cyls;
	unsigned short	cur_heads;
	unsigned short	cur_sectors;
	unsigned short	cur_capacity0;
	unsigned short	cur_capacity1;
	unsigned char	multsect;
	unsigned char	multsect_valid;
	unsigned int	lba_capacity;
	unsigned short	dma_1word;
	unsigned short	dma_mword;
	unsigned short  eide_pio_modes;
	unsigned short  eide_dma_min;
	unsigned short  eide_dma_time;
	unsigned short  eide_pio;
	unsigned short  eide_pio_iordy;
	unsigned short	words69_70[2];
	unsigned short	words71_74[4];
	unsigned short  queue_depth;
	unsigned short  words76_79[4];
	unsigned short  major_rev_num;
	unsigned short  minor_rev_num;
	unsigned short  command_set_1;
	unsigned short  command_set_2;
	unsigned short  cfsse;
	unsigned short  cfs_enable_1;
	unsigned short  cfs_enable_2;
	unsigned short  csf_default;
	unsigned short  dma_ultra;
	unsigned short	trseuc;
	unsigned short	trsEuc;
	unsigned short	CurAPMvalues;
	unsigned short	mprc;
	unsigned short	hw_config;
	unsigned short	acoustic;
	unsigned short	msrqs;
	unsigned short	sxfert;
	unsigned short	sal;
	unsigned int	spg;
	unsigned long long lba_capacity_2;
	unsigned short	words104_125[22];
	unsigned short	last_lun;
	unsigned short	word127;
	unsigned short	dlf;
	unsigned short  csfo;
	unsigned short	words130_155[26];
	unsigned short	word156;
	unsigned short	words157_159[3];
	unsigned short	cfa_power;
	unsigned short	words161_175[15];
	unsigned short	words176_205[30];
	unsigned short	words206_254[49];
	unsigned short	integrity_word;
};

#endif /* _LINUX_HDREG_H */
