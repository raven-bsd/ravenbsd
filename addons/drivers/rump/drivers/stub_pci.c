/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Stub NetBSD PCI driver for the rump host self-test.
 *
 * The driver is written against the NetBSD driver API, not against the host:
 * it matches on the PCI ID, maps BAR0 with pci_mapreg_map(), reads the QEMU
 * edu identification register with bus_space_read_4(), requests its interrupt
 * with pci_intr_map()/pci_intr_establish_xname(), raises one interrupt through
 * the device and accounts it in the handler.  A real NetBSD driver is attached
 * by the same core path; only the device-specific operations differ.
 */

#include <rump_kpi.h>
#include <dev/pci/pcivar.h>

#define RUMPSTUB_VENDOR 0x1234
#define RUMPSTUB_PRODUCT 0x11e8
#define RUMPSTUB_EDU_ID_REG 0x00
#define RUMPSTUB_EDU_IRQ_RAISE 0x60
#define RUMPSTUB_EDU_IRQ_ACK 0x64
#define RUMPSTUB_INTR_TIMEOUT_NS 1000000000L

struct rumpstub_softc {
	device_t sc_dev;
	bus_space_tag_t sc_memt;
	bus_space_handle_t sc_memh;
	bus_size_t sc_memsize;
	void *sc_ih;
	int sc_intrs;
	uint32_t sc_id;
};

static int rumpstub_match(device_t, cfdata_t, void *);
static void rumpstub_attach(device_t, device_t, void *);
static int rumpstub_detach(device_t, int);
static int rumpstub_intr(void *);

static int
rumpstub_match(device_t parent, cfdata_t cf, void *aux)
{
	struct pci_attach_args *pa = aux;

	(void)parent;
	(void)cf;
	if (PCI_VENDOR(pa->pa_id) != RUMPSTUB_VENDOR)
		return 0;
	if (PCI_PRODUCT(pa->pa_id) != RUMPSTUB_PRODUCT)
		return 0;
	return 1;
}

static int
rumpstub_intr(void *arg)
{
	struct rumpstub_softc *sc = arg;

	/* QEMU edu: reading the interrupt status and acknowledging at 0x64
	 * deasserts the level. */
	(void)bus_space_read_4(sc->sc_memt, sc->sc_memh, 0x24);
	bus_space_write_4(sc->sc_memt, sc->sc_memh, RUMPSTUB_EDU_IRQ_ACK, 1);
	sc->sc_intrs++;
	return 1;
}

static void
rumpstub_attach(device_t parent, device_t self, void *aux)
{
	struct pci_attach_args *pa = aux;
	struct rumpstub_softc *sc = device_get_softc(self);
	pci_intr_handle_t ih;
	pcireg_t command;
	const char *intrstr;
	char intrbuf[64];
	int error;

	sc->sc_dev = self;
	aprint_normal(": QEMU edu stub\n");

	/* A NetBSD PCI driver enables memory decoding and bus mastering before
	 * it maps the BAR and requests the interrupt; QEMU then asserts INTx. */
	command = pci_conf_read(pa->pa_pc, pa->pa_tag, PCI_COMMAND_STATUS_REG);
	command |= PCI_COMMAND_MEM_ENABLE | PCI_COMMAND_MASTER_ENABLE;
	command &= ~PCI_COMMAND_INTERRUPT_DISABLE;
	pci_conf_write(pa->pa_pc, pa->pa_tag, PCI_COMMAND_STATUS_REG, command);
	aprint_normal_dev(self, "pci command=0x%08x\n",
	    pci_conf_read(pa->pa_pc, pa->pa_tag, PCI_COMMAND_STATUS_REG));

	error = pci_mapreg_map(pa, PCI_MAPREG_START, PCI_MAPREG_TYPE_MEM, 0,
	    &sc->sc_memt, &sc->sc_memh, NULL, &sc->sc_memsize);
	if (error != 0) {
		aprint_error_dev(self, "cannot map BAR0: %d\n", error);
		return;
	}
	sc->sc_id = bus_space_read_4(sc->sc_memt, sc->sc_memh,
	    RUMPSTUB_EDU_ID_REG);
	aprint_normal_dev(self, "resource bar0 id=0x%08x size=%lu\n",
	    sc->sc_id, (unsigned long)sc->sc_memsize);

	if (pci_intr_map(pa, &ih) != 0) {
		aprint_error_dev(self, "cannot map interrupt\n");
		return;
	}
	intrstr = pci_intr_string(pa->pa_pc, ih, intrbuf, sizeof(intrbuf));
	sc->sc_ih = pci_intr_establish_xname(pa->pa_pc, ih, IPL_NET,
	    rumpstub_intr, sc, device_xname(self));
	if (sc->sc_ih == NULL) {
		aprint_error_dev(self, "cannot establish interrupt %s\n", intrstr);
		return;
	}
	aprint_normal_dev(self, "irq %s established\n", intrstr);

	bus_space_write_4(sc->sc_memt, sc->sc_memh, RUMPSTUB_EDU_IRQ_RAISE,
	    1);
	aprint_normal_dev(self, "edu status=0x%08x intstatus=0x%08x\n",
	    bus_space_read_4(sc->sc_memt, sc->sc_memh, 0x20),
	    bus_space_read_4(sc->sc_memt, sc->sc_memh, 0x24));
	if (rump_host_intr_wait(RUMPSTUB_INTR_TIMEOUT_NS) != 1) {
		aprint_error_dev(self, "interrupt not delivered\n");
		return;
	}
	aprint_normal_dev(self, "interrupt ok count=%d\n", sc->sc_intrs);
	(void)parent;
}

static int
rumpstub_detach(device_t self, int flags)
{
	struct rumpstub_softc *sc = device_get_softc(self);

	(void)flags;
	if (sc->sc_ih != NULL)
		pci_intr_disestablish(NULL, sc->sc_ih);
	return 0;
}

CFATTACH_DECL_NEW(rumpstub, sizeof(struct rumpstub_softc), rumpstub_match,
    rumpstub_attach, rumpstub_detach, NULL);
