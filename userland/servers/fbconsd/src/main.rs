// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! RavenBSD userspace framebuffer console server (`fb:` scheme).
//!
//! `fb:console` is the display sink for `consd`. The provider owns a bounded VT100 text model
//! and emits the plain console stream through `raven_rt::debug_write`; on the Pi 4 that is the
//! HDMI1 `DEBUG_WRITE` framebuffer handoff, which paints the text console and still writes the
//! UART. The provider is an optional service: a missing or failed `fb:` scheme leaves `consd` on
//! its UART sink, and the kernel mirror keeps the same login on HDMI.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use alloc::collections::BTreeMap;
    use alloc::vec::Vec;

    use raven_abi::errno::Errno;
    use raven_fbconsd::TextScreen;
    use raven_proto_fs::{S_IFCHR, Stat};
    use raven_rt::entry;
    use raven_rt::sync::Mutex;
    use raven_scheme::{Ctx, Handler, HandlerError, HandlerResult, Opened, Server};

    entry!(main);

    /// Console path accepted by `OPEN`; the scheme root is the readiness probe.
    const CONSOLE_PATH: &str = "console";
    /// `DEBUG_WRITE` accepts at most 4 KiB per call.
    const DEBUG_WRITE_CHUNK: usize = 4096;

    const OPEN_READ: u32 = 1;
    const OPEN_WRITE: u32 = 2;

    static SCREEN: Mutex<TextScreen> = Mutex::new(TextScreen::new());

    struct OpenFile {
        readable: bool,
        writable: bool,
    }

    struct FbHandler {
        files: BTreeMap<u64, OpenFile>,
        next: u64,
    }

    impl FbHandler {
        fn new() -> Self {
            Self {
                files: BTreeMap::new(),
                next: 1,
            }
        }

        fn file(&self, file: u64) -> Result<&OpenFile, Errno> {
            self.files.get(&file).ok_or(Errno::EBADF)
        }
    }

    impl Handler for FbHandler {
        fn open(
            &mut self,
            path: &str,
            flags: u32,
            _mode: u32,
            _ctx: &Ctx,
        ) -> HandlerResult<Opened> {
            let path = path.strip_prefix('/').unwrap_or(path);
            if !path.is_empty() && path != CONSOLE_PATH {
                return Err(Errno::ENOENT.into());
            }
            let readable = flags & OPEN_READ != 0;
            let writable = flags & OPEN_WRITE != 0;
            if !readable && !writable {
                return Err(Errno::EACCES.into());
            }
            let file = self.next;
            self.next = self.next.wrapping_add(1);
            self.files.insert(file, OpenFile { readable, writable });
            Ok(Opened::File(file))
        }

        fn read(&mut self, file: u64, _offset: u64, _buffer: &mut [u8]) -> HandlerResult<usize> {
            self.file(file)?;
            // The display sink is write-only; the readiness probe only opens the root.
            Err(Errno::EACCES.into())
        }

        fn write(&mut self, file: u64, _offset: u64, buffer: &[u8]) -> HandlerResult<usize> {
            if !self.file(file)?.writable {
                return Err(Errno::EACCES.into());
            }
            let mut emit = Vec::with_capacity(buffer.len());
            SCREEN.lock().apply(buffer, &mut emit);
            for chunk in emit.chunks(DEBUG_WRITE_CHUNK) {
                if raven_rt::debug_write(chunk).is_err() {
                    return Err(Errno::EIO.into());
                }
            }
            Ok(buffer.len())
        }

        fn close(&mut self, file: u64) -> HandlerResult<()> {
            self.files
                .remove(&file)
                .map(|_| ())
                .ok_or(Errno::EBADF.into())
        }

        fn dup(&mut self, file: u64) -> HandlerResult<u64> {
            let (readable, writable) = {
                let open = self.file(file)?;
                (open.readable, open.writable)
            };
            let duplicate = self.next;
            self.next = self.next.wrapping_add(1);
            self.files
                .insert(duplicate, OpenFile { readable, writable });
            Ok(duplicate)
        }

        fn call(
            &mut self,
            file: u64,
            _request: &[u8],
            _response: &mut [u8],
        ) -> HandlerResult<usize> {
            self.file(file)?;
            Err(HandlerError::from(Errno::ENOSYS))
        }

        fn fstat(&mut self, file: u64) -> HandlerResult<Stat> {
            self.file(file)?;
            Ok(Stat {
                ino: file,
                mode: S_IFCHR | 0o620,
                nlink: 1,
                ..Stat::default()
            })
        }
    }

    fn main(_args: raven_rt::Args) -> i32 {
        let mut server = match Server::register("fb") {
            Ok(server) => server,
            Err(error) => {
                raven_rt::console_eprintln!("fbconsd: {}", error.description());
                return 1;
            }
        };
        raven_rt::console_println!("fbconsd: fb console ready");
        let mut handler = FbHandler::new();
        loop {
            let Some(packet) = server.poll(None) else {
                continue;
            };
            let _ = server.dispatch(packet, &mut handler);
        }
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
