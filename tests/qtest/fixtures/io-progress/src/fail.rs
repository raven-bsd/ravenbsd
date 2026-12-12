// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Controlled legacy byte-scheme provider for the VF11 progress fixture.
//!
//! `readfail` returns one 64 KiB window and then fails, and `writefail` commits one 64 KiB
//! window and then fails. `zero` counts data operations without changing its cursor. `count`
//! reports the number of data operations so the fixture can prove a zero-length request never
//! reaches the provider.

#![no_std]
#![no_main]

extern crate alloc;

use raven_abi::errno::Errno;
use raven_proto_fs::{
    Call, CallRequest, CallResponse, OpenFlags, S_IFCHR, S_IFDIR, S_IFMT, S_IFREG, Stat, StatFs,
};
use raven_rt::entry;
use raven_rt::println;
use raven_scheme::{Ctx, Handler, HandlerResult, OpenTable, Opened, Server};

entry!(main);

const WINDOW: u64 = 64 * 1024;
const ZERO_BYTES: u64 = 4096;
const ROOT: u8 = 0;
const READ_FAIL: u8 = 1;
const WRITE_FAIL: u8 = 2;
const ZERO: u8 = 3;
const COUNT: u8 = 4;

struct State {
    content: u8,
}

struct FailHandler {
    opens: OpenTable<State>,
    data_ops: u64,
}

impl FailHandler {
    fn new() -> Self {
        Self {
            opens: OpenTable::new(),
            data_ops: 0,
        }
    }

    fn content(&self, file: u64) -> Result<u8, Errno> {
        self.opens
            .get(file)
            .map(|entry| entry.file.content)
            .ok_or(Errno::EBADF)
    }

    fn cursor(&self, file: u64) -> Result<u64, Errno> {
        self.opens
            .get(file)
            .map(|entry| entry.cursor())
            .ok_or(Errno::EBADF)
    }

    fn set_cursor(&mut self, file: u64, cursor: u64) -> Result<(), Errno> {
        self.opens
            .get_mut(file)
            .map(|entry| entry.set_cursor(cursor))
            .ok_or(Errno::EBADF)
    }

    fn stat_for(content: u8) -> Stat {
        let (ino, size, mode) = match content {
            READ_FAIL | WRITE_FAIL => (10 + u64::from(content), 2 * WINDOW, S_IFCHR),
            ZERO => (20, ZERO_BYTES, S_IFCHR),
            COUNT => (21, 24, S_IFREG),
            _ => (1, 0, S_IFDIR),
        };
        let permissions = if mode == S_IFDIR { 0o755 } else { 0o666 };
        Stat {
            ino,
            size,
            blocks: size.div_ceil(512),
            mode: mode | permissions,
            nlink: 1,
            ..Stat::default()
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

    fn count_bytes(&self) -> alloc::vec::Vec<u8> {
        use alloc::format;
        format!("{}", self.data_ops).into_bytes()
    }
}

impl Handler for FailHandler {
    fn open_with(
        &mut self,
        path: &str,
        flags: OpenFlags,
        _mode: u32,
        _ctx: &Ctx,
    ) -> HandlerResult<Opened> {
        let content = match path {
            "" => ROOT,
            "readfail" => READ_FAIL,
            "writefail" => WRITE_FAIL,
            "zero" => ZERO,
            "count" => COUNT,
            _ => return Err(Errno::ENOENT.into()),
        };
        let id = self.opens.insert(State { content }, flags)?;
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
        let content = self.content(file)?;
        let cursor = self.cursor(file)?;
        match content {
            READ_FAIL => {
                self.data_ops = self.data_ops.saturating_add(1);
                if cursor >= WINDOW {
                    return Err(Errno::EIO.into());
                }
                let count = usize::try_from(WINDOW).unwrap_or(usize::MAX).min(buffer.len());
                for (index, byte) in buffer[..count].iter_mut().enumerate() {
                    *byte = 0x5a ^ (index as u8);
                }
                self.set_cursor(file, WINDOW)?;
                Ok(count)
            }
            ZERO => {
                self.data_ops = self.data_ops.saturating_add(1);
                let count =
                    usize::try_from(ZERO_BYTES.saturating_sub(cursor)).unwrap_or(0).min(buffer.len());
                buffer[..count].fill(0);
                self.set_cursor(file, cursor.saturating_add(count as u64))?;
                Ok(count)
            }
            COUNT => {
                let bytes = self.count_bytes();
                let start = usize::try_from(cursor).map_err(|_| Errno::EOVERFLOW)?;
                let available = bytes.get(start..).unwrap_or(&[]);
                let count = available.len().min(buffer.len());
                buffer[..count].copy_from_slice(&available[..count]);
                self.set_cursor(file, cursor.saturating_add(count as u64))?;
                Ok(count)
            }
            _ => Err(Errno::EISDIR.into()),
        }
    }

    fn write(&mut self, file: u64, offset: u64, buffer: &[u8]) -> HandlerResult<usize> {
        if offset != 0 {
            return Err(Errno::EINVAL.into());
        }
        let content = self.content(file)?;
        let cursor = self.cursor(file)?;
        match content {
            WRITE_FAIL => {
                self.data_ops = self.data_ops.saturating_add(1);
                if cursor >= WINDOW {
                    return Err(Errno::EIO.into());
                }
                let remaining = usize::try_from(WINDOW.saturating_sub(cursor)).unwrap_or(0);
                let count = remaining.min(buffer.len());
                self.set_cursor(file, cursor.saturating_add(count as u64))?;
                Ok(count)
            }
            ZERO => {
                self.data_ops = self.data_ops.saturating_add(1);
                let count = buffer.len();
                self.set_cursor(file, cursor.saturating_add(count as u64))?;
                Ok(count)
            }
            _ => Err(Errno::EBADF.into()),
        }
    }

    fn seek(&mut self, file: u64, offset: i64, whence: u32) -> HandlerResult<u64> {
        let base = match whence {
            0 => 0,
            1 => self.cursor(file)?,
            2 => Self::stat_for(self.content(file)?).size,
            _ => return Err(Errno::EINVAL.into()),
        };
        let target = i128::from(base)
            .checked_add(i128::from(offset))
            .ok_or(Errno::EINVAL)?;
        if target < 0 || target > u64::MAX as i128 {
            return Err(Errno::EINVAL.into());
        }
        let target = target as u64;
        self.set_cursor(file, target)?;
        Ok(target)
    }

    fn call(&mut self, _file: u64, request: &[u8], response: &mut [u8]) -> HandlerResult<usize> {
        let decoded = CallRequest::decode(request).map_err(|_| Errno::EPROTO)?;
        match decoded.call {
            Call::Lstat { path } => {
                let content = match path {
                    b"" => ROOT,
                    b"readfail" => READ_FAIL,
                    b"writefail" => WRITE_FAIL,
                    b"zero" => ZERO,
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
            _ => Self::status(response, Err(Errno::ENOSYS)),
        }
    }
}

fn main(_args: raven_rt::Args) -> i32 {
    let mut server = match Server::register("iofail") {
        Ok(server) => server,
        Err(error) => {
            println!("io-progress-fail: register {}", error.0);
            return 1;
        }
    };
    println!("io-progress-fail: ready");
    let mut handler = FailHandler::new();
    loop {
        let Some(packet) = server.poll(None) else {
            continue;
        };
        let _ = server.dispatch(packet, &mut handler);
    }
}
