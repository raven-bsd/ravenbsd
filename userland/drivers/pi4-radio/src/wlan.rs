// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! SDPCM/BCDC to the same Ethernet ring consumed by netd. Only the
//! descriptor region is shared. The supplicant and all wire buffers are private.
use raven_pi4::{
    bcdc::{Association, Frame, Station},
    sdio::{Error, Sdpcm},
};
use raven_proto_net::ring::{
    BUFFER_SIZE, DESC_FIRST, DESC_LAST, Desc, Ring, RingConsumer, RingHeader, RingLayout,
    RingProducer,
};
use virtio_net::{
    ControlInfo, MAX_FRAME_LEN, MacAddress, RING_RX_BUFFERS, frame_desc, ring_layout,
};

/// Only the trusted backend may attest to installation of both CCMP keys.
/// An EAPOL packet, a link event or a successful write is never an attestation.
pub enum Decision {
    /// More handshake traffic or firmware confirmation is needed.
    Pending,
    /// Pairwise and group keys are installed for the specified association.
    Installed(Association),
}

/// Host-private authenticated key management. No control methods on the frame ring.
pub trait Supplicant {
    /// Begin a fresh handshake after the previous association was revoked.
    fn associate(&mut self, _peer: Association) -> Result<(), Error> {
        Ok(())
    }
    /// Process a validated EAPOL envelope from this association's AP.
    fn eapol(&mut self, peer: Association, frame: &[u8]) -> Result<Decision, Error>;
    /// Advance handshake deadlines even when the AP sends no more frames.
    fn poll(&mut self) -> Result<(), Error> {
        Ok(())
    }
    /// Pending Ethernet reply retained across SDPCM credit exhaustion.
    fn reply(&self) -> Option<(Association, &[u8])> {
        None
    }
    /// Commit the reply only after the complete function 2 transfer.
    fn sent(&mut self) -> Result<Decision, Error> {
        Err(Error::Protocol)
    }
    /// Cancel outstanding operations and remove keys before changing peers.
    fn revoke(&mut self);
}

/// One hosted station with a fixed netd frame ring.
pub struct Wlan<'a, S: Supplicant> {
    bus: Sdpcm,
    station: Station,
    auth: S,
    region: &'a mut [u8],
    layout: RingLayout,
    mac: [u8; 6],
}

impl<'a, S: Supplicant> Wlan<'a, S> {
    /// Initialize an empty ring on a bootstrapped SDPCM transport.
    pub fn new(mac: [u8; 6], bus: Sdpcm, auth: S, region: &'a mut [u8]) -> Result<Self, Error> {
        let layout = ring_layout().map_err(|_| Error::Range)?;
        if mac[0] & 1 != 0 || mac == [0; 6] || region.len() != layout.region_len() {
            return Err(Error::Range);
        }
        region.fill(0);
        layout
            .write_header(region, 0, 0)
            .map_err(|_| Error::Range)?;
        Ok(Self {
            bus,
            station: Station::default(),
            auth,
            region,
            layout,
            mac,
        })
    }

    #[cfg(test)]
    pub(crate) fn region(&mut self) -> &mut [u8] {
        self.region
    }

    /// Report carrier only while ordinary traffic is authorized.
    pub fn info(&self) -> ControlInfo {
        ControlInfo {
            mac: MacAddress(self.mac),
            mtu: 1500,
            link: self.station.authorized(),
            ring_offset: 0,
            ring_len: self.region.len(),
            dma_len: self.region.len(),
            rx_count: self.layout.rx_count(),
            tx_count: self.layout.tx_count(),
            pool_len: self.layout.pool_len(),
        }
    }

    /// Close the port on controller loss or key-management timeout.
    pub fn disconnect(&mut self) {
        self.station.disconnect();
        self.auth.revoke();
    }

    /// One firmware data/event frame. DCMD replies belong to the controller owner.
    pub fn receive(&mut self, packet: &[u8]) -> Result<(), Error> {
        let (channel, body) = self
            .bus
            .receive(packet)
            .inspect_err(|_| self.disconnect())?;
        // NetBSD if_bwfm_sdio.c consumes header-only credit updates
        // before BCDC dispatch. The sequence and window are now current.
        if body.is_empty() {
            return Ok(());
        }
        let frame = self.station.receive(channel, body).inspect_err(|_| {
            if channel == 1 {
                self.disconnect();
            }
        })?;
        match frame {
            Frame::Disconnected => self.auth.revoke(),
            Frame::Associated(peer) => {
                self.auth.revoke();
                self.auth
                    .associate(peer)
                    .inspect_err(|_| self.disconnect())?;
            }
            Frame::Other => (),
            Frame::Eapol(data) => {
                let peer = self.station.association().ok_or(Error::Protocol)?;
                if data.len() < 18
                    || data[..6] != self.mac
                    || data[6..12] != peer.bssid
                    || !matches!(&data[14..16], [1..=3, 0..=3])
                    || usize::from(u16::from_be_bytes([data[16], data[17]])) != data.len() - 18
                {
                    return Err(Error::Protocol);
                }
                let decision = self
                    .auth
                    .eapol(peer, data)
                    .inspect_err(|_| self.disconnect())?;
                self.apply(decision)?;
            }
            Frame::Ethernet(data) => {
                if !ordinary(data) || (data[0] & 1 == 0 && data[..6] != self.mac) {
                    return Err(Error::Protocol);
                }
                let h = RingHeader::read_from(self.region).map_err(|_| Error::Range)?;
                if h.rx_prod.wrapping_sub(h.rx_cons) >= u32::from(self.layout.rx_count()) {
                    return Err(Error::NoCredit);
                }
                let slot = h.rx_prod as usize % RING_RX_BUFFERS;
                let offset = self.layout.buffer_offset(slot).ok_or(Error::Range)?;
                self.region[offset..offset + data.len()].copy_from_slice(data);
                let desc = Desc::new(offset as u64, data.len() as u32, DESC_FIRST | DESC_LAST);
                RingProducer::new(self.region, self.layout, Ring::Rx)
                    .map_err(|_| Error::Range)?
                    .push(desc)
                    .map_err(|_| Error::NoCredit)?;
            }
        }
        Ok(())
    }

    fn apply(&mut self, decision: Decision) -> Result<(), Error> {
        let Decision::Installed(peer) = decision else {
            return Ok(());
        };
        if self.station.association() != Some(peer) || self.auth.reply().is_some() {
            self.disconnect();
            return Err(Error::Protocol);
        }
        if !self.station.authorized() {
            // Never replay TX enqueued before authentication or on an old AP.
            let mut tx =
                RingConsumer::new(self.region, self.layout, Ring::Tx).map_err(|_| Error::Range)?;
            for _ in 0..tx.len() {
                tx.pop();
            }
        }
        self.station.keys_installed(peer)
    }

    /// Controller-side access to negotiated parameters, never exposed by the scheme.
    pub fn supplicant(&self) -> &S {
        &self.auth
    }

    /// Run from the controller event loop on timer wakeups, including idle waits.
    pub fn poll_auth(&mut self) -> Result<(), Error> {
        self.auth.poll().inspect_err(|_| self.disconnect())
    }

    /// Controller window shared by private EAPOL and ordinary TX.
    pub fn tx_credits(&self) -> u8 {
        self.bus.credits()
    }

    /// Private outbound path. No scheme request or ring opcode dispatches here.
    pub fn flush_eapol(
        &mut self,
        write: impl FnOnce(&[u8]) -> Result<(), Error>,
    ) -> Result<bool, Error> {
        self.poll_auth()?;
        let Some((peer, frame)) = self.auth.reply() else {
            return Ok(false);
        };
        if frame.get(6..12) != Some(self.mac.as_slice()) {
            self.disconnect();
            return Err(Error::Protocol);
        }
        self.station
            .send_eapol(peer, &mut self.bus, frame, &mut [0; 1536], write)
            .inspect_err(|e| {
                if *e != Error::NoCredit {
                    self.disconnect()
                }
            })?;
        let decision = self.auth.sent().inspect_err(|_| self.disconnect())?;
        self.apply(decision)?;
        Ok(true)
    }

    /// A busy transport retains the descriptor. Invalid descriptors are
    /// retired so that one malformed frame cannot stall the whole queue.
    pub fn transmit(
        &mut self,
        write: impl FnOnce(&[u8]) -> Result<(), Error>,
    ) -> Result<bool, Error> {
        let Some(desc) = RingConsumer::new(self.region, self.layout, Ring::Tx)
            .map_err(|_| Error::Range)?
            .peek()
        else {
            return Ok(false);
        };
        let mut copy = [0; MAX_FRAME_LEN];
        let data = frame_desc(self.region, &self.layout, desc).filter(|data| {
            self.station.authorized()
                && (14..=MAX_FRAME_LEN).contains(&data.len())
                && desc.addr
                    >= self
                        .layout
                        .buffer_offset(RING_RX_BUFFERS)
                        .unwrap_or(usize::MAX) as u64
                && desc.addr.is_multiple_of(BUFFER_SIZE as u64)
        });
        let mut sent = false;
        if let Some(data) = data {
            let frame = &mut copy[..data.len()];
            frame.copy_from_slice(data);
            if ordinary(frame) && frame[6..12] == self.mac {
                self.station
                    .transmit(&mut self.bus, frame, &mut [0; 1536], write)
                    .inspect_err(|e| {
                        if *e != Error::NoCredit {
                            self.disconnect()
                        }
                    })?;
                sent = true;
            }
        }
        RingConsumer::new(self.region, self.layout, Ring::Tx)
            .map_err(|_| Error::Range)?
            .pop();
        Ok(sent)
    }
}

// This station serves untagged IPv4, ARP and IPv6 only. Neither VLAN
// encapsulation nor LLC/SNAP may tunnel control traffic onto the ring.
fn ordinary(data: &[u8]) -> bool {
    matches!(&data[12..14], [8, 0 | 6] | [0x86, 0xdd])
}

impl<S: Supplicant> Drop for Wlan<'_, S> {
    fn drop(&mut self) {
        self.disconnect();
    }
}
