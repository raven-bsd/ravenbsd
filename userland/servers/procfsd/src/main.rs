// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! RavenBSD read-only procfs server (`proc:` scheme, mounted at `/proc`).
//!
//! The server is started by `svcd` from the release profile, registers `proc:` and attaches
//! itself at `/proc`.  It never writes, creates, truncates or answers an ioctl; every kernel
//! fact comes from the read-only process-information syscalls.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
// The kernel seam is the raw `proc_pid_info`/`proc_creation_context` pair; every use is wrapped
// once and carries a SAFETY argument, exactly like the `ps` tool.
#![allow(unsafe_code)]
#![forbid(unsafe_op_in_unsafe_fn)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use procfsd::{Kernel, ProcFs};
    use raven_abi::errno::Errno;
    use raven_abi::types::Handle;
    use raven_abi::types::creation;
    use raven_proto_fs::{OpenFlags, Stat};
    use raven_proto_procfs::{PID_INFO_WORDS, PidInfo, creation_context_pid};
    use raven_rt::entry;
    use raven_scheme::{CallReply, Ctx, Handler, HandlerResult, Opened, Server};

    entry!(main);

    /// Raw `proc_pid_info(pid, out, count)` (P2a).
    const PROC_PID_INFO: usize = 0x3A;
    /// Raw `proc_creation_context(request, mode, out, len)` (S731).
    const PROC_CREATION_CONTEXT: usize = 0x83;

    struct KernelSource;

    impl Kernel for KernelSource {
        fn request_pid(&self, request: Handle) -> Result<u32, Errno> {
            let mut record = [0u8; creation::SIZE];
            // SAFETY: `record` is a live 120-byte array; the kernel validates the request handle
            // and the length against `creation::SIZE` before copying exactly that many bytes.
            let raw = unsafe {
                raven_rt::sys::syscall4(
                    PROC_CREATION_CONTEXT,
                    request.0 as usize,
                    0,
                    record.as_mut_ptr() as usize,
                    creation::SIZE,
                )
            };
            Errno::from_ret(raw)?;
            creation_context_pid(&record).ok_or(Errno::ESRCH)
        }

        fn pid_info(&self, pid: u32) -> Result<PidInfo, Errno> {
            let mut words = [0u64; PID_INFO_WORDS];
            // SAFETY: `words` is a live 41-word array; the kernel validates the pid and writes at
            // most `words.len()` little-endian words into it.
            let raw = unsafe {
                raven_rt::sys::syscall3(
                    PROC_PID_INFO,
                    pid as usize,
                    words.as_mut_ptr() as usize,
                    words.len(),
                )
            };
            Errno::from_ret(raw)?;
            Ok(PidInfo::decode(&words))
        }
    }

    struct ProcHandler {
        fs: ProcFs<KernelSource>,
    }

    impl Handler for ProcHandler {
        fn open_with(
            &mut self,
            path: &str,
            flags: OpenFlags,
            _mode: u32,
            ctx: &Ctx,
        ) -> HandlerResult<Opened> {
            match self.fs.open(path, flags, ctx.request) {
                Ok(file) => {
                    raven_rt::println!("procfsd: open {path:?} ok file={file}");
                    Ok(Opened::File(file))
                }
                Err(error) => {
                    raven_rt::println!("procfsd: open {path:?} err={}", error.description());
                    Err(error.into())
                }
            }
        }

        fn read(&mut self, file: u64, _offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
            Ok(self.fs.read(file, buffer)?)
        }

        fn pread(&mut self, file: u64, offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
            Ok(self.fs.pread(file, offset, buffer)?)
        }

        fn seek(&mut self, file: u64, offset: i64, whence: u32) -> HandlerResult<u64> {
            Ok(self.fs.seek(file, offset, whence)?)
        }

        fn close(&mut self, file: u64) -> HandlerResult<()> {
            Ok(self.fs.close(file)?)
        }

        fn fstat(&mut self, file: u64) -> HandlerResult<Stat> {
            Ok(self.fs.fstat(file)?)
        }

        fn call_with(
            &mut self,
            file: u64,
            request: &[u8],
            response: &mut [u8],
            ctx: &Ctx,
        ) -> HandlerResult<CallReply> {
            match self.fs.call(file, request, response, ctx.request) {
                Ok(written) => Ok(CallReply::new(written)),
                Err(error) => {
                    raven_rt::println!("procfsd: call file={file} err={}", error.description());
                    Err(error.into())
                }
            }
        }
    }

    fn main(_args: raven_rt::Args) -> i32 {
        let mut server = match Server::register("proc") {
            Ok(server) => server,
            Err(error) => {
                raven_rt::eprintln!("procfsd: register: {}", error.description());
                return 1;
            }
        };
        match raven_rt::fs::mount("/proc", "proc:") {
            Ok(()) => {}
            // A restart after a crash re-registers the scheme but the mount is still attached.
            Err(Errno::EEXIST) => {}
            Err(error) => {
                raven_rt::eprintln!("procfsd: mount /proc: {}", error.description());
                return 1;
            }
        }
        log_started();
        raven_rt::println!("procfsd: mounted /proc");
        let mut handler = ProcHandler {
            fs: ProcFs::new(KernelSource),
        };
        server.run(&mut handler);
    }

    fn log_started() {
        let client = raven_scheme::Client::new();
        if let Ok(handle) = client.open("log:procfsd", 2) {
            let _ = client.write(handle, 0, b"started\n");
            let _ = client.close(handle);
        }
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
