/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original compatibility header for the memory-technology-device
 * ioctl ABI used by the flash tools.  The record layouts, ioctl numbers and
 * constant values are the published Linux MTD ABI; no UAPI text is copied.
 */
#ifndef __MTD_USER_H__
#define __MTD_USER_H__

#include <linux/types.h>

/* The published Linux ioctl encoding; see <sys/mtio.h> for why this libc does
 * not reuse the FreeBSD _IOW/_IOR encoding for Linux-compatible headers. */
#define __RAVEN_LINUX_IOC(dir, type, nr, size) \
	((unsigned long)(((dir) << 30) | ((type) << 8) | (nr) | ((size) << 16)))
#define __RAVEN_LINUX_IO(type, nr) \
	__RAVEN_LINUX_IOC(0, (type), (nr), 0)
#define __RAVEN_LINUX_IOW(type, nr, val) \
	__RAVEN_LINUX_IOC(1, (type), (nr), sizeof(val))
#define __RAVEN_LINUX_IOR(type, nr, val) \
	__RAVEN_LINUX_IOC(2, (type), (nr), sizeof(val))
#define __RAVEN_LINUX_IORW(type, nr, val) \
	__RAVEN_LINUX_IOC(3, (type), (nr), sizeof(val))

struct mtd_info_user {
	__u8 type;
	__u32 flags;
	__u32 size;
	__u32 erasesize;
	__u32 writesize;
	__u32 oobsize;
	__u64 padding;
};

typedef struct mtd_info_user mtd_info_t;

struct erase_info_user {
	__u32 start;
	__u32 length;
};

typedef struct erase_info_user erase_info_t;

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

struct nand_oobinfo {
	__u32 useecc;
	__u32 eccbytes;
	__u32 oobfree[8][2];
	__u32 eccpos[32];
};

struct mtd_write_req {
	__u64 start;
	__u64 len;
	__u64 ooblen;
	__u64 usr_data;
	__u64 usr_oob;
	__u8 mode;
	__u8 padding[7];
};

#define MTD_ABSENT		0
#define MTD_RAM			1
#define MTD_ROM			2
#define MTD_NORFLASH		3
#define MTD_NANDFLASH		4
#define MTD_DATAFLASH		6
#define MTD_UBIVOLUME		7
#define MTD_MLCNANDFLASH	8

#define MTD_CAP_NANDFLASH	6
#define MTD_CAP_NORFLASH	3
#define MTD_CAP_ROM		2

#define MTD_WRITEABLE		0x400
#define MTD_BIT_WRITEABLE	0x800
#define MTD_NO_ERASE		0x1000
#define MTD_POWERUP_LOCK	0x2000

#define MTD_NANDECC_OFF		0
#define MTD_NANDECC_PLACE	1
#define MTD_NANDECC_AUTOPLACE	2
#define MTD_NANDECC_PLACEONLY	3
#define MTD_NANDECC_AUTOPL_USR	4

#define MTD_FILE_MODE_NORMAL	0
#define MTD_FILE_MODE_OTP_FACTORY 1
#define MTD_FILE_MODE_OTP_USER	2
#define MTD_FILE_MODE_RAW	3

#define MEMGETINFO		__RAVEN_LINUX_IOR('M', 1, struct mtd_info_user)
#define MEMERASE		__RAVEN_LINUX_IOW('M', 2, struct erase_info_user)
#define MEMWRITEOOB		__RAVEN_LINUX_IORW('M', 3, struct mtd_oob_buf)
#define MEMREADOOB		__RAVEN_LINUX_IORW('M', 4, struct mtd_oob_buf)
#define MEMLOCK			__RAVEN_LINUX_IOW('M', 5, int)
#define MEMUNLOCK		__RAVEN_LINUX_IOW('M', 6, int)
#define MEMGETREGIONCOUNT	__RAVEN_LINUX_IOR('M', 7, int)
#define MEMSETOOBSEL		__RAVEN_LINUX_IOW('M', 9, struct nand_oobinfo)
#define MEMGETOOBSEL		__RAVEN_LINUX_IOR('M', 10, struct nand_oobinfo)
#define MEMGETBADBLOCK		__RAVEN_LINUX_IOW('M', 11, long long)
#define MEMSETBADBLOCK		__RAVEN_LINUX_IOW('M', 12, long long)
#define MTDFILEMODE		__RAVEN_LINUX_IO('M', 19)
#define MEMERASE64		__RAVEN_LINUX_IOW('M', 20, struct erase_info_user64)
#define MEMWRITEOOB64		__RAVEN_LINUX_IORW('M', 21, struct mtd_oob_buf64)
#define MEMREADOOB64		__RAVEN_LINUX_IORW('M', 22, struct mtd_oob_buf64)
#define MEMISLOCKED		__RAVEN_LINUX_IOR('M', 23, struct erase_info_user)
#define MEMWRITE		__RAVEN_LINUX_IORW('M', 24, struct mtd_write_req)

#endif /* __MTD_USER_H__ */
