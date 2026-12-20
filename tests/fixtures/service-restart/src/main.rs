// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S70 service restart fixture.
//!
//! `worker` registers the `rst:` scheme and answers reads with `r` bytes. `client` reads the
//! service generation, restarts the worker through `svc:`, observes the dead-handle error, then
//! reopens the scheme through the bounded reconnect helper and verifies the generation advanced.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use alloc::format;
    use alloc::string::{String, ToString};

    use raven_abi::errno::Errno;
    use raven_abi::types::Handle;
    use raven_proto_svc::Op;
    use raven_rt::entry;
    use raven_scheme::service::{reopen, service_generation, service_running};
    use raven_scheme::{Client, Ctx, Handler, HandlerResult, Opened, Server};

    entry!(main);

    const READ: u32 = 1;
    const POLLS: usize = 500;
    const POLL_NS: u64 = 10_000_000;

    struct RstScheme;

    impl Handler for RstScheme {
        fn open(
            &mut self,
            _path: &str,
            _flags: u32,
            _mode: u32,
            _ctx: &Ctx,
        ) -> HandlerResult<Opened> {
            Ok(Opened::File(1))
        }

        fn read(&mut self, _file: u64, _offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
            for byte in buffer.iter_mut() {
                *byte = b'r';
            }
            Ok(buffer.len())
        }

        fn close(&mut self, _file: u64) -> HandlerResult<()> {
            Ok(())
        }
    }

    fn main(args: raven_rt::Args) -> i32 {
        match args.get(0) {
            Some("early") => 23,
            Some("worker") => worker(),
            Some("client") => match client() {
                Ok(()) => {
                    raven_rt::println!("service-restart: ok");
                    0
                }
                Err(message) => {
                    raven_rt::eprintln!("service-restart: {message}");
                    1
                }
            },
            _ => {
                raven_rt::eprintln!("service-restart: expected early, worker or client");
                2
            }
        }
    }

    fn worker() -> i32 {
        let Ok(mut server) = Server::register("rst") else {
            return 1;
        };
        let mut handler = RstScheme;
        server.run(&mut handler)
    }

    fn client() -> Result<(), String> {
        let client = Client::new();
        // Even a visible name cannot be made permanent by a confined service.
        if raven_scheme::namespace::allow_exact(Handle::SELF_PROC, "rst") != Err(Errno::EPERM) {
            return Err("confined service could grant an exact name".to_string());
        }
        let generation0 = service_generation(&client, "rst")
            .map_err(|error| format!("gen: {}", error.description()))?;
        raven_rt::println!("service-restart: gen0={generation0}");

        let stale = open(&client, "rst:")?;
        let mut buffer = [0u8; 8];
        let read = client
            .read(stale, 0, &mut buffer)
            .map_err(|error| format!("initial read: {}", error.description()))?;
        if read == 0 {
            return Err("initial read returned EOF".to_string());
        }

        restart(&client)?;
        let generation1 = wait_running(&client, generation0)?;

        match client.read(stale, 0, &mut buffer) {
            Err(error) => {
                raven_rt::println!("service-restart: stale:{}", error.0);
            }
            Ok(_) => return Err("stale handle read unexpectedly succeeded".to_string()),
        }
        let _ = client.close(stale);

        let reopened = reopen(&client, "rst:", "rst", generation0, &|nanos| {
            let _ = raven_rt::nanosleep(nanos);
        })
        .map_err(|error| format!("reopen: {}", error.description()))?;
        let mut fresh = [0u8; 8];
        let read = client
            .read(reopened, 0, &mut fresh)
            .map_err(|error| format!("reopen read: {}", error.description()))?;
        let _ = client.close(reopened);
        if read == 0 {
            return Err("reopen read returned EOF".to_string());
        }
        if generation1 != generation0 + 1 {
            return Err("expected exactly one restart".to_string());
        }
        raven_rt::println!("service-restart: reopened");
        raven_rt::println!("service-restart: gen1={generation1}");

        let init_stats = || {
            raven_rt::observe::process(1)
                .map_err(|error| format!("observe init: {}", error.description()))
        };
        let idle_start = init_stats()?;
        let _ = raven_rt::nanosleep(650_000_000);
        let idle_end = init_stats()?;
        let switches = idle_end
            .voluntary_switches
            .saturating_sub(idle_start.voluntary_switches);
        raven_rt::println!("service-restart: init-idle-switches={switches}");
        if switches > 10 {
            return Err("init kept polling while no service state changed".to_string());
        }
        #[cfg(target_arch = "aarch64")]
        {
            raven_rt::println!(
                "service-restart: init-threads={} vm-kib={}",
                idle_end.threads,
                idle_end.virtual_bytes / 1024
            );
            idle_syscalls().map_err(|e| format!("idle trace: {e:?}"))?;
            // Supervisor, svc, orphan reaper, scheme worker and client worker.
            if idle_end.threads != 5 {
                return Err("unexpected resident readiness helper".to_string());
            }
            contended_lock().map_err(|e| format!("mutex handoff: {e:?}"))?;
        }

        let before = idle_end.virtual_bytes;
        let mut generation = generation1;
        // Each cycle retires a 96 KiB worker.
        // Bound cumulative growth while allowing allocator/page-accounting noise.
        for _ in 0..24 {
            restart(&client)?;
            let next = wait_running(&client, generation)?;
            if next != generation + 1 {
                return Err("unexpected restart count".to_string());
            }
            generation = next;
            #[cfg(target_arch = "aarch64")]
            worker_exit_after_last_signal_is_reaped(idle_end.threads)?;
        }
        #[cfg(target_arch = "aarch64")]
        raven_rt::println!("service-restart: late workers reaped=24");
        let growth = init_stats()?.virtual_bytes.saturating_sub(before);
        raven_rt::println!("service-restart: init-growth-kib={}", growth / 1024);
        if growth > 512 * 1024 {
            return Err("init retained old service thread stacks".to_string());
        }
        Ok(())
    }

    #[cfg(target_arch = "aarch64")]
    fn idle_syscalls() -> Result<(), Errno> {
        use raven_abi::syscall::Syscall;
        use raven_dtrace_user::Consumer;
        use raven_dtrace_user::abi::{Record, SYSCALL_ENTRY_ID, Target};
        use raven_dtrace_user::sys::SyscallKernel;

        let trace = Consumer::new(SyscallKernel);
        trace.clear()?;
        trace.set_target(Target::new(1, 0))?;
        trace.enable(SYSCALL_ENTRY_ID)?;
        let slept = raven_rt::nanosleep(800_000_000);
        trace.disable(SYSCALL_ENTRY_ID)?;
        trace.set_target(Target::NONE)?;
        slept?;
        let mut records = [Record::default(); 32];
        let mut waits = 0;
        let mut wakes = 0;
        let mut clocks = 0;
        loop {
            let count = trace.read(&mut records)?;
            if count == 0 {
                break;
            }
            for record in records.iter().take(count) {
                if record.syscall == Syscall::FUTEX as u32 {
                    if record.arg1 == 0 {
                        waits += 1;
                    } else if record.arg1 == 1 {
                        wakes += 1;
                    }
                } else if record.syscall == Syscall::CLOCK_GET as u32 {
                    clocks += 1;
                }
            }
        }
        raven_rt::println!("service-restart: idle waits={waits} wakes={wakes} clocks={clocks}");
        if !(2..=4).contains(&waits) || wakes != 0 || clocks != 0 {
            return Err(Errno::EINVAL);
        }
        Ok(())
    }

    #[cfg(target_arch = "aarch64")]
    fn contended_lock() -> Result<(), Errno> {
        use core::sync::atomic::{AtomicU32, Ordering};
        static READY: AtomicU32 = AtomicU32::new(0);
        static LOCK: raven_rt::sync::Mutex<u32> = raven_rt::sync::Mutex::new(0);
        fn worker(_: usize) {
            READY.fetch_add(1, Ordering::Release);
            *LOCK.lock() += 1;
        }
        let guard = LOCK.lock();
        let mut workers = alloc::vec::Vec::new();
        for _ in 0..4 {
            workers.push(raven_rt::thread::spawn(worker, 0, 16 * 1024)?);
        }
        while READY.load(Ordering::Acquire) != 4 {
            raven_rt::nanosleep(1_000_000)?;
        }
        drop(guard);
        for worker in workers {
            worker.join()?;
        }
        if *LOCK.lock() != 4 {
            return Err(Errno::EINVAL);
        }
        raven_rt::println!("service-restart: mutex handoffs=4");
        Ok(())
    }

    #[cfg(target_arch = "aarch64")]
    fn worker_exit_after_last_signal_is_reaped(steady: u64) -> Result<(), String> {
        let stats = || raven_rt::observe::process(1).map_err(|e| format!("observe init: {e:?}"));
        let retiring = stats()?;
        if retiring.threads != steady + 1 {
            return Err(format!(
                "late worker missing: {} vs {steady}",
                retiring.threads
            ));
        }
        // OBSERVE and the sleep do not involve svc:. The only wake after
        // the worker returns must come from the supervisor's bounded wait.
        raven_rt::nanosleep(500_000_000).map_err(|e| format!("sleep: {e:?}"))?;
        let after = stats()?;
        if after.threads != steady
            || retiring.virtual_bytes.saturating_sub(after.virtual_bytes) < 96 * 1024
        {
            return Err(format!(
                "late worker collection deadline: threads={} vm={} -> {}",
                after.threads, retiring.virtual_bytes, after.virtual_bytes
            ));
        }
        for pid in raven_rt::observe::pids().map_err(|e| format!("pids: {e:?}"))? {
            let process =
                raven_rt::observe::process(pid).map_err(|e| format!("pid {pid}: {e:?}"))?;
            if process.state == u64::from(b'Z') {
                return Err(format!("zombie pid {pid}"));
            }
        }
        Ok(())
    }

    fn restart(client: &Client) -> Result<(), String> {
        let handle = open(client, "svc:/rst")?;
        let mut response = [0u8; 1];
        let result = client
            .call(handle, &[Op::Restart.as_u8()], &mut response)
            .map(|_| ())
            .map_err(|error| format!("restart: {}", error.description()));
        let _ = client.close(handle);
        result
    }

    fn wait_running(client: &Client, previous: u64) -> Result<u64, String> {
        for _ in 0..POLLS {
            let generation = service_generation(client, "rst")
                .map_err(|error| format!("gen: {}", error.description()))?;
            let running = service_running(client, "rst")
                .map_err(|error| format!("state: {}", error.description()))?;
            if running && generation != previous {
                return Ok(generation);
            }
            let _ = raven_rt::nanosleep(POLL_NS);
        }
        Err("worker did not come back".to_string())
    }

    fn open(client: &Client, path: &str) -> Result<Handle, String> {
        client
            .open(path, READ)
            .map_err(|error: Errno| format!("open {path}: {}", error.description()))
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
