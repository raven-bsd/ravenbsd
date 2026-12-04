/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original compatibility header for the CD-ROM drive ioctls and
 * their argument structures.  The names, values and layouts are the published
 * Linux ABI; no UAPI text is copied.
 */
#ifndef _LINUX_CDROM_H
#define _LINUX_CDROM_H

#include <linux/types.h>

#define CDROMPAUSE		0x5301
#define CDROMRESUME		0x5302
#define CDROMPLAYMSF		0x5303
#define CDROMPLAYTRKIND		0x5304
#define CDROMREADTOCHDR		0x5305
#define CDROMREADTOCENTRY	0x5306
#define CDROMSTOP		0x5307
#define CDROMSTART		0x5308
#define CDROMEJECT		0x5309
#define CDROMVOLCTRL		0x530a
#define CDROMSUBCHNL		0x530b
#define CDROMREADMODE2		0x530c
#define CDROMREADMODE1		0x530d
#define CDROMREADAUDIO		0x530e
#define CDROMEJECT_SW		0x530f
#define CDROMMULTISESSION	0x5310
#define CDROM_GET_MCN		0x5311
#define CDROM_GET_UPC		CDROM_GET_MCN
#define CDROMRESET		0x5312
#define CDROMVOLREAD		0x5313
#define CDROMREADRAW		0x5314
#define CDROMREADCOOKED		0x5315
#define CDROMSEEK		0x5316
#define CDROMPLAYBLK		0x5317
#define CDROMREADALL		0x5318
#define CDROMCLOSETRAY		0x5319
#define CDROMGETSPINDOWN	0x531d
#define CDROMSETSPINDOWN	0x531e
#define CDROM_SET_OPTIONS	0x5320
#define CDROM_CLEAR_OPTIONS	0x5321
#define CDROM_SELECT_SPEED	0x5322
#define CDROM_SELECT_DISC	0x5323
#define CDROM_MEDIA_CHANGED	0x5325
#define CDROM_DRIVE_STATUS	0x5326
#define CDROM_DISC_STATUS	0x5327
#define CDROM_CHANGER_NSLOTS	0x5328
#define CDROM_LOCKDOOR		0x5329
#define CDROM_DEBUG		0x5330
#define CDROM_GET_CAPABILITY	0x5331
#define CDROMAUDIOBUFSIZ	0x5382
#define CDROM_SEND_PACKET	0x5393
#define CDROM_NEXT_WRITABLE	0x5394
#define CDROM_LAST_WRITTEN	0x5395

/* Address formats accepted by the addr_format fields. */
#define CDROM_LBA		0x01
#define CDROM_MSF		0x02

struct cdrom_msf0 {
	__u8 minute;
	__u8 second;
	__u8 frame;
};

union cdrom_addr {
	struct cdrom_msf0 msf;
	int lba;
};

struct cdrom_msf {
	__u8 cdmsf_min0;
	__u8 cdmsf_sec0;
	__u8 cdmsf_frame0;
	__u8 cdmsf_min1;
	__u8 cdmsf_sec1;
	__u8 cdmsf_frame1;
};

struct cdrom_ti {
	__u8 cdti_trk0;
	__u8 cdti_ind0;
	__u8 cdti_trk1;
	__u8 cdti_ind1;
};

struct cdrom_tochdr {
	__u8 cdth_trk0;
	__u8 cdth_trk1;
};

struct cdrom_volctrl {
	__u8 channel0;
	__u8 channel1;
	__u8 channel2;
	__u8 channel3;
};

struct cdrom_subchnl {
	__u8 cdsc_format;
	__u8 cdsc_audiostatus;
	__u8 cdsc_adr: 4;
	__u8 cdsc_ctrl: 4;
	__u8 cdsc_trk;
	__u8 cdsc_ind;
	union cdrom_addr cdsc_absaddr;
	union cdrom_addr cdsc_reladdr;
};

struct cdrom_tocentry {
	__u8 cdte_track;
	__u8 cdte_adr: 4;
	__u8 cdte_ctrl: 4;
	__u8 cdte_format;
	union cdrom_addr cdte_addr;
	__u8 cdte_datamode;
};

struct cdrom_read {
	int cdread_lba;
	char *cdread_bufaddr;
	int cdread_buflen;
};

struct cdrom_read_audio {
	union cdrom_addr addr;
	__u8 addr_format;
	int nframes;
	__u8 *buf;
};

struct cdrom_multisession {
	union cdrom_addr addr;
	__u8 xa_flag;
	__u8 addr_format;
};

struct cdrom_mcn {
	__u8 medium_catalog_number[14];
};

struct cdrom_blk {
	unsigned from;
	unsigned short len;
};

#endif /* _LINUX_CDROM_H */
