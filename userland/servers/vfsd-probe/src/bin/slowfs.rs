// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Test-only vfsd backing provider for the `maps/lifetime` held-PageIn rows.
//!
//! `held` files delay the first positional read long enough for the client to unmap or exit
//! while vfsd is inside the PageIn; `fail` files delay and then return EIO.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::collections::BTreeMap;

use raven_abi::errno::Errno;
use raven_proto_fs::{
    DT_DIR, DT_REG, FSNODE_FLAG_OFD, FsNode, FsNodeReply, OpenFlags, S_IFDIR, S_IFREG, Stat,
};
use raven_rt::entry;
use raven_scheme::{Ctx, FsNodeOut, Handler, HandlerError, HandlerResult, Opened, Server};

entry!(main);

const PAGE: usize = 4096;
const HOLD_NS: u64 = 1_000_000_000;
const FAIL_NS: u64 = 250_000_000;

#[derive(Clone, Copy)]
enum Mode {
    Dir,
    Held,
    Fail,
}

struct SlowHandler {
    next: u64,
    files: BTreeMap<u64, Mode>,
}

impl SlowHandler {
    fn new() -> Self {
        Self {
            next: 1,
            files: BTreeMap::new(),
        }
    }
}

fn node_header(response: &mut [u8], reply: FsNodeReply) -> HandlerResult<usize> {
    let mut encoded = [0u8; 64];
    let length = reply.encode(&mut encoded).map_err(|_| Errno::EPROTO)?;
    let output = response.get_mut(..length).ok_or(Errno::EINVAL)?;
    output.copy_from_slice(&encoded[..length]);
    Ok(length)
}

impl Handler for SlowHandler {
    fn open_with(
        &mut self,
        path: &str,
        _flags: OpenFlags,
        _mode: u32,
        _ctx: &Ctx,
    ) -> HandlerResult<Opened> {
        let mode = if path.is_empty() || path == "/" {
            Mode::Dir
        } else if path.contains("fail") {
            Mode::Fail
        } else {
            Mode::Held
        };
        let id = self.next;
        self.next = self.next.saturating_add(1);
        self.files.insert(id, mode);
        Ok(Opened::File(id))
    }

    fn read(&mut self, file: u64, offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
        self.pread(file, offset, buffer)
    }

    fn pread(&mut self, file: u64, _offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
        let mode = *self.files.get(&file).ok_or(Errno::EBADF)?;
        match mode {
            Mode::Dir => Err(Errno::EISDIR.into()),
            Mode::Fail => {
                let _ = raven_rt::sys::nanosleep(FAIL_NS);
                Err(Errno::EIO.into())
            }
            Mode::Held => {
                let _ = raven_rt::sys::nanosleep(HOLD_NS);
                for (index, byte) in buffer.iter_mut().enumerate() {
                    *byte = u8::try_from(index % 251).unwrap_or(0);
                }
                Ok(buffer.len())
            }
        }
    }

    fn fsnode_out(
        &mut self,
        request: &[u8],
        response: &mut [u8],
        _ctx: &Ctx,
    ) -> HandlerResult<FsNodeOut> {
        let node = FsNode::decode(request).map_err(|_| Errno::EPROTO)?;
        match node {
            FsNode::Root { .. } => {
                let reply = FsNodeReply {
                    kind: u16::from(DT_DIR),
                    flags: 0,
                    reference: 1,
                    cookie: 0,
                    length: 0,
                };
                Ok(FsNodeOut::plain(node_header(response, reply)?))
            }
            FsNode::Child { name, .. } => {
                let (reference, kind) = match name {
                    b"held" => (2, DT_REG),
                    b"fail" => (3, DT_REG),
                    _ => return Err(Errno::ENOENT.into()),
                };
                let reply = FsNodeReply {
                    kind: u16::from(kind),
                    flags: 0,
                    reference,
                    cookie: 0,
                    length: 0,
                };
                Ok(FsNodeOut::plain(node_header(response, reply)?))
            }
            FsNode::Parent { .. } => {
                let reply = FsNodeReply {
                    kind: u16::from(DT_DIR),
                    flags: 0,
                    reference: 1,
                    cookie: 0,
                    length: 0,
                };
                Ok(FsNodeOut::plain(node_header(response, reply)?))
            }
            FsNode::OpenFinal {
                wire_flags, name, ..
            } => {
                let mode = match name {
                    b"held" => Mode::Held,
                    b"fail" => Mode::Fail,
                    _ => return Err(Errno::ENOENT.into()),
                };
                let id = self.next;
                self.next = self.next.saturating_add(1);
                self.files.insert(id, mode);
                let handle = raven_scheme::Client::new()
                    .open_node(id, u32::from(wire_flags))
                    .map_err(HandlerError::from)?;
                let reference = match name {
                    b"held" => 2,
                    b"fail" => 3,
                    _ => return Err(Errno::ENOENT.into()),
                };
                let reply = FsNodeReply {
                    kind: u16::from(DT_REG),
                    flags: FSNODE_FLAG_OFD,
                    reference,
                    cookie: 0,
                    length: 0,
                };
                let written = node_header(response, reply)?;
                Ok(FsNodeOut {
                    written,
                    attach: Some(handle),
                })
            }
            FsNode::DirRead { .. } => {
                let reply = FsNodeReply {
                    kind: u16::from(DT_DIR),
                    flags: 0,
                    reference: 1,
                    cookie: 0,
                    length: 0,
                };
                Ok(FsNodeOut::plain(node_header(response, reply)?))
            }
            FsNode::PathFinal { .. } => Err(Errno::ENOSYS.into()),
        }
    }

    fn fstat(&mut self, file: u64) -> HandlerResult<Stat> {
        let mode = *self.files.get(&file).ok_or(Errno::EBADF)?;
        let (kind, size, blocks) = match mode {
            Mode::Dir => (S_IFDIR | 0o755, 0, 0),
            Mode::Held | Mode::Fail => (S_IFREG | 0o644, PAGE as u64, 8),
        };
        Ok(Stat {
            ino: 1,
            size,
            blocks,
            mtime: 0,
            ctime: 0,
            atime: 0,
            mode: kind,
            nlink: 1,
            uid: 0,
            gid: 0,
        })
    }

    fn dup(&mut self, file: u64) -> HandlerResult<u64> {
        let mode = *self.files.get(&file).ok_or(Errno::EBADF)?;
        let id = self.next;
        self.next = self.next.saturating_add(1);
        self.files.insert(id, mode);
        Ok(id)
    }

    fn close(&mut self, file: u64) -> HandlerResult<()> {
        self.files
            .remove(&file)
            .map(|_| ())
            .ok_or(Errno::EBADF.into())
    }
}

fn main(_args: raven_rt::Args) -> i32 {
    let mut server = match Server::register("slowfs") {
        Ok(server) => server,
        Err(error) => {
            raven_rt::eprintln!("slowfs: {}", error.description());
            return 1;
        }
    };
    let mut handler = SlowHandler::new();
    server.run(&mut handler)
}
