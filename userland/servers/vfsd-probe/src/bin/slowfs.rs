// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Test-only vfsd backing provider for the `maps` rows.
//!
//! `held` files delay the first positional read long enough for the client to unmap or exit
//! while vfsd is inside the PageIn; `fail` files delay and then return EIO. The identity
//! fixtures return chosen provider inode/reference pairs with deterministic page content so a
//! second instance (`slowfs-b`) can expose the same inode number with distinct bytes.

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
/// One page above 1 GiB: the sparse identity row maps a page that no 1 GiB object can hold.
const SPARSE_LEN: u64 = (1u64 << 30) + PAGE as u64;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pattern {
    /// Delay the first read, then the lifetime page pattern.
    Held,
    /// Delay and fail the read.
    Failing,
    /// Every byte of file page `n` is `base + n`.
    PageBase(u8),
    /// Every byte is `value`.
    Fixed(u8),
}

#[derive(Clone, Copy)]
struct FileSpec {
    ino: u64,
    reference: u64,
    len: u64,
    pattern: Pattern,
}

impl FileSpec {
    const DIR: Self = Self {
        ino: 1,
        reference: 1,
        len: 0,
        pattern: Pattern::Fixed(0),
    };
}

/// Which mounted instance this process serves.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Variant {
    A,
    B,
}

struct SlowHandler {
    next: u64,
    files: BTreeMap<u64, FileSpec>,
    variant: Variant,
}

impl SlowHandler {
    fn new(variant: Variant) -> Self {
        Self {
            next: 1,
            files: BTreeMap::new(),
            variant,
        }
    }

    fn spec(&self, name: &[u8]) -> Option<FileSpec> {
        let pattern = match name {
            b"held" => {
                return Some(FileSpec {
                    ino: 1,
                    reference: 2,
                    len: PAGE as u64,
                    pattern: Pattern::Held,
                });
            }
            b"fail" => {
                return Some(FileSpec {
                    ino: 1,
                    reference: 3,
                    len: PAGE as u64,
                    pattern: Pattern::Failing,
                });
            }
            b"id" => Pattern::PageBase(if self.variant == Variant::A {
                0xa1
            } else {
                0xb2
            }),
            b"overlap" => Pattern::PageBase(0x40),
            b"sparse" => Pattern::Fixed(0x5a),
            b"reuse-a" => Pattern::Fixed(0x6a),
            b"reuse-b" => Pattern::Fixed(0x7b),
            _ => return None,
        };
        let (ino, reference, len) = match name {
            b"id" => (7, 2, 3 * PAGE as u64),
            b"overlap" => (8, 4, 3 * PAGE as u64),
            b"sparse" => (9, 5, SPARSE_LEN),
            b"reuse-a" => (11, 6, PAGE as u64),
            b"reuse-b" => (11, 7, PAGE as u64),
            _ => return None,
        };
        Some(FileSpec {
            ino,
            reference,
            len,
            pattern,
        })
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
        let name = path.trim_matches('/').as_bytes();
        let spec = if name.is_empty() {
            FileSpec::DIR
        } else {
            self.spec(name).ok_or(Errno::ENOENT)?
        };
        let id = self.next;
        self.next = self.next.saturating_add(1);
        self.files.insert(id, spec);
        Ok(Opened::File(id))
    }

    fn read(&mut self, file: u64, offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
        self.pread(file, offset, buffer)
    }

    fn pread(&mut self, file: u64, offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
        let spec = *self.files.get(&file).ok_or(Errno::EBADF)?;
        if offset >= spec.len {
            return Ok(0);
        }
        let want = usize::try_from((spec.len - offset).min(buffer.len() as u64))
            .map_err(|_| Errno::EINVAL)?;
        let buffer = buffer.get_mut(..want).ok_or(Errno::EINVAL)?;
        match spec.pattern {
            Pattern::Failing => {
                let _ = raven_rt::sys::nanosleep(FAIL_NS);
                return Err(Errno::EIO.into());
            }
            Pattern::Held => {
                let _ = raven_rt::sys::nanosleep(HOLD_NS);
                for (index, byte) in buffer.iter_mut().enumerate() {
                    *byte = u8::try_from(index % 251).unwrap_or(0);
                }
            }
            Pattern::PageBase(base) => {
                for (index, byte) in buffer.iter_mut().enumerate() {
                    let absolute = offset.saturating_add(index as u64);
                    let page = u8::try_from(absolute / PAGE as u64).unwrap_or(0);
                    *byte = base.wrapping_add(page);
                }
            }
            Pattern::Fixed(value) => buffer.fill(value),
        }
        Ok(want)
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
                let spec = self.spec(name).ok_or(Errno::ENOENT)?;
                let reply = FsNodeReply {
                    kind: u16::from(DT_REG),
                    flags: 0,
                    reference: spec.reference,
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
                let spec = self.spec(name).ok_or(Errno::ENOENT)?;
                let id = self.next;
                self.next = self.next.saturating_add(1);
                self.files.insert(id, spec);
                let handle = raven_scheme::Client::new()
                    .open_node(id, u32::from(wire_flags))
                    .map_err(HandlerError::from)?;
                let reply = FsNodeReply {
                    kind: u16::from(DT_REG),
                    flags: FSNODE_FLAG_OFD,
                    reference: spec.reference,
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
        let spec = *self.files.get(&file).ok_or(Errno::EBADF)?;
        let (kind, size, blocks) = if spec.reference == 1 {
            (S_IFDIR | 0o755, 0, 0)
        } else {
            (
                S_IFREG | 0o644,
                spec.len,
                spec.len.div_ceil(PAGE as u64) * 8,
            )
        };
        Ok(Stat {
            ino: spec.ino,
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
        let spec = *self.files.get(&file).ok_or(Errno::EBADF)?;
        let id = self.next;
        self.next = self.next.saturating_add(1);
        self.files.insert(id, spec);
        Ok(id)
    }

    fn close(&mut self, file: u64) -> HandlerResult<()> {
        self.files
            .remove(&file)
            .map(|_| ())
            .ok_or(Errno::EBADF.into())
    }
}

fn main(args: raven_rt::Args) -> i32 {
    let (scheme, variant) = match args.get(0) {
        Some("slowfs-b") => ("slowfs-b", Variant::B),
        _ => ("slowfs", Variant::A),
    };
    let mut server = match Server::register(scheme) {
        Ok(server) => server,
        Err(error) => {
            raven_rt::eprintln!("slowfs: {}", error.description());
            return 1;
        }
    };
    let mut handler = SlowHandler::new(variant);
    server.run(&mut handler)
}
