// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Readiness roots are public. Data operations require a direct grant from
//! the service manager, even if the caller inherited an already-open file.
use crate::keyboard::{Bonds, ConsoleFile, KeyboardService};
use crate::wlan::{Supplicant, Wlan};
use raven_abi::{
    errno::Errno,
    types::{Handle, Rights},
};
use raven_proto_fs::OpenFlags;
use raven_scheme::namespace::require_exact;
use raven_scheme::{Ctx, Handler, HandlerResult, OpenTable, Opened};

enum Node {
    Root,
    Info,
    Start,
}

/// One netd binding. Replacing the consumer requires a new ring; an old
/// attachment can remain mapped after the consumer closes the file.
pub struct WlanScheme<'a, S: Supplicant> {
    /// Controller-side access, never dispatched from a public file.
    pub wlan: Wlan<'a, S>,
    ring: Option<Handle>,
    files: OpenTable<Node>,
    start: bool,
}

impl<'a, S: Supplicant> WlanScheme<'a, S> {
    /// Supply a transferable, non-executable mapping of the frame region only.
    pub fn new(wlan: Wlan<'a, S>, ring: Handle) -> Self {
        Self {
            wlan,
            ring: Some(ring),
            files: OpenTable::new(),
            start: false,
        }
    }

    /// Whether to service data. Continue processing controller events while down.
    pub fn started(&self) -> bool {
        self.start && self.wlan.info().link
    }

    pub(crate) fn open_path(&mut self, path: &str, flags: OpenFlags) -> HandlerResult<Opened> {
        let node = match (path, flags) {
            ("" | "/", OpenFlags::READ) => Node::Root,
            ("info", OpenFlags::READ) => Node::Info,
            ("start", OpenFlags::WRITE) => Node::Start,
            ("ring", OpenFlags::READ) if self.wlan.info().link => {
                return Ok(Opened::attach_with_rights(
                    self.ring.take().ok_or(Errno::EBUSY)?,
                    Rights::READ.union(Rights::WRITE).union(Rights::MAP),
                )?);
            }
            ("ring" | "info" | "start", _) => return Err(Errno::EACCES.into()),
            _ => return Err(Errno::ENOENT.into()),
        };
        Ok(Opened::File(self.files.insert(node, flags)?))
    }
}

impl<S: Supplicant> Handler for WlanScheme<'_, S> {
    fn open_with(
        &mut self,
        path: &str,
        flags: OpenFlags,
        _: u32,
        ctx: &Ctx,
    ) -> HandlerResult<Opened> {
        if !matches!(path, "" | "/") {
            require_exact(ctx.request, "wlan")?;
        }
        self.open_path(path, flags)
    }
    fn read_with(
        &mut self,
        id: u64,
        offset: u64,
        buf: &mut [u8],
        ctx: &Ctx,
    ) -> HandlerResult<usize> {
        if !matches!(self.files.get(id).map(|f| &f.file), Some(Node::Root)) {
            require_exact(ctx.request, "wlan")?;
        }
        self.read(id, offset, buf)
    }
    fn write_with(&mut self, id: u64, offset: u64, buf: &[u8], ctx: &Ctx) -> HandlerResult<usize> {
        require_exact(ctx.request, "wlan")?;
        self.write(id, offset, buf)
    }
    fn read(&mut self, id: u64, _: u64, buf: &mut [u8]) -> HandlerResult<usize> {
        let file = self.files.get_mut(id).ok_or(Errno::EBADF)?;
        let mut bytes = [0; 256];
        let data = match file.file {
            Node::Info => {
                let len = self.wlan.info().encode(&mut bytes).ok_or(Errno::EIO)?;
                &bytes[..len]
            }
            Node::Root => b"info\nring\nstart\n".as_slice(),
            Node::Start => return Err(Errno::EBADF.into()),
        };
        let tail = data.get(file.cursor() as usize..).unwrap_or_default();
        let n = buf.len().min(tail.len());
        buf[..n].copy_from_slice(&tail[..n]);
        file.advance(n)?;
        Ok(n)
    }
    fn write(&mut self, id: u64, _: u64, buf: &[u8]) -> HandlerResult<usize> {
        if !matches!(self.files.get(id).map(|f| &f.file), Some(Node::Start)) {
            return Err(Errno::EBADF.into());
        }
        if buf != b"1" || self.ring.is_some() || !self.wlan.info().link {
            return Err(Errno::EINVAL.into());
        }
        self.start = true;
        Ok(1)
    }
    fn close(&mut self, id: u64) -> HandlerResult<()> {
        self.files.close(id)?;
        Ok(())
    }
}

/// Independent HID console endpoint. It never accepts raw reports
/// or pairing commands from the console consumer; `modes` is write-only
/// terminal state published by `consd`.
impl<B: Bonds> Handler for KeyboardService<B> {
    fn open_with(
        &mut self,
        path: &str,
        flags: OpenFlags,
        _: u32,
        ctx: &Ctx,
    ) -> HandlerResult<Opened> {
        let path = path.strip_prefix('/').unwrap_or(path);
        let node = match path {
            "" => {
                if flags != OpenFlags::READ {
                    return Err(Errno::EACCES.into());
                }
                ConsoleFile::Root
            }
            "console" => {
                if flags != OpenFlags::READ {
                    return Err(Errno::EACCES.into());
                }
                require_exact(ctx.request, "btkbd")?;
                ConsoleFile::Console
            }
            "modes" => {
                if flags != OpenFlags::WRITE {
                    return Err(Errno::EACCES.into());
                }
                require_exact(ctx.request, "btkbd")?;
                ConsoleFile::Modes
            }
            _ => return Err(Errno::ENOENT.into()),
        };
        Ok(Opened::File(self.files.insert(node, flags)?))
    }
    fn read_with(&mut self, id: u64, _: u64, buf: &mut [u8], ctx: &Ctx) -> HandlerResult<usize> {
        require_exact(ctx.request, "btkbd")?;
        if self.files.get(id).map(|open| open.file) != Some(ConsoleFile::Console) {
            return Err(Errno::EBADF.into());
        }
        let n = KeyboardService::read(self, buf);
        if n == 0 && !buf.is_empty() {
            return Err(Errno::EAGAIN.into());
        }
        Ok(n)
    }
    fn write(&mut self, id: u64, _: u64, buf: &[u8]) -> HandlerResult<usize> {
        if self.files.get(id).map(|open| open.file) != Some(ConsoleFile::Modes) {
            return Err(Errno::EBADF.into());
        }
        self.apply_terminal_modes(buf)
            .ok_or_else(|| Errno::EINVAL.into())
    }
    fn write_with(
        &mut self,
        id: u64,
        offset: u64,
        buf: &[u8],
        ctx: &Ctx,
    ) -> HandlerResult<usize> {
        require_exact(ctx.request, "btkbd")?;
        self.write(id, offset, buf)
    }
    fn call_with(
        &mut self,
        id: u64,
        request: &[u8],
        reply: &mut [u8],
        ctx: &Ctx,
    ) -> HandlerResult<raven_scheme::CallReply> {
        require_exact(ctx.request, "btkbd")?;
        let console = self.files.get(id).map(|open| open.file) == Some(ConsoleFile::Console);
        #[cfg(any(target_os = "none", target_os = "ravenbsd"))]
        if console && request == raven_rt::input::INPUT_EVENT {
            return self.readers.subscribe(id, true, reply.len());
        }
        #[cfg(not(any(target_os = "none", target_os = "ravenbsd")))]
        let _ = (console, request, reply);
        Err(Errno::ENOSYS.into())
    }
    fn close(&mut self, id: u64) -> HandlerResult<()> {
        self.files.close(id)?;
        #[cfg(any(target_os = "none", target_os = "ravenbsd"))]
        self.readers.remove(id);
        Ok(())
    }
}
