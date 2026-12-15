// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! RavenBSD `rand:` kernel-backed random device server.
//!
//! A read is filled by the kernel `GETRANDOM` syscall. The server holds no userspace generator
//! and never falls back to a clock, stack address or PRNG.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use raven_abi::errno::Errno;
    use raven_proto_fs::{S_IFCHR, Stat};
    use raven_randd::{KernelRandom, Source};
    use raven_rt::entry;
    use raven_scheme::{Ctx, Handler, HandlerError, HandlerResult, Opened, Server};

    entry!(main);

    struct RandHandler {
        source: Source<KernelRandom>,
    }

    impl Handler for RandHandler {
        fn open(
            &mut self,
            _path: &str,
            _flags: u32,
            _mode: u32,
            _ctx: &Ctx,
        ) -> HandlerResult<Opened> {
            // `/dev/urandom` is a character device: the create/close-on-exec bits are not a
            // reason to refuse the open. Rust std opens it O_RDONLY and expects the stream.
            Ok(Opened::File(0))
        }

        fn read(&mut self, _file: u64, _offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
            self.source.fill(buffer).map_err(HandlerError::from)
        }

        fn write(&mut self, _file: u64, _offset: u64, _buffer: &[u8]) -> HandlerResult<usize> {
            // `rand:` is a kernel-backed stream; mixing caller bytes would reintroduce a
            // userspace self-feed. Reject writes instead of silently accepting them.
            Err(HandlerError::from(Errno::EINVAL))
        }

        fn close(&mut self, _file: u64) -> HandlerResult<()> {
            Ok(())
        }

        fn fstat(&mut self, _file: u64) -> HandlerResult<Stat> {
            Ok(Stat {
                mode: S_IFCHR | 0o666,
                nlink: 1,
                ..Stat::default()
            })
        }
    }

    fn main(_args: raven_rt::Args) -> i32 {
        let mut server = match Server::register("rand") {
            Ok(server) => server,
            Err(error) => {
                raven_rt::console_eprintln!("randd: {}", error.description());
                return 1;
            }
        };
        let mut handler = RandHandler {
            source: Source::new(KernelRandom),
        };
        log_started("randd");
        server.run(&mut handler);
    }

    fn log_started(name: &str) {
        let client = raven_scheme::Client::new();
        let path = alloc::format!("log:{name}");
        if let Ok(handle) = client.open(&path, 2) {
            let _ = client.write(handle, 0, b"started\n");
            let _ = client.close(handle);
        }
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
