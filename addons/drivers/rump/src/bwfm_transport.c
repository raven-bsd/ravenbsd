/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
/* Keep NetBSD's private SDPCM layout, credits, clock and completion in
 * the same translation unit as the donor. Only the SDIO RX call sites
 * are redirected. Ordinary authorized frames continue through bwfm_rx. */
#define bwfm_rx raven_bwfm_receive
#include "if_bwfm_sdio.c"
#undef bwfm_rx

bool
raven_bwfm_eapol_ready(struct bwfm_softc *bwfm)
{
	struct bwfm_sdio_softc *sc = (void *)bwfm;
	return bwfm_sdio_tx_ok(sc) && !MBUFQ_FIRST(&sc->sc_tx_queue);
}

int
raven_bwfm_eapol_tx(struct bwfm_softc *bwfm, const uint8_t *frame, size_t n)
{
	struct bwfm_sdio_softc *sc = (void *)bwfm;
	if (n < ETHER_HDR_LEN || n > ETHER_MAX_LEN || frame[12] != 0x88 || frame[13] != 0x8e)
		return EINVAL;
	if (!raven_bwfm_eapol_ready(bwfm))
		return EAGAIN;
	struct mbuf *m = rump_m_getcl_tx();
	if (!m)
		return EAGAIN;
	memcpy(m->m_data, frame, n);
	m->m_len = m->m_pkthdr.len = n;
	mutex_enter(&sc->sc_lock);
	bwfm_sdio_clkctl(sc, CLK_AVAIL, false);
	uint8_t before = sc->sc_tx_seq;
	if (sc->sc_clkstate == CLK_AVAIL)
		bwfm_sdio_tx_dataframe(sc, m);
	/* NetBSD advances the sequence only after the actual SDIO write. */
	bool sent = sc->sc_tx_seq == (uint8_t)(before + 1);
	mutex_exit(&sc->sc_lock);
	m_freem(m);
	return sent ? 0 : EIO;
}
