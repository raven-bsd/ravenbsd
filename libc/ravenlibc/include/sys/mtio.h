/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original compatibility header for the magnetic-tape ioctl
 * surface.  The record layouts, operation numbers and ioctl requests are the
 * published ABI facts used by the tape utility; no UAPI or BSD text is
 * copied.  The operation set is the Linux one the utility compiles against.
 */
#ifndef _SYS_MTIO_H_
#define _SYS_MTIO_H_

#include <sys/ioctl.h>

/* One MTIOCTOP command: an operation selector and its repeat count. */
struct mtop {
	short mt_op;
	int mt_count;
};

/* MTIOCGET result: the device and residual state after the last operation. */
struct mtget {
	long mt_type;
	long mt_resid;
	long mt_dsreg;
	long mt_gstat;
	long mt_erreg;
	long mt_fileno;
	long mt_blkno;
};

/* MTIOCPOS result: the current tape block number. */
struct mtpos {
	long mt_blkno;
};

#define MTRESET		0
#define MTFSF		1
#define MTBSF		2
#define MTFSR		3
#define MTBSR		4
#define MTWEOF		5
#define MTREW		6
#define MTOFFL		7
#define MTNOP		8
#define MTRETEN		9
#define MTBSFM		10
#define MTFSFM		11
#define MTEOM		12
#define MTERASE		13
#define MTRAS1		14
#define MTRAS2		15
#define MTRAS3		16
#define MTSETBLK	20
#define MTSETDENSITY	21
#define MTSEEK		22
#define MTTELL		23
#define MTSETDRVBUFFER	24
#define MTFSS		25
#define MTBSS		26
#define MTWSM		27
#define MTLOCK		28
#define MTUNLOCK	29
#define MTLOAD		30
#define MTUNLOAD	31
#define MTCOMPRESSION	32
#define MTSETPART	33
#define MTMKPART	34
#define MTWEOFI		35

/* Buffering selector values accepted by MTSETDRVBUFFER. */
#define MT_ST_BUFFER_WRITES	0x1
#define MT_ST_ASYNC_WRITES	0x2
#define MT_ST_READ_AHEAD	0x4
#define MT_ST_DEBUGGING		0x8
#define MT_ST_TWO_FM		0x10
#define MT_ST_FAST_MTEOM	0x20
#define MT_ST_AUTO_LOCK		0x40
#define MT_ST_DEF_WRITES	0x80
#define MT_ST_CAN_BSR		0x100
#define MT_ST_NO_BLKLIMS	0x200
#define MT_ST_CAN_PARTITIONS	0x400
#define MT_ST_SCSI2LOGICAL	0x800
#define MT_ST_SYSV		0x1000
#define MT_ST_NOWAIT		0x2000
#define MT_ST_SILI		0x4000
#define MT_ST_NOWAIT_EOF	0x8000

#define MTIOCTOP	_IOW('m', 1, struct mtop)
#define MTIOCGET	_IOR('m', 2, struct mtget)
#define MTIOCPOS	_IOR('m', 3, struct mtpos)

#endif /* _SYS_MTIO_H_ */
