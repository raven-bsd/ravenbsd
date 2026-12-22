// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! A single pinned WPA2-Personal/CCMP network. Only the derived PMK is
//! stored, encrypted. Network identity is authenticated and supplied by
//! the caller on each use. Never expose a PMK through a client operation.
use super::{Error, derive};
use pi4_radio::storage::{OVERHEAD, Sealed, Slot};
use zeroize::Zeroizing;

const DOMAIN: &[u8] = b"RavenBSD WPA2-PSK CCMP v1";
pub const RECORD_LEN: usize = OVERHEAD + 32;

fn context(ssid: &[u8], ap: [u8; 6]) -> Result<[u8; DOMAIN.len() + 39], Error> {
    if !(1..=32).contains(&ssid.len()) || ap == [0; 6] || ap[0] & 1 != 0 {
        return Err(Error::Range);
    }
    let mut aad = [0; DOMAIN.len() + 39];
    let (domain, identity) = aad.split_at_mut(DOMAIN.len());
    domain.copy_from_slice(DOMAIN);
    identity[..6].copy_from_slice(&ap);
    identity[6] = ssid.len() as u8;
    identity[7..7 + ssid.len()].copy_from_slice(ssid);
    Ok(aad)
}

/// Private to the trusted provisioning worker and station. Stop any
/// existing station and clear firmware keys before forgetting a profile.
pub struct Network<S>(Sealed<S, RECORD_LEN>);

impl<S: Slot<RECORD_LEN>> Network<S> {
    pub fn new(slot: S, key: Zeroizing<[u8; 32]>) -> Self {
        Self(Sealed::new(slot, key))
    }

    /// One-use launcher message: wrapping key, passphrase length, then
    /// printable ASCII padded with zeroes to 63 bytes. Consume and wipe it.
    pub fn provision_message(
        slot: S,
        ssid: &[u8],
        ap: [u8; 6],
        message: Zeroizing<[u8; 96]>,
    ) -> Result<(), Error> {
        let len = usize::from(message[32]);
        let text = &message[33..];
        if len > text.len() || text[len..].iter().any(|&b| b != 0) {
            return Err(Error::Range);
        }
        let mut key = Zeroizing::new([0; 32]);
        key.copy_from_slice(&message[..32]);
        Self::new(slot, key).provision(ssid, ap, &text[..len])
    }

    /// The caller owns and must wipe its input passphrase.
    pub fn provision(&mut self, ssid: &[u8], ap: [u8; 6], pass: &[u8]) -> Result<(), Error> {
        let aad = context(ssid, ap)?;
        let pmk = derive(ssid, pass)?;
        self.0.store(&aad, &pmk[..]).map_err(|_| Error::Protocol)
    }

    pub(crate) fn unlock(&self, ssid: &[u8], ap: [u8; 6]) -> Result<Zeroizing<[u8; 32]>, Error> {
        self.0
            .load(&context(ssid, ap)?)
            .map_err(|_| Error::Protocol)?
            .ok_or(Error::Protocol)
    }

    /// Authenticate an existing profile before deletion. Retry the flush
    /// after an uncertain unlink, even if the record is already absent.
    pub fn forget(&mut self, ssid: &[u8], ap: [u8; 6]) -> Result<(), Error> {
        self.0
            .load::<32>(&context(ssid, ap)?)
            .map_err(|_| Error::Protocol)?;
        self.0.erase().map_err(|_| Error::Protocol)
    }
}
