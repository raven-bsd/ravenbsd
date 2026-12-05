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

extern struct cfattach mainbus_ca;
extern struct cfattach pci_ca;
extern struct cfattach rumpstub_ca;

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

struct cfattachinit cfattachinit[] = {
	{ "mainbus", mainbus_attachments, NULL },
	{ "pci", pci_attachments, NULL },
	{ "rumpstub", rumpstub_attachments, NULL },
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

struct cfdata rump_cfdata[] = {
	{ "mainbus", "mainbus", 0, FSTATE_NOTFOUND, NULL, 0, NULL },
	{ "pci", "pcibus", 0, FSTATE_NOTFOUND, NULL, 0,
	  &pci_at_mainbus },
	{ "rumpstub", "pcibus", 0, FSTATE_NOTFOUND, NULL, 0,
	  &rumpstub_at_pci },
	{ NULL, NULL, 0, 0, NULL, 0, NULL },
};
