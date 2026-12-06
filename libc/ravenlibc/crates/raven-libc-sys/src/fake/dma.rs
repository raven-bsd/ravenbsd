// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Deterministic DMA model of the fake kernel.
//!
//! Mirrors `kernel/src/driver/mod.rs`: the `dma_alloc` argument validation, the `DmaInfo`
//! record that `dma_info` returns and `validate_dma_sync` for `dma_sync`. The fake domain is
//! the unprotected, non-coherent identity domain: `DMA_FLAG_REQUIRE_ISOLATED` fails with
//! `ENOTSUP`, and a cached buffer reports
//! [`DMA_INFO_SYNC_REQUIRED`](raven_abi::syscall::DMA_INFO_SYNC_REQUIRED).

use raven_abi::errno::Errno;
use raven_abi::syscall::{DMA_SYNC_BIDIRECTIONAL, DMA_SYNC_FROM_DEVICE, DMA_SYNC_TO_DEVICE};
use raven_abi::types::Handle;

/// Base of the deterministic fake bus-address range.
pub const BASE: u64 = 0x0000_0001_0000_0000;

/// One allocated fake DMA buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Buffer {
    /// Device-visible bus address.
    pub bus_addr: u64,
    /// Buffer length in bytes.
    pub len: u64,
    /// `DMA_ALLOC` flags.
    pub flags: u32,
}

/// One recorded `DMA_SYNC` call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sync {
    /// Buffer handle.
    pub handle: Handle,
    /// Byte offset inside the buffer.
    pub offset: u64,
    /// Synced length.
    pub len: u64,
    /// Contract C22 sync operation.
    pub op: u32,
}

/// One recorded DMA call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    /// A successful `DMA_ALLOC` request.
    Alloc {
        /// Requested length.
        len: u64,
        /// Effective alignment.
        align: usize,
        /// Bus-address mask width.
        mask_bits: u32,
        /// `DMA_ALLOC` flags.
        flags: u32,
    },
    /// A successful `DMA_INFO` request.
    Info {
        /// Buffer handle.
        handle: Handle,
    },
    /// A successful `DMA_SYNC` request.
    Sync(Sync),
}

/// Fake DMA state.
#[derive(Clone, Debug, Default)]
pub struct World {
    /// Allocated buffers, indexed by the handle object's id.
    pub buffers: host::vec::Vec<Buffer>,
    /// Successful DMA calls in issue order.
    pub calls: host::vec::Vec<Call>,
}

/// Validate a `dma_sync` range and operation; mirrors `kernel/src/driver/mod.rs`.
pub fn validate_sync(buffer_len: u64, offset: u64, len: u64, op: u32) -> Result<(), Errno> {
    let end = offset.checked_add(len).ok_or(Errno::EINVAL)?;
    if end > buffer_len {
        return Err(Errno::EINVAL);
    }
    match op {
        DMA_SYNC_TO_DEVICE | DMA_SYNC_FROM_DEVICE | DMA_SYNC_BIDIRECTIONAL => Ok(()),
        _ => Err(Errno::EOPNOTSUPP),
    }
}
