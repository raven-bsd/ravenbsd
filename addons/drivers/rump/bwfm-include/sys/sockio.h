/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef _RUMP_BWFM_SYS_SOCKIO_H_
#define _RUMP_BWFM_SYS_SOCKIO_H_

#include_next <sys/sockio.h>

/* NetBSD _IOW/_IOWR encodings matching sys/sys/sockio.h and ieee80211_ioctl.h. */
#ifndef SIOCGIFGENERIC
#define SIOCGIFGENERIC	0xc020693aU
#define SIOCSIFGENERIC	0x80206939U
#define OSIOCG80211STATS 0xc02069f2U
#define OSIOCG80211ZSTATS 0xc02069f3U
#define SIOCG80211STATS	0xc02069f6U
#define SIOCG80211ZSTATS 0xc02069f7U
#endif

#endif /* _RUMP_BWFM_SYS_SOCKIO_H_ */
