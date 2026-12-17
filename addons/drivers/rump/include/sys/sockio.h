/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Socket ioctl numbers used by the ethernet ioctl path.  The values are the
 * NetBSD _IOW/_IOWR encodings for a 32-byte struct ifreq.
 */

#ifndef _RUMP_SYS_SOCKIO_H_
#define _RUMP_SYS_SOCKIO_H_

#define SIOCSIFFLAGS	0x80206910U
#define SIOCADDMULTI	0x80206931U
#define SIOCDELMULTI	0x80206932U
#define SIOCSIFMEDIA	0xc0206937U
#define SIOCGIFMEDIA	0xc0206938U
#define SIOCSIFMTU	0x8020697fU
#define SIOCGIFMTU	0xc020697eU
#define SIOCSIFCAP	0x80206975U

#endif /* _RUMP_SYS_SOCKIO_H_ */
