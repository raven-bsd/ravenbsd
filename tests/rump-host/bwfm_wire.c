/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
/* Produce controller frames using the unchanged NetBSD driver declarations. */
#include <rump_kpi.h>
#include <dev/ic/bwfmreg.h>
#include <dev/sdmmc/if_bwfm_sdio.h>

struct envelope {
	struct bwfm_sdio_hwhdr hw;
	struct bwfm_sdio_swhdr sw;
};

struct link_frame {
	struct envelope bus;
	struct bwfm_proto_bcdc_hdr bcdc;
	struct bwfm_event event;
};

static struct envelope
header(uint16_t len, uint8_t seq)
{
	struct envelope h = { 0 };
	h.hw.frmlen = htole16(len);
	h.hw.cksum = htole16((uint16_t)~len);
	h.sw.seqnr = seq;
	h.sw.chanflag = BWFM_SDIO_SWHDR_CHANNEL_EVENT;
	h.sw.dataoff = sizeof(h);
	h.sw.maxseqnr = 1;
	return h;
}

int
main(void)
{
	struct link_frame frame = { 0 };
	struct envelope update = header(sizeof(update), 3);
	const struct ether_addr peer = { { 2, 1, 2, 3, 4, 5 } };

	frame.bus = header(sizeof(frame), 0);
	frame.bcdc.flags = BWFM_BCDC_FLAG_VER(BWFM_BCDC_FLAG_PROTO_VER);
	frame.event.ehdr.ether_type = htons(BWFM_ETHERTYPE_LINK_CTL);
	memcpy(frame.event.hdr.oui, BWFM_BRCM_OUI, sizeof(frame.event.hdr.oui));
	frame.event.hdr.usr_subtype = htons(BWFM_BRCM_SUBTYPE_EVENT);
	frame.event.msg.event_type = htonl(BWFM_E_LINK);
	frame.event.msg.flags = htons(1);
	frame.event.msg.addr = peer;
	return fwrite(&frame, sizeof(frame), 1, stdout) != 1 ||
	    fwrite(&update, sizeof(update), 1, stdout) != 1;
}
