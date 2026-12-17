/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Virtio PCI transport for the rump host.
 *
 * The device is behind the BAR and IRQ objects devd transferred, so the
 * transport is the host's own glue: it walks the virtio 1.0 capability list
 * in the PCI configuration page, maps the common/notify/ISR/device regions
 * from the BAR, and implements the virtio(9) ops the unmodified NetBSD
 * virtqueue layer calls.  The register sequences follow NetBSD
 * sys/dev/pci/virtio_pci.c (BSD-2-Clause, revisions read in the report); no
 * driver logic is changed.
 */

#define VIRTIO_PRIVATE 1

#include <rump_kpi.h>
#include <sys/bus.h>
#include <sys/systm.h>
#include <sys/intr.h>
#include <dev/pci/pcivar.h>
#include <dev/pci/pcidevs.h>
#include <dev/pci/virtioreg.h>
#include <dev/pci/virtio_pcireg.h>
#include <dev/pci/virtiovar.h>

#define RUMP_VIRTIO_QUEUES 8

struct rump_virtio_state {
	struct pci_attach_args pa;
	bus_space_handle_t common;
	bus_space_handle_t notify;
	bus_space_handle_t isr;
	bus_space_handle_t device;
	uint32_t notify_multiplier;
	uint16_t queue_size[RUMP_VIRTIO_QUEUES];
	pci_intr_handle_t intr;
};

static struct rump_virtio_state vstate;

static uint64_t
read_features(void)
{
	uint64_t host;

	bus_space_write_4(NULL, vstate.common,
	    VIRTIO_CONFIG1_DEVICE_FEATURE_SELECT, 0);
	host = bus_space_read_4(NULL, vstate.common,
	    VIRTIO_CONFIG1_DEVICE_FEATURE);
	bus_space_write_4(NULL, vstate.common,
	    VIRTIO_CONFIG1_DEVICE_FEATURE_SELECT, 1);
	host |= (uint64_t)bus_space_read_4(NULL, vstate.common,
	    VIRTIO_CONFIG1_DEVICE_FEATURE) << 32;
	return host;
}

static void
set_status(struct virtio_softc *sc, int status)
{
	int old = 0;

	(void)sc;
	if (status != 0)
		old = bus_space_read_1(NULL, vstate.common,
		    VIRTIO_CONFIG1_DEVICE_STATUS);
	bus_space_write_1(NULL, vstate.common,
	    VIRTIO_CONFIG1_DEVICE_STATUS, status | old);
}

static void
negotiate_features(struct virtio_softc *sc, uint64_t guest_features)
{
	uint64_t host, negotiated;

	guest_features |= VIRTIO_F_VERSION_1;
	guest_features &= ~VIRTIO_F_NOTIFY_ON_EMPTY;
	host = read_features();
	negotiated = host & guest_features;
	bus_space_write_4(NULL, vstate.common,
	    VIRTIO_CONFIG1_DRIVER_FEATURE_SELECT, 0);
	bus_space_write_4(NULL, vstate.common, VIRTIO_CONFIG1_DRIVER_FEATURE,
	    (uint32_t)(negotiated & 0xffffffffU));
	bus_space_write_4(NULL, vstate.common,
	    VIRTIO_CONFIG1_DRIVER_FEATURE_SELECT, 1);
	bus_space_write_4(NULL, vstate.common, VIRTIO_CONFIG1_DRIVER_FEATURE,
	    (uint32_t)(negotiated >> 32));
	set_status(sc, VIRTIO_CONFIG_DEVICE_STATUS_FEATURES_OK);
	sc->sc_active_features = negotiated;
	sc->sc_indirect =
	    (negotiated & VIRTIO_F_RING_INDIRECT_DESC) != 0;
}

static uint16_t
read_queue_size(struct virtio_softc *sc, uint16_t index)
{
	uint16_t size;

	(void)sc;
	if (index >= RUMP_VIRTIO_QUEUES)
		return 0;
	bus_space_write_2(NULL, vstate.common, VIRTIO_CONFIG1_QUEUE_SELECT,
	    index);
	size = bus_space_read_2(NULL, vstate.common,
	    VIRTIO_CONFIG1_QUEUE_SIZE);
	vstate.queue_size[index] = size;
	return size;
}

static void
setup_queue(struct virtio_softc *sc, uint16_t index, uint64_t address)
{
	struct virtqueue *vq = &sc->sc_vqs[index];

	bus_space_write_2(NULL, vstate.common, VIRTIO_CONFIG1_QUEUE_SELECT,
	    index);
	if (address == 0) {
		bus_space_write_2(NULL, vstate.common,
		    VIRTIO_CONFIG1_QUEUE_ENABLE, 0);
		bus_space_write_8(NULL, vstate.common,
		    VIRTIO_CONFIG1_QUEUE_DESC, 0);
		bus_space_write_8(NULL, vstate.common,
		    VIRTIO_CONFIG1_QUEUE_AVAIL, 0);
		bus_space_write_8(NULL, vstate.common,
		    VIRTIO_CONFIG1_QUEUE_USED, 0);
		return;
	}
	bus_space_write_2(NULL, vstate.common, VIRTIO_CONFIG1_QUEUE_SIZE,
	    vstate.queue_size[index]);
	bus_space_write_8(NULL, vstate.common, VIRTIO_CONFIG1_QUEUE_DESC,
	    address);
	bus_space_write_8(NULL, vstate.common, VIRTIO_CONFIG1_QUEUE_AVAIL,
	    address + (uint64_t)vq->vq_availoffset);
	bus_space_write_8(NULL, vstate.common, VIRTIO_CONFIG1_QUEUE_USED,
	    address + (uint64_t)vq->vq_usedoffset);
	bus_space_write_2(NULL, vstate.common, VIRTIO_CONFIG1_QUEUE_ENABLE, 1);
	vq->vq_notify_off = bus_space_read_2(NULL, vstate.common,
	    VIRTIO_CONFIG1_QUEUE_NOTIFY_OFF);
}

static void
kick(struct virtio_softc *sc, uint16_t index)
{
	uint32_t offset;

	offset = sc->sc_vqs[index].vq_notify_off * vstate.notify_multiplier;
	bus_space_write_2(NULL, vstate.notify, offset, index);
}

static int
rump_virtio_intr(void *argument)
{
	struct virtio_softc *sc = argument;
	uint8_t isr;

	isr = bus_space_read_1(NULL, vstate.isr, 0);
	if (isr == 0)
		return 0;
	if ((isr & VIRTIO_CONFIG_ISR_CONFIG_CHANGE) != 0 &&
	    sc->sc_config_change != NULL)
		(void)sc->sc_config_change(sc);
	if (sc->sc_intrhand != NULL)
		(void)sc->sc_intrhand(sc);
	return 1;
}

static int
alloc_interrupts(struct virtio_softc *sc)
{
	void *cookie;

	if (pci_intr_map(&vstate.pa, &vstate.intr) != 0) {
		aprint_error_dev(sc->sc_dev, "could not map INTx\n");
		return -1;
	}
	cookie = pci_intr_establish_xname(vstate.pa.pa_pc, vstate.intr,
	    sc->sc_ipl, rump_virtio_intr, sc, device_xname(sc->sc_dev));
	if (cookie == NULL) {
		aprint_error_dev(sc->sc_dev, "could not establish INTx\n");
		return -1;
	}
	aprint_normal_dev(sc->sc_dev, "interrupting at line %u\n",
	    vstate.pa.pa_intrline);
	return 0;
}

static void
free_interrupts(struct virtio_softc *sc)
{
	(void)sc;
	pci_intr_disestablish(vstate.pa.pa_pc, vstate.intr);
}

static int
setup_interrupts(struct virtio_softc *sc, int reinit)
{
	(void)sc;
	(void)reinit;
	return 0;
}

static const struct virtio_ops rump_virtio_ops = {
	.kick = kick,
	.read_queue_size = read_queue_size,
	.setup_queue = setup_queue,
	.set_status = set_status,
	.neg_features = negotiate_features,
	.alloc_interrupts = alloc_interrupts,
	.free_interrupts = free_interrupts,
	.setup_interrupts = setup_interrupts,
};

static int
find_capability(uint8_t type, struct virtio_pci_cap *cap,
    uint32_t *multiplier)
{
	volatile uint8_t *config = rump_host_config_base();
	bus_size_t size = rump_host_config_size();
	unsigned int pointer, seen = 0;

	if (config == NULL || size < 64)
		return ENOENT;
	if ((config[0x06] & 0x10) == 0)
		return ENOENT;
	pointer = config[0x34] & 0xfc;
	while (pointer != 0 && seen < 48) {
		uint8_t id = config[pointer];
		uint8_t next = config[pointer + 1] & 0xfc;
		uint8_t length = config[pointer + 2];

		if (id == PCI_CAP_VENDSPEC && length >= sizeof(*cap)) {
			size_t at = 0;
			uint8_t *out = (uint8_t *)cap;

			while (at < sizeof(*cap)) {
				out[at] = config[pointer + at];
				at++;
			}
			cap->offset = le32toh(cap->offset);
			cap->length = le32toh(cap->length);
			if (cap->cfg_type == type) {
				if (multiplier != NULL) {
					uint8_t *m = (uint8_t *)multiplier;
					size_t i;

					for (i = 0; i < 4; i++)
						m[i] = config[pointer +
						    sizeof(*cap) + i];
					*multiplier = le32toh(*multiplier);
				}
				return 0;
			}
		}
		if (next == 0)
			break;
		pointer = next;
		seen++;
	}
	return ENOENT;
}

static int
map_capability(const struct virtio_pci_cap *cap, bus_space_handle_t *handle)
{
	if (cap->bar != rump_host_bar_index())
		return EINVAL;
	return bus_space_map(NULL, cap->offset, cap->length, 0, handle);
}

static int
rump_virtio_setup(struct virtio_softc *sc, device_t self,
    const struct pci_attach_args *pa)
{
	struct virtio_pci_cap common, isr, device, notify_cap;
	uint32_t multiplier = 0;

	vstate.pa = *pa;
	if (find_capability(VIRTIO_PCI_CAP_COMMON_CFG, &common, NULL) != 0) {
		aprint_error_dev(self, "no virtio common capability\n");
		return ENODEV;
	}
	if (find_capability(VIRTIO_PCI_CAP_NOTIFY_CFG, &notify_cap,
	    &multiplier) != 0) {
		aprint_error_dev(self, "no virtio notify capability\n");
		return ENODEV;
	}
	if (find_capability(VIRTIO_PCI_CAP_ISR_CFG, &isr, NULL) != 0) {
		aprint_error_dev(self, "no virtio ISR capability\n");
		return ENODEV;
	}
	if (find_capability(VIRTIO_PCI_CAP_DEVICE_CFG, &device, NULL) != 0) {
		aprint_error_dev(self, "no virtio device capability\n");
		return ENODEV;
	}
	if (map_capability(&common, &vstate.common) != 0 ||
	    map_capability(&isr, &vstate.isr) != 0 ||
	    map_capability(&device, &vstate.device) != 0 ||
	    map_capability(&notify_cap, &vstate.notify) != 0) {
		aprint_error_dev(self, "cannot map the virtio capabilities\n");
		return EIO;
	}
	vstate.notify_multiplier = multiplier;
	sc->sc_dev = self;
	sc->sc_ops = &rump_virtio_ops;
	sc->sc_dmat = pa->pa_dmat;
	sc->sc_version_1 = true;
	sc->sc_bus_endian = LITTLE_ENDIAN;
	sc->sc_struct_endian = LITTLE_ENDIAN;
	sc->sc_devcfg_iot = NULL;
	sc->sc_devcfg_ioh = vstate.device;
	sc->sc_devcfg_iosize = device.length;
	sc->sc_childdevid = VIRTIO_DEVICE_ID_NETWORK;
	sc->sc_child = NULL;
	sc->sc_child_state = VIRTIO_NO_CHILD;
	rump_host_printf("rump-vioif: virtio modern common=0x%lx "
	    "notify=0x%lx isr=0x%lx device=0x%lx\n",
	    (unsigned long)vstate.common, (unsigned long)vstate.notify,
	    (unsigned long)vstate.isr, (unsigned long)vstate.device);
	virtio_device_reset(sc);
	set_status(sc, VIRTIO_CONFIG_DEVICE_STATUS_ACK);
	set_status(sc, VIRTIO_CONFIG_DEVICE_STATUS_DRIVER);
	return 0;
}

static int
rump_virtio_match(device_t parent, cfdata_t cf, void *aux)
{
	const struct pci_attach_args *pa = aux;

	(void)parent;
	(void)cf;
	if (pa == NULL)
		return 0;
	if (PCI_VENDOR(pa->pa_id) != PCI_VENDOR_QUMRANET)
		return 0;
	if (PCI_PRODUCT(pa->pa_id) != PCI_PRODUCT_QUMRANET_VIRTIO_1041)
		return 0;
	return 1;
}

static void
rump_virtio_attach(device_t parent, device_t self, void *aux)
{
	struct virtio_softc *sc = device_private(self);
	struct virtio_attach_args va;
	int error;

	(void)parent;
	aprint_normal("\n");
	error = rump_virtio_setup(sc, self, aux);
	if (error != 0)
		return;
	memset(&va, 0, sizeof(va));
	va.sc_childdevid = VIRTIO_DEVICE_ID_NETWORK;
	(void)config_found(self, &va, NULL, NULL);
}

CFATTACH_DECL_NEW(virtio, sizeof(struct virtio_softc),
    rump_virtio_match, rump_virtio_attach, NULL, NULL);
