// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! P4-EXEC-VM: use the real UFS provider and a fresh open for each launch.
#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(not(target_os = "none"))]
fn main() {}

#[cfg(target_os = "none")]
mod guest {
    use raven_abi::errno::Errno;
    use raven_abi::types::{Handle, map};
    use raven_proto_fs::{
        Call, CallRequest, CallResponse, FILE_MAP_LEN, FileMapRequest, O_RDWR, O_TRUNC, OpenFlags,
        PROT_EXEC, PROT_READ, PROT_WRITE,
    };
    use raven_rt::{entry, fs, observe, pipe, println, sys};
    use raven_scheme::Client;
    use raven_spawn::{
        RtSys, SpawnFd, SpawnOptions, pid_for_handle, spawn_file_image_with_fdmap_cwd,
        spawn_managed_file,
    };

    entry!(main);
    const PATH: &str = "file:/ufs/exec-vm";
    const IMAGE: &[u8] = include_bytes!(env!("EXEC_VM_CHILD"));
    const PIE: &[u8] = include_bytes!(env!("EXEC_VM_PIE"));

    fn main(_: raven_rt::Args) -> i32 {
        match run() {
            Ok(()) => 0,
            Err(error) => {
                println!("exec-vm: failed {}", error.description());
                1
            }
        }
    }

    struct Child {
        location: usize,
        process: Handle,
        gate: Handle,
        bytes: u64,
        rss: u64,
    }

    fn launch(label: &str, pid: u32, managed: bool) -> Result<Child, Errno> {
        let (reader, gate) = pipe::pipe()?;
        let (ready, writer) = pipe::pipe()?;
        let fd = |fd, handle: Handle| SpawnFd {
            fd,
            handle: handle.0,
            status: fd as u32,
            kind: 4,
            event: 0,
        };
        let io = observe::io(pid)?;
        let sys0 = observe::system()?;
        let options = SpawnOptions {
            args: &[PATH],
            env: &[],
        };
        let fds = [fd(0, reader), fd(1, writer)];
        let process = if managed {
            let client = Client::new();
            let file = client.open(PATH, 1)?;
            let result = spawn_managed_file(file, PATH, &options, b"/", &fds, &mut RtSys);
            client.close(file)?;
            result
        } else {
            spawn_file_image_with_fdmap_cwd(PATH, &options, b"/", &fds, true, &mut RtSys)
        }
        .map_err(|error| {
            println!("exec-vm: spawn {error:?}");
            Errno::ENOEXEC
        })?;
        let after = observe::io(pid)?;
        sys::handle_close(reader)?;
        sys::handle_close(writer)?;
        let mut address = [0; 8];
        if sys::read(ready, &mut address)? != address.len() {
            println!("exec-vm: child status {}", sys::proc_wait(process)?);
            return Err(Errno::EIO);
        }
        sys::handle_close(ready)?;
        let sys1 = observe::system()?;
        let child = observe::process(pid_for_handle(process.0)? as u32)?;
        let bytes = after.read_bytes - io.read_bytes;
        println!(
            "exec-vm: {label} read_bytes={bytes} calls={} rss={} minor={} major={} free_delta={} ns={}",
            after.read_calls - io.read_calls,
            child.resident_bytes,
            child.minor_faults,
            child.major_faults,
            sys0.free_memory_bytes as i64 - sys1.free_memory_bytes as i64,
            sys1.uptime_ns - sys0.uptime_ns
        );
        Ok(Child {
            location: usize::from_le_bytes(address),
            process,
            gate,
            bytes,
            rss: child.resident_bytes,
        })
    }

    fn release(child: &Child) -> Result<(), Errno> {
        if sys::write(child.gate, &[2])? != 1 || sys::proc_wait(child.process)? != 0 {
            return Err(Errno::EIO);
        }
        sys::handle_close(child.gate)?;
        sys::handle_close(child.process)
    }

    fn grant(file: Handle, len: usize, shared: bool, prot: u32) -> Result<Handle, Errno> {
        let client = Client::new();
        let request = FileMapRequest::new(0, len as u64, shared, prot);
        let mut encoded = [0; FILE_MAP_LEN];
        request.encode(&mut encoded).map_err(|_| Errno::EINVAL)?;
        let mut reply = [0; 8];
        if client.call(file, &encoded, &mut reply)? != 8 {
            return Err(Errno::EPROTO);
        }
        Ok(Handle(u32::from_le_bytes(reply[..4].try_into().unwrap())))
    }

    fn authority() -> Result<(), Errno> {
        let client = Client::new();
        let file = client.open(PATH, 1)?;
        let writer = client.open(PATH, 3)?;
        let rx = PROT_READ | PROT_EXEC;
        if grant(file, 4096, false, rx) != Err(Errno::ETXTBSY) {
            return Err(Errno::EBUSY);
        }
        let rw = grant(writer, 4096, true, PROT_READ | PROT_WRITE)?;
        let alias = sys::map_object(rw, 0, 4096, (PROT_READ | PROT_WRITE) as usize, true)?;
        client.close(writer)?;
        sys::handle_close(rw)?;
        // Force a real dirty page and a final-unmap PageOut after fd close.
        sys::copy_to_mapping(alias, &IMAGE[..4]);
        if grant(file, 4096, false, rx) != Err(Errno::ETXTBSY) {
            return Err(Errno::EBUSY);
        }
        sys::unmap(Handle::SELF_PROC, alias, 4096)?;
        let text = grant(file, 4096, false, rx)?;
        if sys::map_object(text, 0, 4096, PROT_WRITE as usize, false).is_ok()
            || sys::map_object(text, 4096, 4096, rx as usize, false).is_ok()
            || grant(file, 4096, false, rx | PROT_WRITE).is_ok()
            || grant(file, 4096, true, rx).is_ok()
        {
            return Err(Errno::EACCES);
        }
        let addr = sys::map_object(text, 0, 4096, rx as usize, false)?;
        if sys::protect(Handle::SELF_PROC, addr, 4096, PROT_WRITE as usize).is_ok() {
            return Err(Errno::EACCES);
        }
        sys::handle_close(text)?;
        client.close(file)?;
        let truncate = OpenFlags::from_linux(O_TRUNC | O_RDWR).map_err(|_| Errno::EINVAL)?;
        if client.open_flags(PATH, truncate) != Err(Errno::ETXTBSY)
            || client.open(PATH, 3) != Err(Errno::ETXTBSY)
        {
            return Err(Errno::EBUSY);
        }
        let mut magic = [0; 4];
        sys::copy_from_mapping(addr, &mut magic);
        if magic != *b"\x7fELF" {
            return Err(Errno::EIO);
        }
        sys::unmap(Handle::SELF_PROC, addr, 4096)?;
        let writer = client.open(PATH, 3)?;
        if client.fstat(writer)?.size != IMAGE.len() as u64 {
            return Err(Errno::EIO);
        }
        client.close(writer)?;
        println!("exec-vm: writer exclusion and grant window ok");
        Ok(())
    }

    fn replacement() -> Result<(), Errno> {
        const PAGE: usize = 4096;
        // The two VF-16 failure boundaries in memory_ctl::file_replace_fault.
        const AT: usize = 0x6300_1000;
        let client = Client::new();
        let dir = client.open("file:/ufs", 1 | 64)?;
        let request = CallRequest::new(Call::Link {
            path: b"old-image",
            target: b"exec-vm",
        });
        let mut reply = [0; 128];
        let n = client.call_typed(dir, &request, &mut reply)?;
        if !matches!(
            CallResponse::decode(request.op(), &reply[..n]),
            Ok(CallResponse::Status(0))
        ) {
            return Err(Errno::EPROTO);
        }
        client.close(dir)?;
        let file = client.open(PATH, 1)?;
        let text = grant(file, 3 * PAGE, false, PROT_READ | PROT_EXEC)?;
        let data = grant(file, PAGE, false, PROT_READ)?;
        let map_at = |object, len, prot: u32| {
            sys::map_object_in(
                Handle::SELF_PROC,
                object,
                0,
                AT,
                len,
                prot as usize,
                map::FIXED | map::FILE_REPLACE,
            )
        };
        map_at(text, 3 * PAGE, PROT_READ | PROT_EXEC)?;
        sys::handle_close(text)?;
        client.close(file)?;
        sys::unmap(Handle::SELF_PROC, AT + PAGE, PAGE)?;
        if client.open("file:/ufs/old-image", 3) != Err(Errno::ETXTBSY) {
            return Err(Errno::EBUSY);
        }
        sys::unmap(Handle::SELF_PROC, AT + 2 * PAGE, PAGE)?;
        for phase in ["prepare", "install"] {
            if map_at(data, PAGE, PROT_READ) != Err(Errno::ENOMEM) {
                return Err(Errno::EINVAL);
            }
            if client.open(PATH, 3) != Err(Errno::ETXTBSY) {
                println!("exec-vm: lost text hold at {phase}");
                return Err(Errno::EBUSY);
            }
        }
        sys::handle_close(data)?;
        let new = client.open_at(Handle::NONE, 3 | 4, 0o755, b"file:/ufs/new-image")?;
        if client.write(new, 0, b"next")? != 4 {
            return Err(Errno::EIO);
        }
        client.close(new)?;
        fs::rename("/ufs/new-image", "/ufs/exec-vm")?;
        let writer = client.open(PATH, 3)?;
        if client.fstat(writer)?.size != 4
            || client.open("file:/ufs/old-image", 3) != Err(Errno::ETXTBSY)
        {
            return Err(Errno::EIO);
        }
        client.close(writer)?;
        fs::unlink("/ufs/old-image")?;
        let mut magic = [0; 4];
        sys::copy_from_mapping(AT, &mut magic);
        if magic != *b"\x7fELF" {
            return Err(Errno::EIO);
        }
        sys::unmap(Handle::SELF_PROC, AT, PAGE)?;
        println!("exec-vm: rollback, split and replacement ok");
        Ok(())
    }

    fn pager_control(pid: u32) -> Result<(), Errno> {
        let client = Client::new();
        let file = client.open(PATH, 1)?;
        let len = 128 * 4096;
        let grant = grant(file, len, false, PROT_READ)?;
        for label in ["first", "resident"] {
            let addr = sys::map_object(grant, 0, len, PROT_READ as usize, false)?;
            let before = observe::process(pid)?;
            let start = observe::system()?.uptime_ns;
            for page in [0, 1, 2, 3, 4, 5, 6, 7, 63, 127] {
                let offset = 4096 * page;
                let mut byte = [0];
                sys::copy_from_mapping(addr + offset, &mut byte);
                if byte[0] != IMAGE[offset] {
                    return Err(Errno::EIO);
                }
            }
            let elapsed = observe::system()?.uptime_ns - start;
            let after = observe::process(pid)?;
            println!(
                "exec-vm: pager {label} minor={} major={} ns={elapsed}",
                after.minor_faults - before.minor_faults,
                after.major_faults - before.major_faults
            );
            sys::unmap(Handle::SELF_PROC, addr, len)?;
        }
        sys::handle_close(grant)?;
        client.close(file)
    }

    fn write_image(image: &[u8]) -> Result<(), Errno> {
        let client = Client::new();
        let file = client.open_at(Handle::NONE, 3 | 4, 0o755, PATH.as_bytes())?;
        let mut done = 0;
        while done < image.len() {
            let n = client.write(file, done as u64, &image[done..])?;
            if n == 0 {
                return Err(Errno::EIO);
            }
            done += n;
        }
        let stat = client.fstat(file)?;
        client.close(file)?;
        println!("exec-vm: ufs ino={} size={}", stat.ino, stat.size);
        Ok(())
    }

    fn run() -> Result<(), Errno> {
        fs::mount("/ufs", "ufs:")?;
        let client = Client::new();
        write_image(IMAGE)?;
        let pid = pid_for_handle(Handle::SELF_PROC.0)? as u32;
        let first = launch("first", pid, false)?;
        let second = launch("overlap", pid, false)?;
        release(&second)?;
        release(&first)?;
        let third = launch("reopen", pid, false)?;
        release(&third)?;
        println!("exec-vm: data and bss ok");
        pager_control(pid)?;
        authority()?;
        fs::unlink("/ufs/exec-vm")?;
        write_image(PIE)?;
        let mapped = launch("mapped", pid, true)?;
        let other = launch("mapped-overlap", pid, true)?;
        if [&mapped, &other]
            .iter()
            .any(|c| c.bytes > 8192 || c.rss >= 512 * 1024)
            || mapped.location == other.location
            || client.open(PATH, 3) != Err(Errno::ETXTBSY)
        {
            return Err(Errno::EIO);
        }
        release(&other)?;
        release(&mapped)?;
        println!("exec-vm: demand, private data and bss ok");
        let reopened = launch("mapped-reopen", pid, true)?;
        release(&reopened)?;
        replacement()?;
        let launches = [first, second, third];
        let eager = launches.iter().filter(|x| x.bytes >= 512 * 1024).count();
        let dense = launches.iter().filter(|x| x.rss >= 512 * 1024).count();
        println!("exec-vm: eager={eager} dense={dense}");
        Ok(())
    }
}
