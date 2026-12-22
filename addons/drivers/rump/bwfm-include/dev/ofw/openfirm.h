/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef _RUMP_BWFM_DEV_OFW_OPENFIRM_H_
#define _RUMP_BWFM_DEV_OFW_OPENFIRM_H_

#include <rump_kpi.h>

int OF_finddevice(const char *name);
int OF_child(int phandle);
int OF_peer(int phandle);

#endif /* _RUMP_BWFM_DEV_OFW_OPENFIRM_H_ */
