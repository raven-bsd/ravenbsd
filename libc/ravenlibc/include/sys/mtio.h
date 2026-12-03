/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original compatibility header for the magnetic-tape ioctl ABI.
 * The record layouts, operation codes and ioctl numbers are the published
 * Linux MTIO ABI; no UAPI text is copied.
 */
#ifndef _SYS_MTIO_H_
#define _SYS_MTIO_H_

#include <stdint.h>
#include <sys/types.h>

/* The published Linux ioctl encoding.  This libc's <sys/ioccom.h> is the
 * FreeBSD encoding, so the Linux-compatible headers encode their numbers
 * explicitly instead of using _IOW/_IOR. */
#define __RAVEN_LINUX_IOC(dir, type, nr, size) \
	((unsigned long)(((dir) << 30) | ((type) << 8) | (nr) | ((size) << 16)))
#define __RAVEN_LINUX_IOW(type, nr, val) \
	__RAVEN_LINUX_IOC(1, (type), (nr), sizeof(val))
#define __RAVEN_LINUX_IOR(type, nr, val) \
	__RAVEN_LINUX_IOC(2, (type), (nr), sizeof(val))
#define __RAVEN_LINUX_IORW(type, nr, val) \
	__RAVEN_LINUX_IOC(3, (type), (nr), sizeof(val))

struct mtop {
	short mt_op;
	int mt_count;
};

struct mtget {
	long mt_type;
	long mt_resid;
	long mt_dsreg;
	long mt_gstat;
	long mt_erreg;
	int32_t mt_fileno;
	int32_t mt_blkno;
};

struct mtpos {
	long mt_blkno;
};

#define MTIOCTOP		__RAVEN_LINUX_IOW('m', 1, struct mtop)
#define MTIOCGET		__RAVEN_LINUX_IOR('m', 2, struct mtget)
#define MTIOCPOS		__RAVEN_LINUX_IOR('m', 3, struct mtpos)
#define MTIOCRESTPOS		__RAVEN_LINUX_IOR('m', 7, int)

/* Operations for the `mt_op' field of `struct mtop'. */
#define MTWEOF			0
#define MTFSF			1
#define MTBSF			2
#define MTFSR			3
#define MTBSR			4
#define MTREW			5
#define MTOFFL			6
#define MTNOP			7
#define MTRETEN			8
#define MTBSFM			9
#define MTFSFM			10
#define MTEOM			11
#define MTERASE			12
#define MTRAS1			13
#define MTRAS2			14
#define MTRAS3			15
#define MTSETBLK		20
#define MTSETDENSITY		21
#define MTSEEK			22
#define MTTELL			23
#define MTSETPART		24
#define MTMKPART		25
#define MTWEOFI			26
#define MTSETDRVBUFFER		27
#define MTCOMPRESSION		28
#define MTLOCK			29
#define MTUNLOCK		30
#define MTLOAD			31
#define MTUNLOAD		32
#define MTWSM			33

/* `mt_dsreg' and `mt_gstat' bits. */
#define GMT_EOF			0x80000000
#define GMT_BOT			0x40000000
#define GMT_EOT			0x20000000
#define GMT_SM			0x10000000
#define GMT_EOD			0x08000000
#define GMT_WR_PROT		0x04000000
#define GMT_OFFLINE		0x02000000
#define GMT_ONLINE		0x01000000
#define GMT_D_6250		0x00800000
#define GMT_D_1600		0x00400000
#define GMT_D_800		0x00200000
#define GMT_DR_OPEN		0x00100000
#define GMT_IM_REP_EN		0x00080000
#define GMT_CLN			0x00040000

#endif /* _SYS_MTIO_H_ */
