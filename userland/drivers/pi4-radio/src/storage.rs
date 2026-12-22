// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Private, fixed-size radio records. The trusted launcher serializes writers
//! and supplies an independent wrapping key for each purpose.
use chacha20poly1305::{KeyInit, Tag, XChaCha20Poly1305, XNonce, aead::AeadInPlace};
pub use raven_pi4::bluetooth::Error;
use zeroize::Zeroizing;

#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
mod file;
#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
pub use file::FileSlot;

const NONCE: usize = 24;
/// XChaCha20-Poly1305 nonce and detached tag, surrounding the ciphertext.
pub const OVERHEAD: usize = NONCE + 16;

/// Private single-writer storage. Only confirmed absence returns `None`.
pub trait Slot<const N: usize> {
    /// Read one exact record or fail on any metadata, length or I/O error.
    fn read(&self) -> Result<Option<[u8; N]>, Error>;
    /// Publish once and flush. Never overwrite another record.
    fn insert(&mut self, record: &[u8; N]) -> Result<(), Error>;
    /// Delete and flush. Repeatable after an uncertain flush.
    fn erase(&mut self) -> Result<(), Error>;
}

/// Authenticated records for trusted radio services. Callers must supply
/// distinct versioned contexts and verify the identity before deletion.
pub struct Sealed<S, const N: usize> {
    slot: S,
    cipher: XChaCha20Poly1305,
}

impl<S: Slot<N>, const N: usize> Sealed<S, N> {
    /// The wrapping key never goes to the slot.
    pub fn new(slot: S, key: Zeroizing<[u8; 32]>) -> Self {
        Self {
            slot,
            cipher: XChaCha20Poly1305::new((&*key).into()),
        }
    }

    /// Authenticate and decrypt an exact-length payload.
    pub fn load<const P: usize>(
        &self,
        context: &[u8],
    ) -> Result<Option<Zeroizing<[u8; P]>>, Error> {
        if N.checked_sub(OVERHEAD) != Some(P) {
            return Err(Error::Identity);
        }
        let Some(record) = self.slot.read()? else {
            return Ok(None);
        };
        let (nonce, rest) = record.split_at(NONCE);
        let (data, tag) = rest.split_at(P);
        let mut clear = Zeroizing::new([0; P]);
        clear.copy_from_slice(data);
        self.cipher
            .decrypt_in_place_detached(
                XNonce::from_slice(nonce),
                context,
                &mut clear[..],
                Tag::from_slice(tag),
            )
            .map_err(|_| Error::Identity)?;
        Ok(Some(clear))
    }

    /// Publish only to a confirmed empty slot and check the committed bytes.
    pub fn store(&mut self, context: &[u8], clear: &[u8]) -> Result<(), Error> {
        if N.checked_sub(OVERHEAD) != Some(clear.len()) || self.slot.read()?.is_some() {
            return Err(Error::Identity);
        }
        let mut record = Zeroizing::new([0; N]);
        let (nonce, rest) = record.split_at_mut(NONCE);
        #[cfg(any(target_os = "none", target_os = "ravenbsd"))]
        if raven_rt::sys::getrandom_nonblock(nonce) != Ok(NONCE) {
            return Err(Error::Transport);
        }
        #[cfg(not(any(target_os = "none", target_os = "ravenbsd")))]
        getrandom::fill(nonce).map_err(|_| Error::Transport)?;
        let (data, tag) = rest.split_at_mut(clear.len());
        data.copy_from_slice(clear);
        let mac = self
            .cipher
            .encrypt_in_place_detached(XNonce::from_slice(nonce), context, data)
            .map_err(|_| Error::Transport)?;
        tag.copy_from_slice(&mac);
        self.slot.insert(&record)?;
        if self.slot.read()?.as_ref() != Some(&*record) {
            return Err(Error::Transport);
        }
        Ok(())
    }

    /// After checking record identity, flush even on a retry after unlink.
    pub fn erase(&mut self) -> Result<(), Error> {
        self.slot.erase()?;
        if self.slot.read()?.is_some() {
            return Err(Error::Transport);
        }
        Ok(())
    }
}

/// Consume one exact message from a launcher pipe filled and closed before
/// spawn. No environment, command-line or filesystem fallback.
#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
pub fn receive<const N: usize>(fd: i32) -> Result<Zeroizing<[u8; N]>, Error> {
    use raven_rt::{stdio, sys};
    let pipe = stdio::inherited_fd(fd)
        .map_err(|_| Error::Transport)?
        .ok_or(Error::Identity)?;
    let mut message = Zeroizing::new([0; N]);
    let mut trailing = Zeroizing::new([0; 1]);
    let valid = pipe.kind == 4
        && sys::read(pipe.handle, &mut message[..]) == Ok(N)
        && sys::read(pipe.handle, &mut trailing[..]) == Ok(0);
    sys::handle_close(pipe.handle).map_err(|_| Error::Transport)?;
    if !valid {
        return Err(Error::Identity);
    }
    Ok(message)
}
