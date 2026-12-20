// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Run the real persistent logger with a private RAM filesystem.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
mod guest {
    use raven_abi::errno::Errno;
    use raven_proto_fs::{O_CREAT, O_RDONLY, O_WRONLY};
    use raven_proto_svc::Op;
    use raven_rt::{entry, fs, nanosleep, observe};
    use raven_scheme::Client;
    use raven_syslogd::{Destination, MAX_LOG_BYTES};

    entry!(main);

    fn main(args: raven_rt::Args) -> i32 {
        let result = match args.get(0) {
            Some("prepare") => prepare(),
            Some("check") => quiet_follow_has_no_empty_ipc(),
            _ => Err(Errno::EINVAL),
        };
        if let Err(error) = result {
            raven_rt::console_println!("log-follow: failed {:?}: {error:?}", args.get(0));
            return 1;
        }
        0
    }

    fn prepare() -> Result<(), Errno> {
        fs::mkdir("/var/log", 0o755)?;
        let path = Destination::Auth.path();
        fs::open(path, O_WRONLY | O_CREAT)?.close()?;
        fs::truncate(path, MAX_LOG_BYTES)?;
        // klog-test routes DEBUG_WRITE straight into the kernel ring.
        raven_rt::debug_write(b"native-before\n")?;
        fs::open("log:probe", O_WRONLY)?.write(b"user-before\n")?;
        Ok(())
    }

    fn once(bytes: &[u8], marker: &[u8]) -> bool {
        bytes.windows(marker.len()).filter(|s| *s == marker).count() == 1
    }

    fn delivered(destination: Destination, marker: &[u8]) -> Result<(), Errno> {
        for _ in 0..100 {
            if fs::stat(destination.path()).is_ok_and(|s| s.size < MAX_LOG_BYTES)
                && let Ok(data) = fs::read_to_vec(destination.path())
                && once(&data, marker)
            {
                return Ok(());
            }
            nanosleep(10_000_000)?;
        }
        Err(Errno::ETIMEDOUT)
    }

    fn stop_blocked_logger(pid: u32) -> Result<(), Errno> {
        let client = Client::new();
        let handle = client.open("svc:/syslogd", 1)?;
        client.call(handle, &[Op::Stop.as_u8()], &mut [0])?;
        client.close(handle)?;
        for _ in 0..100 {
            if matches!(observe::process(pid), Err(Errno::ESRCH)) {
                return Ok(());
            }
            nanosleep(10_000_000)?;
        }
        Err(Errno::ETIMEDOUT)
    }

    fn quiet_follow_has_no_empty_ipc() -> Result<(), Errno> {
        // The last two sequential service launches are syslogd and this
        // one-shot. logd is the first process after init.
        let pids = observe::pids()?;
        let mut tail = pids.iter().rev();
        let _ = tail.next();
        let logger = *tail.next().ok_or(Errno::ESRCH)?;
        let server = *pids.get(1).ok_or(Errno::ESRCH)?;
        delivered(Destination::Messages, b"user-before")?;
        delivered(Destination::Messages, b"native-before")?;
        let mut first = fs::open("log:", O_RDONLY)?;
        let mut second = fs::open("log:", O_RDONLY)?;
        if first.read_to_vec()? != second.read_to_vec()? || first.read(&mut [0; 1])? != 0 {
            return Err(Errno::EPROTO);
        }
        nanosleep(200_000_000)?;
        let switches = |pid| observe::process(pid).map(|p| p.voluntary_switches);
        let before = (switches(logger)?, switches(server)?);
        nanosleep(750_000_000)?;
        let delta = (switches(logger)? - before.0, switches(server)? - before.1);
        let wait = observe::wait_syscall(logger)?;
        // Do not print while measuring: DEBUG_WRITE itself is a native event.
        let generation = raven_rt::sys::log_wait(0)?;
        raven_rt::debug_write(b"native-after\n")?;
        delivered(Destination::Messages, b"native-after")?;
        // A second follower registers only after the write.
        if raven_rt::sys::log_wait(generation)? == generation {
            return Err(Errno::EPROTO);
        }
        let data = first.read_to_vec()?;
        if !once(&data, b"native-after") || second.read_to_vec()? != data {
            return Err(Errno::EPROTO);
        }
        first.close()?;
        nanosleep(150_000_000)?;
        fs::open("log:probe", O_WRONLY)?.write(b"<32>user-after\n")?;
        delivered(Destination::Auth, b"user-after")?;
        if !once(&second.read_to_vec()?, b"user-after")
            || fs::stat(Destination::Auth.backup())?.size != MAX_LOG_BYTES
        {
            return Err(Errno::EPROTO);
        }
        second.close()?;
        nanosleep(100_000_000)?;
        if observe::wait_syscall(logger)? != Some(raven_abi::syscall::SYSTEM_LOG as u64) {
            raven_rt::console_println!("log-follow: unexpected wait={wait:?} switches={delta:?}");
            return Err(Errno::EBUSY);
        }
        stop_blocked_logger(logger)?;
        raven_rt::console_println!("log-follow: logger={logger} wait={wait:?} switches={delta:?}");
        if delta != (0, 0) || wait != Some(raven_abi::syscall::SYSTEM_LOG as u64) {
            return Err(Errno::EBUSY);
        }
        raven_rt::console_println!("log-follow: quiet, native, scheme, close and rotation passed");
        Ok(())
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
