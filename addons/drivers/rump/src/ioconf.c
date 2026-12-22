/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Generated-configuration glue for the rump host, in the shape of a NetBSD
 * ioconf.c: the cfdriver instances, the attachment tables and the static
 * cfdata entries.  NetBSD generates this file with config(1) from
 * MAINBUS.ioconf; the host has one fixed bus chain (mainbus -> pci -> driver)
 * and describes it explicitly.
 */

#include <rump_kpi.h>
#include <dev/pci/pcivar.h>

struct cfdriver mainbus_cd = {
	.cd_name = "mainbus",
	.cd_class = DV_BUS,
	.cd_attrs = NULL,
};

struct cfdriver pci_cd = {
	.cd_name = "pci",
	.cd_class = DV_BUS,
	.cd_attrs = NULL,
};

struct cfdriver rumpstub_cd = {
	.cd_name = "rumpstub",
	.cd_class = DV_DULL,
	.cd_attrs = NULL,
};

struct cfdriver virtio_cd = {
	.cd_name = "virtio",
	.cd_class = DV_DULL,
	.cd_attrs = NULL,
};

struct cfdriver vioif_cd = {
	.cd_name = "vioif",
	.cd_class = DV_IFNET,
	.cd_attrs = NULL,
};

extern struct cfattach mainbus_ca;
extern struct cfattach pci_ca;
extern struct cfattach rumpstub_ca;
extern struct cfattach virtio_ca;
extern struct cfattach vioif_ca;
#ifdef RUMP_HOST_GENET
CFDRIVER_DECL(genet, DV_IFNET, NULL);
CFDRIVER_DECL(brgphy, DV_DULL, NULL);
extern struct cfattach genet_ca, brgphy_ca;
#endif
#ifdef RUMP_HOST_BWFM
CFDRIVER_DECL(bwfm, DV_IFNET, NULL);
CFDRIVER_DECL(sdmmc, DV_BUS, NULL);
extern struct cfattach bwfm_sdio_ca;
#endif

static struct cfattach *const mainbus_attachments[] = {
	&mainbus_ca,
	NULL,
};

static struct cfattach *const pci_attachments[] = {
	&pci_ca,
	NULL,
};

static struct cfattach *const rumpstub_attachments[] = {
	&rumpstub_ca,
	NULL,
};

static struct cfattach *const virtio_attachments[] = {
	&virtio_ca,
	NULL,
};

static struct cfattach *const vioif_attachments[] = {
	&vioif_ca,
	NULL,
};

struct cfattachinit cfattachinit[] = {
#ifdef RUMP_HOST_GENET
	{ "genet", (struct cfattach *const[]){ &genet_ca, NULL }, NULL },
	{ "brgphy", (struct cfattach *const[]){ &brgphy_ca, NULL }, NULL },
#endif
#ifdef RUMP_HOST_BWFM
	{ "bwfm", (struct cfattach *const[]){ &bwfm_sdio_ca, NULL }, NULL },
#endif
	{ "mainbus", mainbus_attachments, NULL },
	{ "pci", pci_attachments, NULL },
	{ "rumpstub", rumpstub_attachments, NULL },
	{ "virtio", virtio_attachments, NULL },
	{ "vioif", vioif_attachments, NULL },
	{ NULL, NULL, NULL },
};

static const struct cfparent pci_at_mainbus = {
	.cfp_iattr = "mainbus",
	.cfp_parent = "mainbus",
	.cfp_unit = 0,
};

static const struct cfparent rumpstub_at_pci = {
	.cfp_iattr = "pcibus",
	.cfp_parent = "pci",
	.cfp_unit = 0,
};

static const struct cfparent virtio_at_pci = {
	.cfp_iattr = "pcibus",
	.cfp_parent = "pci",
	.cfp_unit = 0,
};

static const struct cfparent vioif_at_virtio = {
	.cfp_iattr = "virtio",
	.cfp_parent = "virtio",
	.cfp_unit = 0,
};

struct cfdata rump_cfdata[] = {
#ifdef RUMP_HOST_GENET
	{ "genet", "genet", 0, FSTATE_NOTFOUND, NULL, 0,
	  &(const struct cfparent){ "platform", "mainbus", 0 } },
	{ "brgphy", "brgphy", 0, FSTATE_NOTFOUND, NULL, 0,
	  &(const struct cfparent){ "mii", "genet", 0 } },
#endif
#ifdef RUMP_HOST_BWFM
	{ "bwfm", "bwfm_sdio", 0, FSTATE_NOTFOUND, NULL, 0,
	  &(const struct cfparent){ "sdmmc", "sdmmc", 0 } },
#endif
	{ "mainbus", "mainbus", 0, FSTATE_NOTFOUND, NULL, 0, NULL },
	{ "pci", "pcibus", 0, FSTATE_NOTFOUND, NULL, 0,
	  &pci_at_mainbus },
	{ "rumpstub", "pcibus", 0, FSTATE_NOTFOUND, NULL, 0,
	  &rumpstub_at_pci },
	{ "virtio", "virtio_pci", 0, FSTATE_NOTFOUND, NULL, 1,
	  &virtio_at_pci },
	{ "vioif", "vioif", 0, FSTATE_NOTFOUND, NULL, 1,
	  &vioif_at_virtio },
	{ NULL, NULL, 0, 0, NULL, 0, NULL },
};
