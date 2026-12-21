// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Managed pager operation packets for the R06 cut.
//!
//! `tickets/CONTRACTS-R06-ADDENDUM.md` defines the original provider operations that carry the
//! exact backing identity `{provider, ino, incarnation, backing_id, seq, page, token}` in the
//! packet body. `FileRelease` zeroes page/seq and removes the exact lease; `FileFlush` zeroes
//! page and appends the requested byte range. Ordinary `CALL` data cannot be a managed operation:
//! the kernel request binding is the provenance. Forward fills extend the
//! packet only for providers that registered the corresponding capability.

use crate::backing::{FileKey, LeaseToken, ProviderId};

/// Managed packet magic (`RBMP`).
pub const MANAGED_MAGIC: u32 = 0x5242_4D50;
/// Managed header: magic, op, reserved.
pub const MANAGED_HEADER: usize = 8;
/// Managed identity body: provider, ino, incarnation, backing_id, seq, page, token.
pub const MANAGED_BODY: usize = 56;
/// PageIn/PageOut/Release packet size.
pub const MANAGED_SIZE: usize = MANAGED_HEADER + MANAGED_BODY;
/// FileFlush packet size: identity body plus first_byte/end_byte.
pub const MANAGED_FLUSH_SIZE: usize = MANAGED_SIZE + 16;
/// A split-phase request holds at most 32 KiB of unpublished data.
pub const MAX_FILL_PAGES: u8 = 8;

/// Provider page operation.
pub const FILE_PAGE_IN: u16 = 9;
/// Provider page writeback.
pub const FILE_PAGE_OUT: u16 = 10;
/// Remove the exact lease after earlier work retired.
pub const FILE_RELEASE: u16 = 11;
/// Flush the requested backing range.
pub const FILE_FLUSH: u16 = 13;
/// Fill one demanded page and a bounded prefix of its optional neighbors.
pub const FILE_PAGE_IN_RUN: u16 = 14;

/// Why a managed packet was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagedError {
    /// The buffer is shorter than the operation's packet.
    TooShort,
    /// The magic does not match [`MANAGED_MAGIC`].
    BadMagic,
    /// The op is not a managed page operation.
    BadOp,
    /// A reserved field is non-zero.
    BadReserved,
    /// Provider, incarnation, backing or lease token is zero.
    BadIdentity,
    /// Release carries page/sequence, or a range is inverted.
    BadRange,
}

/// One managed pager operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ManagedPacket {
    /// One of the managed file operations.
    pub op: u16,
    /// Total pages offered by [`FILE_PAGE_IN_RUN`], including demand.
    /// Legacy operations carry zero here.
    pub run_pages: u8,
    /// Registered provider instance.
    pub provider: u64,
    /// Provider-local inode.
    pub ino: u64,
    /// Nonzero incarnation.
    pub incarnation: u64,
    /// Live backing id.
    pub backing: u64,
    /// Published content sequence.
    pub seq: u64,
    /// Absolute page index; zero for Release/Flush.
    pub page: u64,
    /// Exact lease token.
    pub token: u64,
    /// Flush first byte (zero for other operations).
    pub first: u64,
    /// Flush end byte (zero for other operations).
    pub end: u64,
}

impl ManagedPacket {
    fn from_key(
        op: u16,
        key: FileKey,
        backing: u64,
        seq: u64,
        page: u64,
        token: LeaseToken,
    ) -> Self {
        Self {
            op,
            run_pages: 0,
            provider: key.provider.get(),
            ino: key.ino,
            incarnation: key.incarnation,
            backing,
            seq,
            page,
            token: token.get(),
            first: 0,
            end: 0,
        }
    }

    /// PageIn for one absolute page.
    pub fn page_in(key: FileKey, backing: u64, seq: u64, page: u64, token: LeaseToken) -> Self {
        Self::from_key(FILE_PAGE_IN, key, backing, seq, page, token)
    }

    /// Extend a page-in request for a provider that opted into forward fills.
    pub fn page_in_run(
        key: FileKey,
        backing: u64,
        seq: u64,
        page: u64,
        token: LeaseToken,
        pages: u8,
    ) -> Self {
        let mut packet = Self::from_key(FILE_PAGE_IN_RUN, key, backing, seq, page, token);
        packet.run_pages = pages;
        packet
    }

    /// PageOut for one absolute page.
    pub fn page_out(key: FileKey, backing: u64, seq: u64, page: u64, token: LeaseToken) -> Self {
        Self::from_key(FILE_PAGE_OUT, key, backing, seq, page, token)
    }

    /// Release the exact lease; page and sequence are zero.
    pub fn release(key: FileKey, backing: u64, token: LeaseToken) -> Self {
        Self::from_key(FILE_RELEASE, key, backing, 0, 0, token)
    }

    /// Flush `[first, end)` on the backing; page is zero.
    pub fn flush(
        key: FileKey,
        backing: u64,
        seq: u64,
        token: LeaseToken,
        first: u64,
        end: u64,
    ) -> Self {
        let mut packet = Self::from_key(FILE_FLUSH, key, backing, seq, 0, token);
        packet.first = first;
        packet.end = end;
        packet
    }

    /// The typed identity carried by the packet.
    pub fn key(&self) -> Option<FileKey> {
        FileKey::new(ProviderId::new(self.provider)?, self.ino, self.incarnation)
    }

    /// The typed lease token.
    pub fn lease(&self) -> Option<LeaseToken> {
        LeaseToken::new(self.token)
    }

    /// Encode into `output`; returns the number of bytes written.
    pub fn encode(&self, output: &mut [u8]) -> Result<usize, ManagedError> {
        let size = match self.op {
            FILE_FLUSH => MANAGED_FLUSH_SIZE,
            _ => MANAGED_SIZE,
        };
        if output.len() < size {
            return Err(ManagedError::TooShort);
        }
        if self.provider == 0 || self.incarnation == 0 || self.backing == 0 || self.token == 0 {
            return Err(ManagedError::BadIdentity);
        }
        if self.op == FILE_RELEASE && (self.page != 0 || self.seq != 0) {
            return Err(ManagedError::BadRange);
        }
        if self.op == FILE_FLUSH && (self.page != 0 || self.first > self.end) {
            return Err(ManagedError::BadRange);
        }
        self.validate_run()?;
        output[0..4].copy_from_slice(&MANAGED_MAGIC.to_le_bytes());
        output[4..6].copy_from_slice(&self.op.to_le_bytes());
        // The new operation uses its own header field. Legacy operations
        // continue to require these two bytes to be zero.
        output[6] = self.run_pages;
        output[7] = 0;
        let fields = [
            self.provider,
            self.ino,
            self.incarnation,
            self.backing,
            self.seq,
            self.page,
            self.token,
        ];
        for (index, value) in fields.iter().enumerate() {
            let start = MANAGED_HEADER + index * 8;
            output[start..start + 8].copy_from_slice(&value.to_le_bytes());
        }
        if self.op == FILE_FLUSH {
            output[MANAGED_SIZE..MANAGED_SIZE + 8].copy_from_slice(&self.first.to_le_bytes());
            output[MANAGED_SIZE + 8..MANAGED_FLUSH_SIZE].copy_from_slice(&self.end.to_le_bytes());
        }
        Ok(size)
    }

    /// Decode and validate one managed packet.
    pub fn decode(input: &[u8]) -> Result<Self, ManagedError> {
        if input.len() < MANAGED_SIZE {
            return Err(ManagedError::TooShort);
        }
        let magic = u32::from_le_bytes(input[0..4].try_into().map_err(|_| ManagedError::TooShort)?);
        if magic != MANAGED_MAGIC {
            return Err(ManagedError::BadMagic);
        }
        let op = u16::from_le_bytes(input[4..6].try_into().map_err(|_| ManagedError::TooShort)?);
        if !matches!(
            op,
            FILE_PAGE_IN | FILE_PAGE_OUT | FILE_RELEASE | FILE_FLUSH | FILE_PAGE_IN_RUN
        ) {
            return Err(ManagedError::BadOp);
        }
        if input[7] != 0 || (op != FILE_PAGE_IN_RUN && input[6] != 0) {
            return Err(ManagedError::BadReserved);
        }
        if op == FILE_PAGE_IN_RUN && input.len() != MANAGED_SIZE {
            return Err(ManagedError::BadRange);
        }
        let mut fields = [0u64; 7];
        for (index, value) in fields.iter_mut().enumerate() {
            let start = MANAGED_HEADER + index * 8;
            *value = u64::from_le_bytes(
                input[start..start + 8]
                    .try_into()
                    .map_err(|_| ManagedError::TooShort)?,
            );
        }
        let size = match op {
            FILE_FLUSH => MANAGED_FLUSH_SIZE,
            _ => MANAGED_SIZE,
        };
        if input.len() < size {
            return Err(ManagedError::TooShort);
        }
        let (first, end) = if op == FILE_FLUSH {
            (
                u64::from_le_bytes(
                    input[MANAGED_SIZE..MANAGED_SIZE + 8]
                        .try_into()
                        .map_err(|_| ManagedError::TooShort)?,
                ),
                u64::from_le_bytes(
                    input[MANAGED_SIZE + 8..MANAGED_FLUSH_SIZE]
                        .try_into()
                        .map_err(|_| ManagedError::TooShort)?,
                ),
            )
        } else {
            (0, 0)
        };
        let packet = Self {
            op,
            run_pages: input[6],
            provider: fields[0],
            ino: fields[1],
            incarnation: fields[2],
            backing: fields[3],
            seq: fields[4],
            page: fields[5],
            token: fields[6],
            first,
            end,
        };
        if packet.provider == 0
            || packet.incarnation == 0
            || packet.backing == 0
            || packet.token == 0
        {
            return Err(ManagedError::BadIdentity);
        }
        if op == FILE_RELEASE && (packet.page != 0 || packet.seq != 0) {
            return Err(ManagedError::BadRange);
        }
        if op == FILE_FLUSH && (packet.page != 0 || first > end) {
            return Err(ManagedError::BadRange);
        }
        packet.validate_run()?;
        Ok(packet)
    }

    fn validate_run(&self) -> Result<(), ManagedError> {
        if self.op == FILE_PAGE_IN_RUN {
            if !(2..=MAX_FILL_PAGES).contains(&self.run_pages)
                || self.page.checked_add(u64::from(self.run_pages)).is_none()
            {
                return Err(ManagedError::BadRange);
            }
        } else if self.run_pages != 0 {
            return Err(ManagedError::BadReserved);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "managed_ut.rs"]
mod tests;
