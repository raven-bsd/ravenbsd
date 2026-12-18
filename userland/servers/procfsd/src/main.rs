// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! RavenBSD read-only procfs server (`proc:` scheme, mounted at `/proc`).
//!
//! The server is started by `svcd` from the bootstrap plan, registers `proc:` and serves it;
//! the boot mount table attaches `proc:` at `/proc` before `vfsd` snapshots its scheme
//! namespace.  It never writes, creates, truncates or answers an ioctl; every kernel fact comes
//! from the read-only process-information syscalls.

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
    use alloc::vec::Vec;
    use procfsd::{Kernel, ProcFs};
    use raven_abi::errno::Errno;
    use raven_abi::types::Handle;
    use raven_abi::types::creation;
    use raven_proto_fs::{OpenFlags, Stat};
    use raven_proto_net::{IfaceRequest, IfaceResponse};
    use raven_proto_procfs::{InterfaceStats, PID_INFO_WORDS, PidInfo, creation_context_pid};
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

        fn pids(&self) -> Result<Vec<u32>, Errno> {
            raven_rt::observe::pids()
        }

        fn process_stats(&self, pid: u32) -> Result<raven_abi::observe::ProcessStats, Errno> {
            raven_rt::observe::process(pid)
        }

        fn system_stats(&self) -> Result<raven_abi::observe::SystemStats, Errno> {
            raven_rt::observe::system()
        }

        fn cpu_stats(&self) -> Result<Vec<raven_abi::observe::CpuStats>, Errno> {
            raven_rt::observe::cpus()
        }

        fn io_stats(&self, pid: u32) -> Result<raven_abi::observe::IoStats, Errno> {
            raven_rt::observe::io(pid)
        }

        fn interfaces(&self) -> Result<Vec<InterfaceStats>, Errno> {
            let client = raven_scheme::Client::new();
            let control = client.open("net:", 3)?;
            let result = read_interfaces(&client, control);
            let _ = client.close(control);
            result
        }
    }

    fn read_interfaces(
        client: &raven_scheme::Client,
        control: Handle,
    ) -> Result<Vec<InterfaceStats>, Errno> {
        let mut request = [0; 64];
        let mut response = [0; 4096];
        let len = IfaceRequest::List
            .encode(&mut request)
            .map_err(|_| Errno::EPROTO)?;
        let read = client.call(control, &request[..len], &mut response)?;
        let interfaces =
            IfaceResponse::decode_interface_list(response.get(..read).ok_or(Errno::EPROTO)?)
                .map_err(|_| Errno::EPROTO)?;
        let mut counters = Vec::new();
        for interface in interfaces {
            let len = (IfaceRequest::Counters {
                name: interface.name,
            })
            .encode(&mut request)
            .map_err(|_| Errno::EPROTO)?;
            let read = client.call(control, &request[..len], &mut response)?;
            let reply = IfaceResponse::decode(response.get(..read).ok_or(Errno::EPROTO)?)
                .map_err(|_| Errno::EPROTO)?;
            let stats = match reply {
                IfaceResponse::Counters(stats) => stats,
                IfaceResponse::Err(Errno::EOPNOTSUPP | Errno::ENODEV) => continue,
                IfaceResponse::Err(error) => return Err(error),
                _ => return Err(Errno::EPROTO),
            };
            counters.push(InterfaceStats {
                name: alloc::string::String::from(interface.name.as_str()),
                rx_bytes: stats.rx_bytes,
                rx_packets: stats.rx_packets,
                rx_errors: stats.rx_errors,
                rx_drops: stats.rx_drops,
                tx_bytes: stats.tx_bytes,
                tx_packets: stats.tx_packets,
                tx_errors: stats.tx_errors,
                tx_drops: stats.tx_drops,
            });
        }
        Ok(counters)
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
            let file = self.fs.open(path, flags, ctx.request)?;
            Ok(Opened::File(file))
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
            let written = self.fs.call(file, request, response, ctx.request)?;
            Ok(CallReply::new(written))
        }
    }

    fn main(_args: raven_rt::Args) -> i32 {
        let mut server = match Server::register("proc") {
            Ok(server) => server,
            Err(error) => {
                raven_rt::console_eprintln!("procfsd: register: {}", error.description());
                return 1;
            }
        };
        // The mount is owned by the boot table: `vfsd` attaches `proc:` at `/proc` before it
        // snapshots the scheme namespace. A self-mount here would need the `file:` scheme,
        // which is not visible before `vfsd` starts.
        log_started();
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
