// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! RavenBSD `log:` system log server.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(any(target_os = "none", test))]
extern crate alloc;

#[cfg(any(target_os = "none", test))]
mod native;

#[cfg(target_os = "none")]
mod program {
    use alloc::collections::BTreeMap;
    use alloc::string::{String, ToString};

    use raven_abi::errno::Errno;
    use raven_logd::Ring;
    use raven_proto_fs::{S_IFREG, Stat};
    use raven_rt::entry;
    use raven_scheme::{Ctx, Handler, HandlerResult, Opened, Server};

    entry!(main);

    /// S11 `Opcode::Open` wire value.
    const OPEN_OPCODE: u16 = 1;
    const OPEN_READ: u32 = 1;
    const OPEN_WRITE: u32 = 2;
    const OPEN_CREATE: u32 = 4;

    struct OpenFile {
        name: String,
        readable: bool,
        writable: bool,
        cursor: u64,
    }

    struct LogHandler {
        ring: Ring,
        files: BTreeMap<u64, OpenFile>,
        pending: Option<(u64, String)>,
        console: bool,
        native_cursor: u64,
        dropped: u64,
    }

    impl LogHandler {
        fn ingest_native(&mut self) -> Result<(), Errno> {
            let mut target = None;
            // Snapshot-bound drain: writers cannot keep a log: read busy indefinitely.
            loop {
                let mut data = [0u8; 4096];
                let mut info = raven_abi::types::klog::KlogInfo::default();
                let len = raven_rt::sys::log_read(self.native_cursor, &mut data, &mut info)?;
                let target = *target.get_or_insert(info.last_cursor);
                if info.dropped != self.dropped {
                    let line = alloc::format!("logd: native records dropped={}\n", info.dropped);
                    self.ring.push(line.as_bytes());
                    self.dropped = info.dropped;
                }
                crate::native::ingest(&mut self.ring, data.get(..len).ok_or(Errno::EPROTO)?)?;
                self.native_cursor = info.next_cursor;
                if len == 0 || info.next_cursor >= target {
                    return Ok(());
                }
            }
        }
    }

    impl Handler for LogHandler {
        fn open(
            &mut self,
            path: &str,
            flags: u32,
            _mode: u32,
            _ctx: &Ctx,
        ) -> HandlerResult<Opened> {
            let Some((file_id, expected)) = self.pending.take() else {
                return Err(Errno::EINVAL.into());
            };
            if expected != path || flags & OPEN_CREATE != 0 {
                return Err(Errno::EINVAL.into());
            }
            let readable = flags & OPEN_READ != 0;
            let writable = flags & OPEN_WRITE != 0;
            if !readable && !writable {
                return Err(Errno::EACCES.into());
            }
            let name = path.strip_prefix('/').unwrap_or(path);
            if name.contains('/') {
                return Err(Errno::EINVAL.into());
            }
            let name = if name.is_empty() { "log" } else { name }.to_string();
            self.files.insert(
                file_id,
                OpenFile {
                    name,
                    readable,
                    writable,
                    cursor: 0,
                },
            );
            Ok(Opened::File(file_id))
        }

        fn read(&mut self, file: u64, _offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
            self.ingest_native()?;
            let Some(open) = self.files.get_mut(&file) else {
                return Err(Errno::EBADF.into());
            };
            if !open.readable {
                return Err(Errno::EACCES.into());
            }
            let (length, cursor) = self.ring.read(open.cursor, buffer);
            open.cursor = cursor;
            Ok(length)
        }

        fn write(&mut self, file: u64, _offset: u64, buffer: &[u8]) -> HandlerResult<usize> {
            let name = {
                let open = self.files.get(&file).ok_or(Errno::EBADF)?;
                if !open.writable {
                    return Err(Errno::EACCES.into());
                }
                open.name.clone()
            };
            // The retained native header supplies the boot-relative timestamp. Do not put
            // another clock/name prefix in the component column of the boot presentation.
            let mut record = alloc::format!("{name}: ").into_bytes();
            record.extend_from_slice(buffer);
            for chunk in record.chunks(raven_abi::types::klog::MAX_BODY) {
                raven_rt::sys::log_write(chunk)?;
            }
            if self.console {
                let _ = raven_rt::debug_write(&record);
            }
            Ok(buffer.len())
        }

        fn close(&mut self, file: u64) -> HandlerResult<()> {
            self.files.remove(&file).map(|_| ()).ok_or(Errno::EBADF)?;
            Ok(())
        }

        fn fstat(&mut self, file: u64) -> HandlerResult<Stat> {
            self.files.get(&file).ok_or(Errno::EBADF)?;
            Ok(Stat {
                ino: file.wrapping_add(1),
                mode: S_IFREG | 0o644,
                nlink: 1,
                ..Stat::default()
            })
        }
    }

    fn main(args: raven_rt::Args) -> i32 {
        let console = args.iter().skip(1).any(|argument| argument == "console=1");
        let mut server = match Server::register("log") {
            Ok(server) => server,
            Err(error) => {
                raven_rt::console_eprintln!("logd: {}", error.description());
                return 1;
            }
        };
        let mut handler = LogHandler {
            ring: Ring::new(),
            files: BTreeMap::new(),
            pending: None,
            console,
            native_cursor: 0,
            dropped: 0,
        };
        loop {
            let Some(packet) = server.poll(None) else {
                continue;
            };
            if packet.packet.opcode == OPEN_OPCODE
                && let Ok(path) = core::str::from_utf8(packet.packet.path_bytes())
            {
                handler.pending = Some((packet.packet.file_id, path.to_string()));
            }
            let _ = server.dispatch(packet, &mut handler);
        }
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
