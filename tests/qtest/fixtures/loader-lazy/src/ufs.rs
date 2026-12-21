// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{DSO_PATH, MAIN_PATH};
use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_rt::spawn::{
    RtSys, SpawnFd, SpawnOptions, pid_for_handle, spawn_file_image_with_fdmap_cwd,
};
use raven_rt::{observe, pipe, println, sys};

struct Child {
    process: Handle,
    gate: Handle,
    text: u64,
}

fn launch(label: &str, tag: &str) -> Result<Child, Errno> {
    let (reader, gate) = pipe::pipe()?;
    let (ready, writer) = pipe::pipe()?;
    let fd = |fd, handle: Handle| SpawnFd {
        fd,
        handle: handle.0,
        status: fd as u32,
        kind: 4,
        event: 0,
    };
    let fds = [fd(0, reader), fd(1, writer)];
    let options = SpawnOptions {
        args: &[MAIN_PATH, tag],
        env: &["LD_DEBUG=files"],
    };
    let before = observe::system()?.uptime_ns;
    let process =
        spawn_file_image_with_fdmap_cwd(MAIN_PATH, &options, b"/", &fds, true, &mut RtSys)
            .map_err(|error| {
                println!("vf01: fail spawn {error:?}");
                Errno::ENOEXEC
            })?;
    sys::handle_close(reader)?;
    sys::handle_close(writer)?;
    #[cfg(not(feature = "crypto"))]
    let mut address = [0; 8];
    #[cfg(feature = "crypto")]
    let mut address = [0; 16];
    if sys::read(ready, &mut address)? != address.len() {
        return Err(Errno::EIO);
    }
    sys::handle_close(ready)?;
    let after = observe::system()?.uptime_ns;
    let pid = pid_for_handle(process.0)? as u32;
    let io = observe::io(pid)?;
    let stats = observe::process(pid)?;
    let text = u64::from_le_bytes(address[..8].try_into().map_err(|_| Errno::EIO)?);
    println!(
        "vf01: {label} pid={pid} text={text:#x} read_bytes={} minor={} major={} rss={} ns={}",
        io.read_bytes,
        stats.minor_faults,
        stats.major_faults,
        stats.resident_bytes,
        after - before,
    );
    #[cfg(feature = "crypto")]
    {
        let crypto = u64::from_le_bytes(address[8..].try_into().map_err(|_| Errno::EIO)?);
        println!("vf01: {label} crypto={crypto:#x}");
    }
    if io.read_bytes >= 512 * 1024 {
        return Err(Errno::EFBIG);
    }
    Ok(Child {
        process,
        gate,
        text,
    })
}

fn release(child: Child) -> Result<(), Errno> {
    if sys::write(child.gate, b"y")? != 1 || sys::proc_wait(child.process)? != 0 {
        return Err(Errno::EIO);
    }
    sys::handle_close(child.gate)?;
    sys::handle_close(child.process)
}

pub(super) fn exercise() -> Result<(), Errno> {
    let initial = launch("first", "a")?;
    let overlap = launch("overlap", "b")?;
    if initial.text == overlap.text {
        return Err(Errno::EEXIST);
    }
    release(initial)?;
    release(overlap)?;
    release(launch("reopen", "c")?)?;
    raven_rt::fs::open(DSO_PATH, raven_proto_fs::O_WRONLY)?.close()?;
    println!("vf01: UFS overlap, reopen and writer readmission ok");
    Ok(())
}
