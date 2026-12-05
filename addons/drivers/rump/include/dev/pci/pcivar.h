/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * PCI definitions the rump host shim needs beyond the donor pcireg.h.
 */

#ifndef _RUMP_DEV_PCI_PCIVAR_H_
#define _RUMP_DEV_PCI_PCIVAR_H_

#include <rump_kpi.h>
#include <dev/pci/pcireg.h>

#ifndef PCI_BAR
#define PCI_BAR(n) (PCI_MAPREG_START + (n) * 4)
#endif

static __inline int
pci_dma64_available(const struct pci_attach_args *pa)
{
	(void)pa;
	return 0;
}

#endif /* _RUMP_DEV_PCI_PCIVAR_H_ */
