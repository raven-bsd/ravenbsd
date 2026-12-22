// SPDX-License-Identifier: BSD-3-Clause
//! One encrypted Classic keyboard bond. The trusted launcher provisions
//! a wrapping key independently of the filesystem and of console clients.
use crate::keyboard::Bonds;
use chacha20poly1305::{KeyInit, Tag, XChaCha20Poly1305, XNonce, aead::AeadInPlace};
use raven_pi4::bluetooth::Error;
use zeroize::Zeroizing;

#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
mod file;
#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
pub use file::FileSlot;

const CONTEXT: &[u8] = b"RavenBSD Classic HID authenticated bond v1";
const NONCE: usize = 24;
const PAYLOAD: usize = 6 + 16;
/// XChaCha20-Poly1305 nonce, encrypted address and key, detached tag.
pub type Record = [u8; NONCE + PAYLOAD + 16];

/// Private single-writer storage. Only confirmed absence returns `None`.
pub trait BondSlot {
    /// Read one exact record or fail on any metadata, length or I/O error.
    fn read(&self) -> Result<Option<Record>, Error>;
    /// Publish once and flush. Never overwrite another record.
    fn insert(&mut self, record: &Record) -> Result<(), Error>;
    /// Delete and flush. Repeatable after an uncertain flush.
    fn erase(&mut self) -> Result<(), Error>;
}

/// The transport callback handles a single HCI Link Key Request. No public
/// operation returns a key or passes it to an unverified peer.
pub struct ProtectedBonds<S, T> {
    slot: S,
    cipher: XChaCha20Poly1305,
    reply: T,
}

impl<S: BondSlot, T: FnMut([u8; 6], &[u8; 16]) -> Result<(), Error>> ProtectedBonds<S, T> {
    /// Provision a dedicated key from a trusted source outside the slot.
    pub fn new(slot: S, key: Zeroizing<[u8; 32]>, reply: T) -> Self {
        Self {
            slot,
            cipher: XChaCha20Poly1305::new((&*key).into()),
            reply,
        }
    }

    fn load(&self, peer: [u8; 6]) -> Result<Option<Zeroizing<[u8; PAYLOAD]>>, Error> {
        let Some(record) = self.slot.read()? else {
            return Ok(None);
        };
        let (nonce, rest) = record.split_at(NONCE);
        let (data, tag) = rest.split_at(PAYLOAD);
        let mut clear = Zeroizing::new([0; PAYLOAD]);
        clear.copy_from_slice(data);
        self.cipher
            .decrypt_in_place_detached(
                XNonce::from_slice(nonce),
                CONTEXT,
                &mut clear[..],
                Tag::from_slice(tag),
            )
            .map_err(|_| Error::Identity)?;
        if clear[..6] != peer {
            return Err(Error::Identity);
        }
        Ok(Some(clear))
    }
}

impl<S: BondSlot, T: FnMut([u8; 6], &[u8; 16]) -> Result<(), Error>> Bonds
    for ProtectedBonds<S, T>
{
    fn contains(&self, peer: [u8; 6]) -> Result<bool, Error> {
        Ok(self.load(peer)?.is_some())
    }
    fn store(&mut self, peer: [u8; 6], key: &[u8; 16]) -> Result<(), Error> {
        if peer == [0; 6] || peer == [255; 6] || self.contains(peer)? {
            return Err(Error::Identity);
        }
        let mut record = Zeroizing::new([0; NONCE + PAYLOAD + 16]);
        let (nonce, rest) = record.split_at_mut(NONCE);
        #[cfg(any(target_os = "none", target_os = "ravenbsd"))]
        if raven_rt::sys::getrandom_nonblock(nonce) != Ok(NONCE) {
            return Err(Error::Transport);
        }
        #[cfg(not(any(target_os = "none", target_os = "ravenbsd")))]
        getrandom::fill(nonce).map_err(|_| Error::Transport)?;
        let (data, tag) = rest.split_at_mut(PAYLOAD);
        data[..6].copy_from_slice(&peer);
        data[6..].copy_from_slice(key);
        let mac = self
            .cipher
            .encrypt_in_place_detached(XNonce::from_slice(nonce), CONTEXT, data)
            .map_err(|_| Error::Transport)?;
        tag.copy_from_slice(&mac);
        self.slot.insert(&record)?;
        if self.slot.read()?.as_ref() != Some(&*record) {
            return Err(Error::Transport);
        }
        Ok(())
    }
    fn reply(&mut self, peer: [u8; 6]) -> Result<(), Error> {
        let clear = self.load(peer)?.ok_or(Error::Identity)?;
        (self.reply)(peer, clear[6..].try_into().map_err(|_| Error::Identity)?)
    }
    fn remove(&mut self, peer: [u8; 6]) -> Result<(), Error> {
        // Authenticate an existing record before deletion. A retry after an
        // ambiguous unlink must still flush, even when the file is absent.
        self.load(peer)?;
        self.slot.erase()?;
        if self.slot.read()?.is_some() {
            return Err(Error::Transport);
        }
        Ok(())
    }
}
