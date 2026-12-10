/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Interface media constants used by the ethernet ioctl path.
 */

#ifndef _RUMP_NET_IF_MEDIA_H_
#define _RUMP_NET_IF_MEDIA_H_

#include <rump_kpi.h>
#include <net/if.h>

#define IFM_AVALID	0x00000001
#define IFM_ACTIVE	0x00000002

#define IFM_NMASK	0x000000e0
#define IFM_TMASK	0x0000001f
#define IFM_IMASK	0xf0000000
#define IFM_ISHIFT	28
#define IFM_OMASK	0x0000ff00
#define IFM_MMASK	0x00070000
#define IFM_MSHIFT	16
#define IFM_GMASK	0x0ff00000

#define IFM_TYPE(x)	((x) & IFM_NMASK)
#define IFM_SUBTYPE(x)	((x) & IFM_TMASK)
#define IFM_INST(x)	(((x) & IFM_IMASK) >> IFM_ISHIFT)
#define IFM_OPTIONS(x)	((x) & (IFM_OMASK | IFM_GMASK))
#define IFM_MODE(x)	((x) & IFM_MMASK)

#define IFM_ETHER	0x00000020
#define IFM_10_T	3
#define IFM_100_TX	6
#define IFM_1000_T	11
#define IFM_1000_SX	12
#define IFM_AUTO	63

#define IFM_MAKEWORD(type, subtype, options, instance) \
	((type) | (subtype) | (options) | ((instance) << IFM_ISHIFT))

struct ifmediareq {
	char ifm_name[IFNAMSIZ];
	int ifm_current;
	int ifm_mask;
	int ifm_status;
	int ifm_active;
	int ifm_count;
	int *ifm_ulist;
};

#endif /* _RUMP_NET_IF_MEDIA_H_ */
