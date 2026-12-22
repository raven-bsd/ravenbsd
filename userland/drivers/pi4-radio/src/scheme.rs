// SPDX-License-Identifier: BSD-3-Clause
//! Public frame and keyboard endpoints. The service manager must restrict
//! the frame scheme to netd and the keyboard scheme to the input consumer.
use crate::keyboard::{Bonds, KeyboardService};
use crate::wlan::{Supplicant, Wlan};
use raven_abi::{errno::Errno, types::Handle};
use raven_proto_fs::OpenFlags;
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
                return Ok(Opened::Attach(self.ring.take().ok_or(Errno::EBUSY)?));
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
        _: &Ctx,
    ) -> HandlerResult<Opened> {
        self.open_path(path, flags)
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

/// Independent read-only HID console endpoint. It never accepts raw reports
/// or pairing commands from the console consumer.
impl<B: Bonds> Handler for KeyboardService<B> {
    fn open_with(
        &mut self,
        path: &str,
        flags: OpenFlags,
        _: u32,
        _: &Ctx,
    ) -> HandlerResult<Opened> {
        if !usb_hid::accepts_console_path(path) || flags != OpenFlags::READ {
            return Err(Errno::EACCES.into());
        }
        Ok(Opened::File(if path.ends_with("console") { 2 } else { 1 }))
    }
    fn read(&mut self, id: u64, _: u64, buf: &mut [u8]) -> HandlerResult<usize> {
        if id != 2 {
            return Err(Errno::EBADF.into());
        }
        let n = KeyboardService::read(self, buf);
        if n == 0 && !buf.is_empty() {
            return Err(Errno::EAGAIN.into());
        }
        Ok(n)
    }
    fn close(&mut self, _: u64) -> HandlerResult<()> {
        Ok(())
    }
}
