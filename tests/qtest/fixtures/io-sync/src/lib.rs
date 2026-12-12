// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Controlled sync-scope provider for the VF11 truthful-sync fixture.
//!
//! One variant reports an in-band `EIO` from `SYNC`; the other counts completed syncs and
//! exposes the count through a `count` file. Both serve a real scheme root so `vfsd` can pin it.

#![no_std]

extern crate alloc;

use alloc::format;
use raven_abi::errno::Errno;
use raven_proto_fs::{
    Call, CallRequest, CallResponse, OpenFlags, S_IFDIR, S_IFMT, S_IFREG, Stat, StatFs,
};
use raven_rt::println;
use raven_scheme::{Ctx, Handler, HandlerResult, OpenTable, Opened, Server};

const ROOT: u8 = 0;
const COUNT: u8 = 1;
const COUNT_LEN: u64 = 24;

struct SyncHandler {
    fail: bool,
    syncs: u64,
    opens: OpenTable<u8>,
}

impl SyncHandler {
    fn new(fail: bool) -> Self {
        Self {
            fail,
            syncs: 0,
            opens: OpenTable::new(),
        }
    }

    fn content(&self, file: u64) -> Result<u8, Errno> {
        self.opens
            .get(file)
            .map(|entry| entry.file)
            .ok_or(Errno::EBADF)
    }

    fn stat_for(content: u8) -> Stat {
        match content {
            COUNT => Stat {
                ino: 2,
                size: COUNT_LEN,
                blocks: COUNT_LEN.div_ceil(512),
                mode: S_IFREG | 0o644,
                nlink: 1,
                ..Stat::default()
            },
            _ => Stat {
                ino: 1,
                size: 0,
                blocks: 0,
                mode: S_IFDIR | 0o755,
                nlink: 2,
                ..Stat::default()
            },
        }
    }

    fn status(response: &mut [u8], result: Result<(), Errno>) -> HandlerResult<usize> {
        let status = match result {
            Ok(()) => 0,
            Err(error) => -i32::from(error.0),
        };
        CallResponse::Status(status)
            .encode(response)
            .map_err(|_| Errno::EPROTO.into())
    }
}

impl Handler for SyncHandler {
    fn open_with(
        &mut self,
        path: &str,
        flags: OpenFlags,
        _mode: u32,
        _ctx: &Ctx,
    ) -> HandlerResult<Opened> {
        let content = match path {
            "" => ROOT,
            "count" => COUNT,
            _ => return Err(Errno::ENOENT.into()),
        };
        let id = self.opens.insert(content, flags)?;
        Ok(Opened::File(id))
    }

    fn close(&mut self, file: u64) -> HandlerResult<()> {
        self.opens.close(file)?;
        Ok(())
    }

    fn dup(&mut self, file: u64) -> HandlerResult<u64> {
        Ok(self.opens.dup(file)?)
    }

    fn fstat(&mut self, file: u64) -> HandlerResult<Stat> {
        Ok(Self::stat_for(self.content(file)?))
    }

    fn read(&mut self, file: u64, offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
        if offset != 0 {
            return Err(Errno::EINVAL.into());
        }
        if self.content(file)? != COUNT {
            return Err(Errno::EISDIR.into());
        }
        let cursor = self
            .opens
            .get(file)
            .map(|entry| entry.cursor())
            .ok_or(Errno::EBADF)?;
        let bytes = format!("{}", self.syncs).into_bytes();
        let start = usize::try_from(cursor).map_err(|_| Errno::EOVERFLOW)?;
        let available = bytes.get(start..).unwrap_or(&[]);
        let count = available.len().min(buffer.len());
        buffer[..count].copy_from_slice(&available[..count]);
        self.opens
            .get_mut(file)
            .ok_or(Errno::EBADF)?
            .set_cursor(cursor.saturating_add(count as u64));
        Ok(count)
    }

    fn write(&mut self, _file: u64, _offset: u64, _buffer: &[u8]) -> HandlerResult<usize> {
        Err(Errno::EROFS.into())
    }

    fn call(&mut self, _file: u64, request: &[u8], response: &mut [u8]) -> HandlerResult<usize> {
        let decoded = CallRequest::decode(request).map_err(|_| Errno::EPROTO)?;
        match decoded.call {
            Call::Lstat { path } => {
                let content = match path {
                    b"" => ROOT,
                    b"count" => COUNT,
                    _ => return Self::status(response, Err(Errno::ENOENT)),
                };
                let stat = Self::stat_for(content);
                if stat.mode & S_IFMT == S_IFDIR && !path.is_empty() {
                    return Self::status(response, Err(Errno::ENOTDIR));
                }
                CallResponse::Stat { status: 0, stat }
                    .encode(response)
                    .map_err(|_| Errno::EPROTO.into())
            }
            Call::Statfs => CallResponse::StatFs {
                status: 0,
                statfs: StatFs::default(),
            }
            .encode(response)
            .map_err(|_| Errno::EPROTO.into()),
            Call::Sync => {
                if self.fail {
                    return Self::status(response, Err(Errno::EIO));
                }
                self.syncs = self.syncs.saturating_add(1);
                Self::status(response, Ok(()))
            }
            _ => Self::status(response, Err(Errno::ENOSYS)),
        }
    }
}

/// Register `scheme` and serve until the process exits.
pub fn serve(scheme: &str, fail: bool) -> i32 {
    let mut server = match Server::register(scheme) {
        Ok(server) => server,
        Err(error) => {
            println!("io-sync-provider: register {}", error.0);
            return 1;
        }
    };
    println!("io-sync-provider: {scheme} ready");
    let mut handler = SyncHandler::new(fail);
    loop {
        let Some(packet) = server.poll(None) else {
            continue;
        };
        let _ = server.dispatch(packet, &mut handler);
    }
}
