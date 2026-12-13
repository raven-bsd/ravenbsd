// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Controlled `slow:` provider for the VF08 isolation fixture.
//!
//! The provider is intentionally serialized like a real filesystem server: one
//! `pread` of page 1 of `data` writes `ramfs:/ready` and waits for
//! `ramfs:/go`.  While it waits, `vfsd` must still serve every other provider.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::vec;

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, Rights};
use raven_pager::managed::{FILE_FLUSH, FILE_PAGE_IN, FILE_RELEASE, ManagedPacket};
use raven_proto_fs::{
    Call, CallRequest, CallResponse, FILE_MAP_LEN, FileMapRequest, MMAP_FLAGS_MASK, O_CREAT,
    O_TRUNC, O_WRONLY, OpenFlags, PROT_EXEC, PROT_MASK, PROT_READ, PROT_WRITE, S_IFDIR, S_IFMT,
    S_IFREG, Stat, StatFs, StatVfs,
};
use raven_rt::entry;
use raven_rt::fs;
use raven_rt::println;
use raven_scheme::provider;
use raven_scheme::{CallReply, Ctx, Handler, HandlerResult, OpenTable, Opened, Server};

entry!(main);

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    raven_rt::exit(2)
}

const PAGE: u64 = 4096;
const DATA_PAGES: u64 = 4;
const OTHER_PAGES: u64 = 1;
const DATA_INO: u64 = 10;
const OTHER_INO: u64 = 11;
const ROOT_INO: u64 = 1;
const DATA: u8 = 0;
const OTHER: u8 = 1;
const ROOT: u8 = 2;

struct SlowHandler {
    opens: OpenTable<u8>,
    ready: bool,
    /// Owner-only `FILE_BACKING_CTL` provider control.
    ctl: Handle,
    /// Live managed backing ids.
    backings: BTreeMap<u64, u64>,
}

impl SlowHandler {
    fn new() -> Self {
        Self {
            opens: OpenTable::new(),
            ready: false,
            ctl: Handle::NONE,
            backings: BTreeMap::new(),
        }
    }

    fn set_provider_ctl(&mut self, ctl: Handle) {
        self.ctl = ctl;
    }

    fn content(&self, file: u64) -> Result<u8, Errno> {
        self.opens
            .get(file)
            .map(|entry| entry.file)
            .ok_or(Errno::EBADF)
    }

    fn stat_for(content: u8) -> Stat {
        let (ino, size, mode) = match content {
            DATA => (DATA_INO, DATA_PAGES * PAGE, S_IFREG),
            OTHER => (OTHER_INO, OTHER_PAGES * PAGE, S_IFREG),
            _ => (ROOT_INO, 0, S_IFDIR),
        };
        Stat {
            ino,
            size,
            blocks: size.div_ceil(512),
            mtime: 0,
            ctime: 0,
            atime: 0,
            mode: mode | 0o755,
            nlink: 1,
            uid: 0,
            gid: 0,
        }
    }

    fn signal_ready(&mut self) {
        if self.ready {
            return;
        }
        self.ready = true;
        if let Ok(mut file) = fs::open("ramfs:/ready", O_CREAT | O_WRONLY | O_TRUNC) {
            let _ = file.write(b"1");
        }
    }

    fn wait_go() {
        loop {
            if fs::stat("ramfs:/go").is_ok() {
                return;
            }
            let _ = raven_rt::nanosleep(1_000_000);
        }
    }

    fn fill(&self, content: u8, offset: u64, buffer: &mut [u8]) -> Result<usize, Errno> {
        let (pages, byte) = match content {
            DATA => (DATA_PAGES, 0),
            OTHER => (OTHER_PAGES, 0x5a),
            _ => return Err(Errno::EISDIR),
        };
        let size = pages * PAGE;
        if offset >= size {
            return Ok(0);
        }
        let available = usize::try_from((size - offset).min(buffer.len() as u64))
            .map_err(|_| Errno::EOVERFLOW)?;
        for (index, value) in buffer[..available].iter_mut().enumerate() {
            let position = offset + index as u64;
            *value = if content == DATA {
                0xa0u8.wrapping_add((position / PAGE) as u8)
            } else {
                byte
            };
        }
        Ok(available)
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

    fn map_grant(&mut self, file: u64, map: FileMapRequest) -> HandlerResult<CallReply> {
        if self.ctl == Handle::NONE {
            return Err(Errno::ENOSYS.into());
        }
        if map.flags & !MMAP_FLAGS_MASK != 0 || map.prot == 0 || map.prot & !PROT_MASK != 0 {
            return Err(Errno::EINVAL.into());
        }
        if map.prot & PROT_EXEC != 0 {
            return Err(Errno::EACCES.into());
        }
        let (content, flags) = {
            let open = self.opens.get(file).ok_or(Errno::EBADF)?;
            (open.file, open.flags)
        };
        if !flags.readable() {
            return Err(Errno::EBADF.into());
        }
        if map.len == 0
            || !map.offset.is_multiple_of(PAGE)
            || !map.len.is_multiple_of(PAGE)
            || map.offset.checked_add(map.len).is_none()
        {
            return Err(Errno::EINVAL.into());
        }
        let stat = Self::stat_for(content);
        if stat.mode & S_IFMT != S_IFREG {
            return Err(Errno::ENODEV.into());
        }
        let shared = map.shared();
        if shared && map.prot & PROT_WRITE != 0 && !flags.writable() {
            return Err(Errno::EACCES.into());
        }
        let max_prot = if shared && !flags.writable() {
            PROT_READ
        } else {
            PROT_READ | PROT_WRITE
        };
        let (grant, lease) = provider::grant(
            self.ctl,
            shared,
            stat.ino,
            stat.ino.max(1),
            stat.size,
            map.offset,
            map.len,
            max_prot,
        )?;
        self.backings.insert(lease.backing, stat.ino);
        let mut rights = Rights::READ.union(Rights::MAP).union(Rights::TRANSFER);
        if shared && flags.writable() {
            rights = rights.union(Rights::WRITE);
        }
        let mut reply = CallReply::new(0);
        reply.attach(grant, rights.bits())?;
        Ok(reply)
    }

    fn managed(&mut self, packet: ManagedPacket, ctx: &Ctx) -> HandlerResult<CallReply> {
        match packet.op {
            FILE_PAGE_IN => {
                let content = match packet.ino {
                    DATA_INO => DATA,
                    OTHER_INO => OTHER,
                    _ => return Err(Errno::EINVAL.into()),
                };
                if content == DATA && packet.page == 1 {
                    self.signal_ready();
                    Self::wait_go();
                }
                let stat = Self::stat_for(content);
                let offset = packet.page.saturating_mul(PAGE);
                if offset >= stat.size {
                    return Err(Errno::ENXIO.into());
                }
                let valid =
                    usize::try_from((stat.size - offset).min(PAGE)).map_err(|_| Errno::EIO)?;
                let mut buffer = vec![0u8; valid];
                let read = self.fill(content, offset, &mut buffer)?;
                if read != valid {
                    return Err(Errno::EIO.into());
                }
                provider::page_bytes_in(ctx.request, packet.token, &buffer)?;
                Ok(CallReply::new(0))
            }
            FILE_RELEASE => {
                self.backings.remove(&packet.backing);
                Ok(CallReply::new(0))
            }
            FILE_FLUSH => Ok(CallReply::new(0)),
            _ => Err(Errno::EINVAL.into()),
        }
    }
}

impl Handler for SlowHandler {
    fn open_with(
        &mut self,
        path: &str,
        flags: OpenFlags,
        _mode: u32,
        _ctx: &Ctx,
    ) -> HandlerResult<Opened> {
        if !flags.readable() {
            return Err(Errno::EACCES.into());
        }
        let content = match path {
            "" => ROOT,
            "data" => DATA,
            "other" => OTHER,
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

    fn pread(&mut self, file: u64, offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
        let content = self.content(file)?;
        if content == DATA && (PAGE..2 * PAGE).contains(&offset) {
            self.signal_ready();
            Self::wait_go();
        }
        Ok(self.fill(content, offset, buffer)?)
    }

    fn read(&mut self, file: u64, offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
        let content = self.content(file)?;
        if offset != 0 {
            return Err(Errno::EINVAL.into());
        }
        if content == DATA {
            self.signal_ready();
            Self::wait_go();
        }
        Ok(self.fill(content, 0, buffer)?)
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
        let written = self.call(file, request, response)?;
        Ok(CallReply::new(written))
    }

    fn call(&mut self, _file: u64, request: &[u8], response: &mut [u8]) -> HandlerResult<usize> {
        let decoded = CallRequest::decode(request).map_err(|_| Errno::EPROTO)?;
        match decoded.call {
            Call::Lstat { path } => {
                let content = match path {
                    b"" => ROOT,
                    b"data" => DATA,
                    b"other" => OTHER,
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
            Call::Statfs => {
                let statfs = StatFs {
                    block_size: PAGE as u32,
                    blocks: DATA_PAGES + OTHER_PAGES,
                    free_blocks: 0,
                    files: 3,
                    free_files: 0,
                };
                CallResponse::StatFs { status: 0, statfs }
                    .encode(response)
                    .map_err(|_| Errno::EPROTO.into())
            }
            Call::Statvfs => {
                let statvfs = StatVfs {
                    block_size: PAGE,
                    fragment_size: PAGE,
                    blocks: DATA_PAGES + OTHER_PAGES,
                    free_blocks: 0,
                    available_blocks: 0,
                    files: 3,
                    free_files: 0,
                    available_files: 0,
                    fsid: 1,
                    flags: 0,
                    name_max: 255,
                };
                CallResponse::StatVfs { status: 0, statvfs }
                    .encode(response)
                    .map_err(|_| Errno::EPROTO.into())
            }
            Call::Sync => Self::status(response, Ok(())),
            _ => Self::status(response, Err(Errno::ENOSYS)),
        }
    }
}

fn main(_args: raven_rt::Args) -> i32 {
    let mut server = match Server::register("slow") {
        Ok(server) => server,
        Err(error) => {
            println!("vf08-slow: register {}", error.0);
            return 1;
        }
    };
    let mut handler = SlowHandler::new();
    match provider::register(server.provider_handle(), false) {
        Ok(ctl) => handler.set_provider_ctl(ctl),
        Err(error) => {
            println!("vf08-slow: provider register {}", error.0);
            return 1;
        }
    }
    println!("vf08-slow: ready");
    loop {
        let Some(packet) = server.poll(None) else {
            continue;
        };
        let _ = server.dispatch(packet, &mut handler);
    }
}
