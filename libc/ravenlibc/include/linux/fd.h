/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original compatibility header for the floppy ioctl surface used
 * by mtools and busybox.  The record layouts and ioctl numbers are the
 * published Linux ABI; no UAPI text is copied.
 */
#ifndef _LINUX_FD_H
#define _LINUX_FD_H

#include <sys/ioctl.h>

struct floppy_struct {
	unsigned int size;
	unsigned int sect;
	unsigned int head;
	unsigned int track;
	unsigned int stretch;
	unsigned char gap;
	unsigned char rate;
	unsigned char spec1;
	unsigned char fmt_gap;
	const char *name;
};

#define FD_STRETCH	1
#define FD_SWAPSIDES	2
#define FD_ZEROBASED	4
#define FD_SECTBASEMASK	0x3fc
#define FD_MKSECTBASE(s)	(((s) ^ 1) << 2)
#define FD_SECTBASE(floppy)	((((floppy)->stretch & FD_SECTBASEMASK) >> 2) ^ 1)

#define FD_2M		0x4
#define FD_SIZECODEMASK	0x38
#define FD_SIZECODE(floppy)	(((((floppy)->rate & FD_SIZECODEMASK) >> 3) + 2) % 8)
#define FD_SECTSIZE(floppy) \
	(((floppy)->rate & FD_2M) ? 512 : (128 << FD_SIZECODE(floppy)))
#define FD_PERP		0x40

#define FDSETPRM	_IOW(2, 0x42, struct floppy_struct)
#define FDSETMEDIAPRM	FDSETPRM
#define FDDEFPRM	_IOW(2, 0x43, struct floppy_struct)
#define FDGETPRM	_IOR(2, 0x04, struct floppy_struct)
#define FDDEFMEDIAPRM	FDDEFPRM
#define FDGETMEDIAPRM	FDGETPRM

#define FDMSGON		_IO(2, 0x45)
#define FDMSGOFF	_IO(2, 0x46)

#define FD_FILL_BYTE	0xF6

struct format_descr {
	unsigned int device;
	unsigned int head;
	unsigned int track;
};

#define FDFMTBEG	_IO(2, 0x47)
#define FDFMTTRK	_IOW(2, 0x48, struct format_descr)
#define FDFMTEND	_IO(2, 0x49)

struct floppy_max_errors {
	unsigned int abort;
	unsigned int read_track;
	unsigned int reset;
	unsigned int recal;
	unsigned int reporting;
};

#define FDSETEMSGTRESH	_IO(2, 0x4a)
#define FDFLUSH		_IO(2, 0x4b)
#define FDSETMAXERRS	_IOW(2, 0x4c, struct floppy_max_errors)
#define FDGETMAXERRS	_IOR(2, 0x0e, struct floppy_max_errors)

#define FDRESET		_IO(2, 0x54)
#define FDRAWCMD	_IO(2, 0x58)
#define FDEJECT		_IO(2, 0x5a)

#define FD_RAW_READ		1
#define FD_RAW_WRITE		2
#define FD_RAW_NO_MOTOR		4
#define FD_RAW_DISK_CHANGE	4
#define FD_RAW_INTR		8
#define FD_RAW_SPIN		0x10
#define FD_RAW_NO_MOTOR_AFTER	0x20
#define FD_RAW_NEED_DISK	0x40
#define FD_RAW_NEED_SEEK	0x80
#define FD_RAW_MORE		0x100
#define FD_RAW_STOP_IF_FAILURE	0x200
#define FD_RAW_STOP_IF_SUCCESS	0x400
#define FD_RAW_SOFTFAILURE	0x800
#define FD_RAW_FAILURE		0x10000
#define FD_RAW_HARDFAILURE	0x20000
#define FD_RAW_CMD_SIZE		16
#define FD_RAW_REPLY_SIZE	16
#define FD_RAW_CMD_FULLSIZE	(FD_RAW_CMD_SIZE + 1 + FD_RAW_REPLY_SIZE)

struct floppy_raw_cmd {
	unsigned int flags;
	void *data;
	char *kernel_data;
	struct floppy_raw_cmd *next;
	long length;
	long phys_length;
	int buffer_length;
	unsigned char rate;
	unsigned char cmd_count;
	union {
		struct {
			unsigned char cmd[FD_RAW_CMD_SIZE];
			unsigned char reply_count;
			unsigned char reply[FD_RAW_REPLY_SIZE];
		};
		unsigned char fullcmd[FD_RAW_CMD_FULLSIZE];
	};
	int track;
	int resultcode;
	int reserved1;
	int reserved2;
};

#endif /* _LINUX_FD_H */
