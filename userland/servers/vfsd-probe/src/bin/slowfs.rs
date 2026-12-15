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
use raven_abi::types::{Handle, Rights};
use raven_pager::managed::{FILE_FLUSH, FILE_PAGE_IN, FILE_PAGE_OUT, FILE_RELEASE, ManagedPacket};
use raven_proto_fs::{
    DT_DIR, DT_REG, FILE_MAP_LEN, FSNODE_FLAG_OFD, FileMapRequest, FsNode, FsNodeReply, OpenFlags,
    PROT_EXEC, PROT_MASK, PROT_READ, PROT_WRITE, S_IFDIR, S_IFREG, Stat,
};
use raven_rt::entry;
use raven_scheme::{
    CallReply, Ctx, FsNodeOut, Handler, HandlerError, HandlerResult, Opened, Server, provider,
};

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
    grants: BTreeMap<(u64, u64), FileSpec>,
    variant: Variant,
    ctl: Handle,
}

impl SlowHandler {
    fn new(variant: Variant) -> Self {
        Self {
            next: 1,
            files: BTreeMap::new(),
            grants: BTreeMap::new(),
            variant,
            ctl: Handle::NONE,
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

    fn call_with(
        &mut self,
        file: u64,
        request: &[u8],
        response: &mut [u8],
        ctx: &Ctx,
    ) -> HandlerResult<CallReply> {
        if file == 0 {
            if let Ok(packet) = ManagedPacket::decode(request) {
                return self.managed(packet, ctx);
            }
            return Err(Errno::EBADF.into());
        }
        if request.len() == FILE_MAP_LEN
            && let Ok(map) = FileMapRequest::decode(request)
        {
            return self.map_grant(file, map);
        }
        let _ = (file, response);
        Err(Errno::ENOSYS.into())
    }
}

impl SlowHandler {
    fn map_grant(&mut self, file: u64, map: FileMapRequest) -> HandlerResult<CallReply> {
        if self.ctl == Handle::NONE {
            return Err(Errno::ENOSYS.into());
        }
        if map.flags & !raven_proto_fs::MMAP_FLAGS_MASK != 0
            || map.prot == 0
            || map.prot & !PROT_MASK != 0
        {
            return Err(Errno::EINVAL.into());
        }
        if map.prot & PROT_EXEC != 0 {
            return Err(Errno::EACCES.into());
        }
        let spec = *self.files.get(&file).ok_or(Errno::EBADF)?;
        if spec.reference == 1 {
            return Err(Errno::ENODEV.into());
        }
        if map.len == 0
            || !map.offset.is_multiple_of(PAGE as u64)
            || !map.len.is_multiple_of(PAGE as u64)
            || map.offset.checked_add(map.len).is_none()
        {
            return Err(Errno::EINVAL.into());
        }
        let shared = map.shared();
        let max_prot = if shared {
            PROT_READ
        } else {
            PROT_READ | PROT_WRITE
        };
        let (grant, _lease) = provider::grant(
            self.ctl,
            shared,
            spec.ino,
            spec.reference,
            spec.len,
            map.offset,
            map.len,
            max_prot,
        )?;
        self.grants.insert((spec.ino, spec.reference), spec);
        let mut rights = Rights::READ.union(Rights::MAP).union(Rights::TRANSFER);
        if shared {
            rights = rights.union(Rights::WRITE);
        }
        let mut reply = CallReply::new(0);
        reply.attach(grant, rights.bits())?;
        Ok(reply)
    }

    fn managed(&mut self, packet: ManagedPacket, ctx: &Ctx) -> HandlerResult<CallReply> {
        let Some(key) = packet.key() else {
            return Err(Errno::EINVAL.into());
        };
        if packet.op == FILE_RELEASE {
            self.grants.remove(&(key.ino, key.incarnation));
            return Ok(CallReply::new(0));
        }
        let spec = self
            .grants
            .get(&(key.ino, key.incarnation))
            .copied()
            .or_else(|| {
                self.files
                    .values()
                    .find(|spec| spec.ino == key.ino && spec.reference == key.incarnation)
                    .copied()
            })
            .ok_or(Errno::ESTALE)?;
        match packet.op {
            FILE_PAGE_IN => {
                let offset = packet.page.saturating_mul(PAGE as u64);
                if offset >= spec.len {
                    return Err(Errno::ENXIO.into());
                }
                let valid = usize::try_from((spec.len - offset).min(PAGE as u64))
                    .map_err(|_| Errno::EIO)?;
                let mut buffer = alloc::vec![0u8; valid];
                fill(spec, offset, &mut buffer)?;
                provider::page_bytes_in(ctx.request, packet.token, &buffer)?;
                Ok(CallReply::new(0))
            }
            FILE_PAGE_OUT => {
                let offset = packet.page.saturating_mul(PAGE as u64);
                if offset >= spec.len {
                    return Err(Errno::ENXIO.into());
                }
                let valid = usize::try_from((spec.len - offset).min(PAGE as u64))
                    .map_err(|_| Errno::EIO)?;
                let mut buffer = alloc::vec![0u8; valid];
                provider::page_bytes_out(ctx.request, packet.token, &mut buffer)?;
                Ok(CallReply::new(0))
            }
            FILE_FLUSH | FILE_RELEASE => Ok(CallReply::new(0)),
            _ => Err(Errno::EINVAL.into()),
        }
    }
}

fn fill(spec: FileSpec, offset: u64, buffer: &mut [u8]) -> HandlerResult<()> {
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
    Ok(())
}

fn main(args: raven_rt::Args) -> i32 {
    let (scheme, variant) = match args.get(0) {
        Some("slowfs-b") => ("slowfs-b", Variant::B),
        _ => ("slowfs", Variant::A),
    };
    let mut server = match Server::register(scheme) {
        Ok(server) => server,
        Err(error) => {
            raven_rt::console_eprintln!("slowfs: {}", error.description());
            return 1;
        }
    };
    let mut handler = SlowHandler::new(variant);
    let ctl = match provider::register(server.provider_handle(), false) {
        Ok(ctl) => ctl,
        Err(error) => {
            raven_rt::console_eprintln!("slowfs: provider register: {}", error.description());
            return 1;
        }
    };
    handler.ctl = ctl;
    server.run(&mut handler)
}
