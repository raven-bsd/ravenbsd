// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Remote block backend: a `Device` over a driver's `disk:` scheme.
//!
//! The driver serves the same `raven-proto-block` framing as `blockd` itself. The read handle is
//! kept open across operations and bound to the device generation; a write-capable handle is
//! opened separately and only when the caller asks to write. When the kernel reports that the
//! driver server has exited (`EIO`), the cached handles are closed, the device is reopened, its
//! geometry is refreshed and a read is retried once. A write or flush is never retried: an
//! uncertain write must keep its error.

use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_proto_block::{
    BlockInfo, MAX_SECTORS, Op, REPLY_HEADER_LEN, REQUEST_HEADER_LEN, Request, SECTOR_SIZE,
    decode_reply, reply_capacity,
};
use raven_scheme::{Client, Kernel, RtKernel};

use crate::device::Device;

/// Wire open flags.
const OPEN_READ: u32 = 1;
const OPEN_READ_WRITE: u32 = 3;

/// A cached driver handle and the device generation it belongs to.
struct Cached {
    handle: Handle,
    generation: u64,
}

/// A block device behind a driver scheme.
pub struct RemoteDisk<K: Kernel = RtKernel> {
    client: Client<K>,
    path: String,
    info: BlockInfo,
    request: Vec<u8>,
    response: Vec<u8>,
    read: Option<Cached>,
    write: Option<Cached>,
    generation: u64,
}

impl RemoteDisk<RtKernel> {
    /// Open `path` (for example `disk:0`) and query its geometry.
    #[cfg_attr(test, allow(dead_code))] // production entry point; host tests inject a mock client
    pub fn open(path: &str) -> Result<Self, Errno> {
        Self::open_with(Client::new(), path)
    }
}

impl<K: Kernel> RemoteDisk<K> {
    /// Open `path` over a caller-provided scheme client and query its geometry.
    pub fn open_with(client: Client<K>, path: &str) -> Result<Self, Errno> {
        let request_len = REQUEST_HEADER_LEN + MAX_SECTORS as usize * SECTOR_SIZE as usize;
        let response_len = REPLY_HEADER_LEN + MAX_SECTORS as usize * SECTOR_SIZE as usize;
        let mut disk = Self {
            client,
            path: path.to_string(),
            info: BlockInfo::default(),
            request: vec![0u8; request_len],
            response: vec![0u8; response_len],
            read: None,
            write: None,
            generation: 0,
        };
        disk.refresh_info()?;
        Ok(disk)
    }

    /// Return the cached handle for `writable`, opening it when absent or stale.
    fn handle(&mut self, writable: bool) -> Result<Handle, Errno> {
        let slot = if writable {
            &mut self.write
        } else {
            &mut self.read
        };
        if let Some(cached) = slot {
            if cached.generation == self.generation {
                return Ok(cached.handle);
            }
            let handle = cached.handle;
            *slot = None;
            let _ = self.client.close(handle);
        }
        let flags = if writable { OPEN_READ_WRITE } else { OPEN_READ };
        let handle = self.client.open(&self.path, flags)?;
        *slot = Some(Cached {
            handle,
            generation: self.generation,
        });
        Ok(handle)
    }

    /// Close every cached handle and advance the device generation.
    fn invalidate(&mut self) {
        if let Some(cached) = self.read.take() {
            let _ = self.client.close(cached.handle);
        }
        if let Some(cached) = self.write.take() {
            let _ = self.client.close(cached.handle);
        }
        self.generation = self.generation.wrapping_add(1);
    }

    /// Encode one request into the shared request buffer.
    fn encode(&mut self, op: Op, sector: u64, count: u32, data: &[u8]) -> Result<usize, Errno> {
        let request = Request {
            op,
            sector,
            count,
            data,
        };
        let end = REQUEST_HEADER_LEN
            .checked_add(data.len())
            .ok_or(Errno::EINVAL)?;
        request
            .encode(self.request.get_mut(..end).ok_or(Errno::EINVAL)?)
            .map_err(|_| Errno::EINVAL)
    }

    /// Send the encoded request on the cached handle for `writable`.
    fn send(
        &mut self,
        request_len: usize,
        capacity: usize,
        writable: bool,
    ) -> Result<usize, Errno> {
        let handle = self.handle(writable)?;
        let result = self.client.call(
            handle,
            self.request.get(..request_len).ok_or(Errno::EINVAL)?,
            self.response.get_mut(..capacity).ok_or(Errno::EINVAL)?,
        );
        let length = result?;
        if length > capacity {
            return Err(Errno::EPROTO);
        }
        Ok(length)
    }

    /// Decode a reply and map its status to an errno.
    fn decode(&self, length: usize) -> Result<usize, Errno> {
        let (status, payload) = decode_reply(self.response.get(..length).ok_or(Errno::EPROTO)?)
            .map_err(|_| Errno::EPROTO)?;
        if status != 0 {
            if (-4095..0).contains(&status) {
                return Err(Errno((-status) as u16));
            }
            return Err(Errno::EPROTO);
        }
        Ok(payload.len())
    }

    /// Read and validate the device geometry over the cached read handle.
    ///
    /// A changed geometry means the name now resolves to a different device, so a
    /// write handle opened for the previous identity is closed.
    fn refresh_info(&mut self) -> Result<(), Errno> {
        let length = self.exchange(Op::Info, 0, 0, &[], false, false)?;
        let payload = self
            .response
            .get(REPLY_HEADER_LEN..REPLY_HEADER_LEN + length)
            .ok_or(Errno::EPROTO)?;
        let info = BlockInfo::decode(payload).map_err(|_| Errno::EPROTO)?;
        if info.sector_size != SECTOR_SIZE || info.sectors == 0 {
            return Err(Errno::EINVAL);
        }
        if self.info.sectors != 0
            && self.info != info
            && let Some(cached) = self.write.take()
        {
            let _ = self.client.close(cached.handle);
        }
        self.info = info;
        Ok(())
    }

    /// Execute one operation on the cached handles.
    ///
    /// `retry_stale` is set only for idempotent operations. A kernel `EIO` means the
    /// driver server exited: the handles are invalidated, the device is reopened with
    /// fresh geometry and the operation is retried once. A write or flush passes
    /// `retry_stale = false`, so an uncertain write is never sent twice.
    fn exchange(
        &mut self,
        op: Op,
        sector: u64,
        count: u32,
        data: &[u8],
        writable: bool,
        retry_stale: bool,
    ) -> Result<usize, Errno> {
        let request_len = self.encode(op, sector, count, data)?;
        let capacity = reply_capacity(op, count).map_err(|_| Errno::EINVAL)?;
        match self.send(request_len, capacity, writable) {
            Ok(length) => self.decode(length),
            Err(error) if error == Errno::EIO && retry_stale => {
                self.invalidate();
                self.refresh_info()?;
                let request_len = self.encode(op, sector, count, data)?;
                let length = self.send(request_len, capacity, writable)?;
                self.decode(length)
            }
            Err(error) => {
                if error == Errno::EIO {
                    self.invalidate();
                }
                Err(error)
            }
        }
    }
}

impl<K: Kernel> Drop for RemoteDisk<K> {
    fn drop(&mut self) {
        if let Some(cached) = self.read.take() {
            let _ = self.client.close(cached.handle);
        }
        if let Some(cached) = self.write.take() {
            let _ = self.client.close(cached.handle);
        }
    }
}

impl<K: Kernel> Device for RemoteDisk<K> {
    fn info(&self) -> BlockInfo {
        self.info
    }

    fn read_sectors(&mut self, sector: u64, buffer: &mut [u8]) -> Result<(), Errno> {
        if buffer.is_empty() || !buffer.len().is_multiple_of(SECTOR_SIZE as usize) {
            return Err(Errno::EINVAL);
        }
        let count =
            u32::try_from(buffer.len() / SECTOR_SIZE as usize).map_err(|_| Errno::EINVAL)?;
        if count == 0 || count > MAX_SECTORS {
            return Err(Errno::EINVAL);
        }
        let length = self.exchange(Op::Read, sector, count, &[], false, true)?;
        if length != buffer.len() {
            return Err(Errno::EIO);
        }
        let payload = self
            .response
            .get(REPLY_HEADER_LEN..REPLY_HEADER_LEN + length)
            .ok_or(Errno::EIO)?;
        buffer.copy_from_slice(payload);
        Ok(())
    }

    fn write_sectors(&mut self, sector: u64, data: &[u8]) -> Result<(), Errno> {
        if self.info.read_only != 0 {
            return Err(Errno::EROFS);
        }
        if data.is_empty() || !data.len().is_multiple_of(SECTOR_SIZE as usize) {
            return Err(Errno::EINVAL);
        }
        let count = u32::try_from(data.len() / SECTOR_SIZE as usize).map_err(|_| Errno::EINVAL)?;
        if count == 0 || count > MAX_SECTORS {
            return Err(Errno::EINVAL);
        }
        if self.exchange(Op::Write, sector, count, data, true, false)? != 0 {
            return Err(Errno::EIO);
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Errno> {
        if self.exchange(Op::Flush, 0, 0, &[], false, false)? != 0 {
            return Err(Errno::EIO);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "remote_ut.rs"]
mod tests;
