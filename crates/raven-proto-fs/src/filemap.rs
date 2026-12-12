// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Exact `OP_FILE_MAP` request for the managed file-mapping lane.
//!
//! The assessment §5.1 request is exactly 32 bytes:
//! `{version:u16=1, op:u16=25, reserved:u32=0, offset:u64, len:u64, flags:u32, prot:u32}`.
//! Only [`MMAP_SHARED`] at bit zero is defined for `flags`; `prot` is the requested initial
//! protection (`READ`, `WRITE`, `EXEC`). The provider validates the exact shape, the reserved
//! bits, the offset/length and the protection ceiling before it creates a backing or lease.

use crate::ProtoError;
use crate::wire::{Reader, Writer};

/// The managed file-map opcode.
pub const OP_FILE_MAP: u16 = 25;
/// Exact encoded request size.
pub const FILE_MAP_LEN: usize = 32;
/// Request version.
pub const FILE_MAP_VERSION: u16 = 1;
/// `flags` bit zero: the mapping is shared with the file.
pub const MMAP_SHARED: u32 = 1 << 0;
/// Allowed `flags` bits.
pub const MMAP_FLAGS_MASK: u32 = MMAP_SHARED;

/// Protection bit: readable.
pub const PROT_READ: u32 = 1 << 0;
/// Protection bit: writable.
pub const PROT_WRITE: u32 = 1 << 1;
/// Protection bit: executable.
pub const PROT_EXEC: u32 = 1 << 2;
/// Allowed protection bits.
pub const PROT_MASK: u32 = PROT_READ | PROT_WRITE | PROT_EXEC;

/// One exact `OP_FILE_MAP` request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileMapRequest {
    /// Byte offset of the requested window.
    pub offset: u64,
    /// Requested length in bytes.
    pub len: u64,
    /// Only [`MMAP_SHARED`] may be set.
    pub flags: u32,
    /// Requested initial protection.
    pub prot: u32,
}

impl FileMapRequest {
    /// Build one request.
    pub const fn new(offset: u64, len: u64, shared: bool, prot: u32) -> Self {
        Self {
            offset,
            len,
            flags: if shared { MMAP_SHARED } else { 0 },
            prot,
        }
    }

    /// True when the mapping is shared.
    pub const fn shared(&self) -> bool {
        self.flags & MMAP_SHARED != 0
    }

    /// Encode the exact 32-byte request.
    pub fn encode(&self, output: &mut [u8; FILE_MAP_LEN]) -> Result<(), ProtoError> {
        let mut writer = Writer::new(output);
        writer.put_u16(FILE_MAP_VERSION)?;
        writer.put_u16(OP_FILE_MAP)?;
        writer.put_u32(0)?;
        writer.put_u64(self.offset)?;
        writer.put_u64(self.len)?;
        writer.put_u32(self.flags)?;
        writer.put_u32(self.prot)?;
        if writer.position() != FILE_MAP_LEN {
            return Err(ProtoError::Truncated);
        }
        Ok(())
    }

    /// Decode exactly one 32-byte request, rejecting version, opcode, reserved bits and
    /// unknown flags.
    pub fn decode(input: &[u8]) -> Result<Self, ProtoError> {
        if input.len() != FILE_MAP_LEN {
            return Err(if input.len() < FILE_MAP_LEN {
                ProtoError::Truncated
            } else {
                ProtoError::TrailingBytes
            });
        }
        let mut reader = Reader::new(input);
        if reader.get_u16()? != FILE_MAP_VERSION {
            return Err(ProtoError::UnsupportedVersion);
        }
        if reader.get_u16()? != OP_FILE_MAP {
            return Err(ProtoError::UnknownOp(OP_FILE_MAP));
        }
        if reader.get_u32()? != 0 {
            return Err(ProtoError::Malformed);
        }
        let offset = reader.get_u64()?;
        let len = reader.get_u64()?;
        let flags = reader.get_u32()?;
        if flags & !MMAP_FLAGS_MASK != 0 {
            return Err(ProtoError::Malformed);
        }
        let prot = reader.get_u32()?;
        if prot & !PROT_MASK != 0 {
            return Err(ProtoError::Malformed);
        }
        if reader.position() != FILE_MAP_LEN {
            return Err(ProtoError::TrailingBytes);
        }
        Ok(Self {
            offset,
            len,
            flags,
            prot,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_exact_size() {
        let request = FileMapRequest::new(4096, 8192, true, PROT_READ | PROT_WRITE);
        let mut bytes = [0u8; FILE_MAP_LEN];
        request.encode(&mut bytes).expect("encode");
        assert_eq!(FileMapRequest::decode(&bytes), Ok(request));
        assert!(request.shared());
    }

    #[test]
    fn reserved_flags_and_protection_are_rejected() {
        let mut bytes = [0u8; FILE_MAP_LEN];
        FileMapRequest::new(0, 4096, false, PROT_READ)
            .encode(&mut bytes)
            .expect("encode");
        let mut bad = bytes;
        bad[4] = 1;
        assert_eq!(FileMapRequest::decode(&bad), Err(ProtoError::Malformed));
        let mut bad = bytes;
        bad[28] = 8;
        assert_eq!(FileMapRequest::decode(&bad), Err(ProtoError::Malformed));
        assert_eq!(
            FileMapRequest::decode(&bytes[..FILE_MAP_LEN - 1]),
            Err(ProtoError::Truncated)
        );
    }
}
