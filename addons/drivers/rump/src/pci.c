/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * PCI bus node for the rump host.  devd already matched the function and
 * transferred its BAR, configuration page and IRQ object; this node carries
 * the chipset tag to the child drivers and prints the bus line the way a
 * NetBSD PCI attachment does.
 */

#include <rump_kpi.h>
#include <dev/pci/pcivar.h>

struct pci_softc {
	pci_chipset_tag_t sc_pc;
	int sc_bus;
};

static int
pci_match(device_t parent, cfdata_t cf, void *aux)
{
	(void)parent;
	(void)cf;
	(void)aux;
	return 1;
}

static void
pci_attach(device_t parent, device_t self, void *aux)
{
	struct pcibus_attach_args *pba = aux;
	struct pci_softc *sc = device_get_softc(self);

	sc->sc_pc = pba->pba_pc;
	sc->sc_bus = pba->pba_bus;
	aprint_normal(": bus %d\n", sc->sc_bus);
	(void)parent;
}

CFATTACH_DECL_NEW(pci, sizeof(struct pci_softc), pci_match, pci_attach, NULL,
    NULL);
