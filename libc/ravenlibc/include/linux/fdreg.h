/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * RavenBSD: original compatibility header for the floppy controller command
 * byte values used by the fd(4) raw-command ABI. The values are the published
 * hardware ABI; no UAPI text is copied.
 */
#ifndef _LINUX_FDREG_H
#define _LINUX_FDREG_H

#define FD_READ 0xE6
#define FD_WRITE 0xC5
#define FD_RECALIBRATE 0x07
#define FD_SEEK 0x0F
#define FD_SENSEI 0x08
#define FD_SPECIFY 0x03
#define FD_FORMAT 0x4D
#define FD_VERSION 0x10
#define FD_CONFIGURE 0x13
#define FD_GETSTATUS 0x04
#define FD_READID 0xEA
#define FD_UNLOCK 0x14
#define FD_LOCK 0x94
#define FD_SAVE 0x2E
#define FD_RESTORE 0x4E
#define FD_POWERDOWN 0x27
#define FD_RESET_DELAY 20

#define ST0_DS 0x03
#define ST0_HA 0x04
#define ST0_NR 0x08
#define ST0_ECE 0x10
#define ST0_SE 0x20
#define ST0_INTR 0xC0
#define ST1_MAM 0x01
#define ST1_WP 0x02
#define ST1_ND 0x04
#define ST1_OR 0x10
#define ST1_CRC 0x20
#define ST1_EOC 0x80

#endif /* _LINUX_FDREG_H */
