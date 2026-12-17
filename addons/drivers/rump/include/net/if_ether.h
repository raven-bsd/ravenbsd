/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Ethernet attachment subset.  The attach fills the ifnet link address and
 * the flags/ioctl hooks the driver calls; the receive frame is handed to the
 * host capture through if_input.
 */

#ifndef _RUMP_NET_IF_ETHER_H_
#define _RUMP_NET_IF_ETHER_H_

#include <rump_kpi.h>
#include <net/if.h>
#include <net/if_dl.h>

#define ETHER_ADDR_LEN		6
#define ETHER_TYPE_LEN		2
#define ETHER_CRC_LEN		4
#define ETHER_HDR_LEN		(ETHER_ADDR_LEN * 2 + ETHER_TYPE_LEN)
#define ETHER_MIN_LEN		64
#define ETHER_MAX_LEN		1518
#define ETHER_ALIGN		2
#define ETHER_MTU		1500

#define ETHERTYPE_IP		0x0800
#define ETHERTYPE_ARP		0x0806

#define ETHERCAP_VLAN_MTU	0x00000001
#define ETHER_F_ALLMULTI	0x00000001

struct ether_header {
	uint8_t ether_dhost[ETHER_ADDR_LEN];
	uint8_t ether_shost[ETHER_ADDR_LEN];
	uint16_t ether_type;
} __packed;

struct ether_multi {
	uint8_t enm_addrlo[ETHER_ADDR_LEN];
	uint8_t enm_addrhi[ETHER_ADDR_LEN];
	struct ether_multi *enm_next;
};

struct ether_multistep {
	struct ether_multi *enm;
};

struct ethercom {
	struct ifnet ec_if;
	u_int ec_capabilities;
	u_int ec_flags;
	struct mii_data *ec_mii;
	struct mowner {
		const char *mo_name;
	} ec_rx_mowner;
	struct mowner ec_tx_mowner;
	struct ether_multi *ec_multiaddrs;
	int (*ec_ifflags_cb)(struct ethercom *);
};

#define ETHER_LOCK(ec) ((void)(ec))
#define ETHER_UNLOCK(ec) ((void)(ec))
#define ETHER_FIRST_MULTI(step, ec, enm) \
	((void)(step), (enm) = (ec)->ec_multiaddrs)
#define ETHER_NEXT_MULTI(step, enm) \
	((void)(step), (enm) = (enm) != NULL ? (enm)->enm_next : NULL)

void ether_ifattach(struct ifnet *, const uint8_t *);
int ether_ioctl(struct ifnet *, u_long, void *);
void ether_set_ifflags_cb(struct ethercom *, int (*)(struct ethercom *));
const char *ether_sprintf(const uint8_t *);
bool ether_getaddr(device_t, uint8_t *);
int ether_mediachange(struct ifnet *);
void ether_mediastatus(struct ifnet *, struct ifmediareq *);

#endif /* _RUMP_NET_IF_ETHER_H_ */
