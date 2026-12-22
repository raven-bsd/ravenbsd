// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! One encrypted Classic keyboard bond, independent of WLAN credentials.
use crate::keyboard::Bonds;
use crate::storage::{Error, OVERHEAD, Sealed, Slot};
use zeroize::Zeroizing;

const CONTEXT: &[u8] = b"RavenBSD Classic HID authenticated bond v1";
const PAYLOAD: usize = 6 + 16;
/// XChaCha20-Poly1305 nonce, encrypted address and key, detached tag.
pub type Record = [u8; OVERHEAD + PAYLOAD];
/// Single keyboard record on a trusted filesystem.
#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
pub type FileSlot = crate::storage::FileSlot<{ size_of::<Record>() }>;

/// The transport callback handles a single HCI Link Key Request. No public
/// operation returns a key or passes it to an unverified peer.
pub struct ProtectedBonds<S, T> {
    records: Sealed<S, { size_of::<Record>() }>,
    reply: T,
}

impl<S: Slot<{ size_of::<Record>() }>, T: FnMut([u8; 6], &[u8; 16]) -> Result<(), Error>>
    ProtectedBonds<S, T>
{
    /// Provision a dedicated key from a trusted source outside the slot.
    pub fn new(slot: S, key: Zeroizing<[u8; 32]>, reply: T) -> Self {
        Self {
            records: Sealed::new(slot, key),
            reply,
        }
    }

    fn load(&self, peer: [u8; 6]) -> Result<Option<Zeroizing<[u8; PAYLOAD]>>, Error> {
        let clear = self.records.load::<PAYLOAD>(CONTEXT)?;
        if clear.as_ref().is_some_and(|bytes| bytes[..6] != peer) {
            return Err(Error::Identity);
        }
        Ok(clear)
    }
}

impl<S: Slot<{ size_of::<Record>() }>, T: FnMut([u8; 6], &[u8; 16]) -> Result<(), Error>> Bonds
    for ProtectedBonds<S, T>
{
    fn contains(&self, peer: [u8; 6]) -> Result<bool, Error> {
        Ok(self.load(peer)?.is_some())
    }
    fn store(&mut self, peer: [u8; 6], key: &[u8; 16]) -> Result<(), Error> {
        if peer == [0; 6] || peer == [255; 6] {
            return Err(Error::Identity);
        }
        let mut clear = Zeroizing::new([0; PAYLOAD]);
        clear[..6].copy_from_slice(&peer);
        clear[6..].copy_from_slice(key);
        self.records.store(CONTEXT, &clear[..])
    }
    fn reply(&mut self, peer: [u8; 6]) -> Result<(), Error> {
        let clear = self.load(peer)?.ok_or(Error::Identity)?;
        (self.reply)(peer, clear[6..].try_into().map_err(|_| Error::Identity)?)
    }
    fn with_link_key(
        &mut self,
        peer: [u8; 6],
        send: impl FnOnce(&[u8; 16]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let clear = self.load(peer)?.ok_or(Error::Identity)?;
        send(clear[6..].try_into().map_err(|_| Error::Identity)?)
    }
    fn remove(&mut self, peer: [u8; 6]) -> Result<(), Error> {
        self.load(peer)?;
        self.records.erase()
    }
}
