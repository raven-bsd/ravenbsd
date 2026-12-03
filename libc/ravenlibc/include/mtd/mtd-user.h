/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original compatibility header for the memory-technology-device
 * user ABI used by the flash applets.  The record layouts, ioctl request
 * numbers and mode values are the published Linux UAPI ABI facts; no UAPI
 * text is copied.  The comments and names are written for this tree.
 */
#ifndef _MTD_MTD_USER_H
#define _MTD_MTD_USER_H

#include <sys/ioctl.h>
#include <linux/types.h>

#ifndef __kernel_loff_t
typedef long long __kernel_loff_t;
#endif

/* The device classes a character MTD device reports through MEMGETINFO. */
#define MTD_ABSENT		0
#define MTD_RAM			1
#define MTD_ROM			2
#define MTD_NORFLASH		3
#define MTD_NANDFLASH		4
#define MTD_DATAFLASH		6
#define MTD_UBIVOLUME		7
#define MTD_MLCNANDFLASH	8

struct erase_info_user {
	__u32 start;
	__u32 length;
};

struct erase_info_user64 {
	__u64 start;
	__u64 length;
};

struct mtd_oob_buf {
	__u32 start;
	__u32 length;
	unsigned char *ptr;
};

struct mtd_oob_buf64 {
	__u64 start;
	__u32 pad;
	__u32 length;
	__u64 usr_ptr;
};

struct mtd_info_user {
	__u8 type;
	__u32 flags;
	__u32 size;
	__u32 erasesize;
	__u32 writesize;
	__u32 oobsize;
	__u64 padding;
};

struct region_info_user {
	__u32 offset;
	__u32 erasesize;
	__u32 numblocks;
	__u32 regionindex;
};

struct otp_info {
	__u32 start;
	__u32 length;
	__u32 locked;
};

/* Legacy out-of-band placement description accepted by MEMGETOOBSEL. */
struct nand_oobinfo {
	__u32 useecc;
	__u32 eccbytes;
	__u32 oobfree[8][2];
	__u32 eccpos[32];
};

/* Error-correction placement selectors for struct nand_oobinfo.useecc. */
#define MTD_NANDECC_OFF		0
#define MTD_NANDECC_PLACE	1
#define MTD_NANDECC_AUTOPLACE	2
#define MTD_NANDECC_PLACEONLY	3
#define MTD_NANDECC_AUTOPL_USR	4

/* One-time-programmable mode selectors. */
#define MTD_OTP_OFF		0
#define MTD_OTP_FACTORY		1
#define MTD_OTP_USER		2

/* Per-descriptor data modes selected by MTDFILEMODE. */
#define MTD_FILE_MODE_NORMAL		0
#define MTD_FILE_MODE_OTP_FACTORY	1
#define MTD_FILE_MODE_OTP_USER		2
#define MTD_FILE_MODE_RAW		3

#define MEMGETINFO		_IOR('M', 1, struct mtd_info_user)
#define MEMERASE		_IOW('M', 2, struct erase_info_user)
#define MEMWRITEOOB		_IOWR('M', 3, struct mtd_oob_buf)
#define MEMREADOOB		_IOWR('M', 4, struct mtd_oob_buf)
#define MEMLOCK			_IOW('M', 5, struct erase_info_user)
#define MEMUNLOCK		_IOW('M', 6, struct erase_info_user)
#define MEMGETREGIONCOUNT	_IOR('M', 7, int)
#define MEMGETREGIONINFO	_IOWR('M', 8, struct region_info_user)
#define MEMGETOOBSEL		_IOR('M', 10, struct nand_oobinfo)
#define MEMGETBADBLOCK		_IOW('M', 11, __kernel_loff_t)
#define MEMSETBADBLOCK		_IOW('M', 12, __kernel_loff_t)
#define OTPSELECT		_IOR('M', 13, int)
#define OTPGETREGIONCOUNT	_IOW('M', 14, int)
#define OTPGETREGIONINFO	_IOW('M', 15, struct otp_info)
#define OTPLOCK			_IOR('M', 16, struct otp_info)
#define MTDFILEMODE		_IO('M', 19)
#define MEMERASE64		_IOW('M', 20, struct erase_info_user64)
#define MEMWRITEOOB64		_IOWR('M', 21, struct mtd_oob_buf64)
#define MEMREADOOB64		_IOWR('M', 22, struct mtd_oob_buf64)
#define MEMISLOCKED		_IOR('M', 23, struct erase_info_user)
#define OTPERASE		_IOW('M', 25, struct otp_info)

#endif /* _MTD_MTD_USER_H */
