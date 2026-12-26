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
    extern crate alloc;
    use alloc::string::ToString;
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

    fn main(args: raven_rt::Args) -> i32 {
        let result = match args.get(1) {
            Some("stage") => replace_self(false, args.get(2)),
            Some("file") => replace_self(true, args.get(2)),
            _ => run(),
        };
        match result {
            Ok(()) => 0,
            Err(error) => {
                println!("exec-vm: failed {}", error.description());
                1
            }
        }
    }

    struct Child {
        pid: u32,
        location: usize,
        major: u64,
        process: Handle,
        gate: Handle,
        bytes: u64,
        rss: u64,
    }

    fn replace_self(managed: bool, value: Option<&str>) -> Result<(), Errno> {
        let gate = raven_rt::stdio::inherited_fd(0)?
            .ok_or(Errno::EBADF)?
            .handle;
        let ready = raven_rt::stdio::inherited_fd(1)?
            .ok_or(Errno::EBADF)?
            .handle;
        let gate = gate.0.to_string();
        let ready = ready.0.to_string();
        let value = value.ok_or(Errno::EINVAL)?;
        let args = [
            PATH.as_bytes(),
            gate.as_bytes(),
            ready.as_bytes(),
            value.as_bytes(),
        ];
        if managed {
            raven_rt::exec::execve(PATH.as_bytes(), &args, &[], &[])
        } else {
            let image = raven_spawn::read_file_image_staged(PATH).map_err(|_| Errno::EIO)?;
            raven_rt::exec::exec_image(&image, PATH.as_bytes(), &args, &[], &[])
        }
    }

    fn sample_same_pid(mode: &str, phase: &str, private_value: &str) -> Result<Child, Errno> {
        let disk_before = raven_kstat::block_stats()?;
        let before = observe::system()?;
        let (reader, gate) = pipe::pipe()?;
        let (ready, writer) = pipe::pipe()?;
        let fds = [
            SpawnFd {
                fd: 0,
                handle: reader.0,
                status: 0,
                kind: 4,
                event: 0,
            },
            SpawnFd {
                fd: 1,
                handle: writer.0,
                status: 1,
                kind: 4,
                event: 0,
            },
        ];
        let initfs = sys::map_initfs_metadata()?;
        let path = "/usr/libexec/fsd-ufs-rw-probe";
        let options = SpawnOptions {
            args: &[path, mode, private_value],
            env: &[],
        };
        let process =
            raven_rt::spawn::spawn_verified_with(&initfs, path, &options, b"/", &fds, &mut RtSys)
                .map_err(|_| Errno::ENOEXEC)?;
        let pid = pid_for_handle(process.0)? as u32;
        sys::handle_close(reader)?;
        sys::handle_close(writer)?;
        let mut address = [0; 8];
        if sys::read(ready, &mut address)? != address.len() {
            return Err(Errno::EIO);
        }
        sys::handle_close(ready)?;
        let io = observe::io(pid)?;
        let disk_after = raven_kstat::block_stats()?;
        let after = observe::system()?;
        let stats = observe::process(pid)?;
        println!(
            "same-pid: {mode} read_bytes={} calls={} rss={} minor={} major={} block_reads={} block_bytes={} free_delta={} phase={phase} pid={pid} free_before={} free_after={} ns={}",
            io.read_bytes,
            io.read_calls,
            stats.resident_bytes,
            stats.minor_faults,
            stats.major_faults,
            disk_after.reads - disk_before.reads,
            disk_after.read_bytes - disk_before.read_bytes,
            before.free_memory_bytes as i64 - after.free_memory_bytes as i64,
            before.free_memory_bytes,
            after.free_memory_bytes,
            after.uptime_ns - before.uptime_ns,
        );
        Ok(Child {
            pid,
            location: usize::from_le_bytes(address),
            major: stats.major_faults,
            process,
            gate,
            bytes: io.read_bytes,
            rss: stats.resident_bytes,
        })
    }

    fn same_pid() -> Result<(), Errno> {
        let pid = pid_for_handle(Handle::SELF_PROC.0)? as u32;
        // The staged ABI ends at the last loadable byte. The held file also
        // contains the sentinel and the non-loadable section table.
        let extent = raven_spawn::staged_image_len(PIE, PIE.len() as u64)
            .map_err(|_| Errno::ENOEXEC)? as u64;
        // The metadata mapping is cached by the runtime. Establish it before either arm.
        sys::map_initfs_metadata()?;
        for mode in ["stage", "file"] {
            write_image(PIE)?;
            fs::sync()?;
            same_pid_resources(pid, mode, "before")?;
            let first = sample_same_pid(mode, "first", "78")?;
            let overlap = sample_same_pid(mode, "overlap", "79")?;
            let managed = mode == "file";
            if first.location == overlap.location {
                return Err(Errno::EIO);
            }
            if managed {
                if [&first, &overlap]
                    .iter()
                    .any(|child| child.bytes > 32 * 1024 || child.rss >= 512 * 1024)
                    || first.major == 0
                    || overlap.major != 0
                {
                    return Err(Errno::EIO);
                }
                // Sample both live roots after both children made their different private writes.
                println!(
                    "same-pid: overlap roots first={} second={}",
                    first.pid, overlap.pid
                );
                observe::process(first.pid)?;
                observe::process(overlap.pid)?;
            } else if [&first, &overlap]
                .iter()
                .any(|child| child.bytes != extent || child.rss < 512 * 1024)
            {
                return Err(Errno::EIO);
            }
            same_pid_resources(pid, mode, "overlap")?;
            writer_access(managed)?;
            release(&first)?;
            writer_access(managed)?;
            release(&overlap)?;
            writer_access(false)?;
            same_pid_resources(pid, mode, "after-overlap")?;

            let reopened = sample_same_pid(mode, "reopen", "80")?;
            if managed && reopened.major != 0 {
                return Err(Errno::EIO);
            }
            release(&reopened)?;
            pressure(|| same_pid_resources(pid, mode, "under-pressure"))?;
            same_pid_resources(pid, mode, "after-pressure")?;
            let refault = sample_same_pid(mode, "refault", "81")?;
            if managed && refault.major == 0 {
                return Err(Errno::EIO);
            }
            release(&refault)?;
            writer_access(false)?;
            verify_image()?;
            fs::unlink("/ufs/exec-vm")?;
            same_pid_resources(pid, mode, "drained")?;
        }
        println!("same-pid: file paging, COW and text lifetime ok");
        Ok(())
    }

    fn writer_access(busy: bool) -> Result<(), Errno> {
        let client = Client::new();
        match client.open(PATH, 3) {
            Err(Errno::ETXTBSY) if busy => Ok(()),
            Err(error) => Err(error),
            Ok(writer) => {
                client.close(writer)?;
                if busy { Err(Errno::EBUSY) } else { Ok(()) }
            }
        }
    }

    fn same_pid_resources(pid: u32, mode: &str, phase: &str) -> Result<(), Errno> {
        // A synchronous provider operation follows deferred work already queued by exit/unlink.
        fs::stat("file:/ufs")?;
        let free = observe::system()?.free_memory_bytes;
        println!("same-pid: owners mode={mode} phase={phase} pid={pid} free_bytes={free}");
        let client = Client::new();
        match client.open("file:/__refs__", 1) {
            Err(Errno::EINVAL) => {}
            Err(error) => return Err(error),
            Ok(file) => {
                client.close(file)?;
                return Err(Errno::EPROTO);
            }
        }
        observe::process(pid)?;
        Ok(())
    }

    fn verify_image() -> Result<(), Errno> {
        let client = Client::new();
        let file = client.open(PATH, 1)?;
        let mut bytes = [0; 4096];
        let result = (|| {
            let mut offset = 0;
            while offset < PIE.len() {
                let count = client.read(file, offset as u64, &mut bytes)?;
                let chunk = bytes.get(..count).ok_or(Errno::EIO)?;
                if chunk.is_empty() || PIE.get(offset..offset + count) != Some(chunk) {
                    return Err(Errno::EIO);
                }
                offset += count;
            }
            Ok(())
        })();
        client.close(file)?;
        result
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
        let child_pid = pid_for_handle(process.0)? as u32;
        let child = observe::process(child_pid)?;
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
            pid: child_pid,
            location: usize::from_le_bytes(address),
            major: child.major_faults,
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

    fn pager_io() -> Result<(), Errno> {
        const PAGE: usize = 4096;
        const PAGES: usize = 128;
        const LENGTH: usize = PAGES * PAGE;
        let client = Client::new();
        let pid = pid_for_handle(Handle::SELF_PROC.0)? as u32;
        let mut fill = [0; PAGE];
        for sample in 0..4 {
            let patterns: &[&str] = if sample == 3 {
                &["pressure"]
            } else if sample % 2 == 0 {
                &["sequential", "sparse", "random"]
            } else {
                &["random", "sparse", "sequential"]
            };
            for &pattern in patterns {
                let sparse = pattern == "sparse";
                let writer = client.open_at(Handle::NONE, 3 | 4, 0o644, PATH.as_bytes())?;
                fs::truncate("/ufs/exec-vm", LENGTH as u64)?;
                for page in 0..PAGES {
                    if !sparse || page % 16 == 0 {
                        fill.fill(page as u8 + 1);
                        if client.pwrite(writer, (page * PAGE) as u64, &fill)? != PAGE {
                            return Err(Errno::EIO);
                        }
                    }
                }
                client.close(writer)?;
                let file = client.open(PATH, 1)?;
                let grant = grant(file, LENGTH, false, PROT_READ)?;
                for pass in ["first", "resident"] {
                    let address = sys::map_object(grant, 0, LENGTH, PROT_READ as usize, false)?;
                    let touch = || -> Result<(), Errno> {
                        let disk_before = raven_kstat::block_stats()?;
                        let before = observe::process(pid)?;
                        let start = observe::system()?.uptime_ns;
                        for i in 0..32 {
                            let page = match pattern {
                                "sparse" => i * 4,
                                "random" => (19 + i * 53) % PAGES,
                                _ => i,
                            };
                            let expected = if sparse && page % 16 != 0 {
                                0
                            } else {
                                page as u8 + 1
                            };
                            let mut byte = [0];
                            sys::copy_from_mapping(address + page * PAGE, &mut byte);
                            if byte[0] != expected {
                                return Err(Errno::EIO);
                            }
                        }
                        let elapsed = observe::system()?.uptime_ns - start;
                        let after = observe::process(pid)?;
                        let disk_after = raven_kstat::block_stats()?;
                        let major = after.major_faults - before.major_faults;
                        let cpu =
                            (after.user_ns - before.user_ns) + (after.system_ns - before.system_ns);
                        let switches = after.voluntary_switches - before.voluntary_switches;
                        let reads = disk_after.reads - disk_before.reads;
                        let bytes = disk_after.read_bytes - disk_before.read_bytes;
                        println!(
                            "pager-io: sample={sample} {pattern} {pass} major={major} ns={elapsed} cpu_ns={cpu} switches={switches} block_reads={reads} block_bytes={bytes}"
                        );
                        if (pass == "first") != (major != 0)
                            || (pattern == "pressure" && pass == "first" && major != 32)
                            || (pass == "resident" && reads != 0)
                        {
                            return Err(Errno::EIO);
                        }
                        Ok(())
                    };
                    if pattern == "pressure" && pass == "first" {
                        pressure(touch)?;
                    } else {
                        touch()?;
                    }
                    sys::unmap(Handle::SELF_PROC, address, LENGTH)?;
                }
                sys::handle_close(grant)?;
                client.close(file)?;
                fs::unlink("/ufs/exec-vm")?;
            }
        }
        println!("pager-io: complete");
        Ok(())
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

    fn pressure(probe: impl FnOnce() -> Result<(), Errno>) -> Result<(), Errno> {
        // Cross the 512 MiB guest's 256-frame minimum even on UP. Keep
        // 224 frames free. Hold ordinary allocated objects, with no mapped
        // aliases and no special eviction operation in the guest or kernel.
        const PAGE: u64 = 4096;
        const RESERVE: u64 = 224;
        let before = observe::system()?.free_memory_bytes / PAGE;
        let mut held = [Handle::NONE; 64];
        let mut requested = 0;
        for handle in &mut held {
            let free = observe::system()?.free_memory_bytes / PAGE;
            if free <= RESERVE + 16 {
                break;
            }
            let pages = (free - RESERVE).min(2048);
            *handle = sys::memobj_create((pages * PAGE) as usize)?;
            requested += pages;
        }
        let low = observe::system()?.free_memory_bytes / PAGE;
        let result = if low < 256 && requested != 0 {
            probe()
        } else {
            Err(Errno::EIO)
        };
        for handle in held {
            if handle != Handle::NONE {
                sys::handle_close(handle)?;
            }
        }
        let after = observe::system()?.free_memory_bytes / PAGE;
        println!("exec-vm: pressure before={before} held={requested} low={low} after={after}");
        result
    }

    fn mapped_byte(offset: usize) -> Result<u8, Errno> {
        let client = Client::new();
        let file = client.open(PATH, 1)?;
        let len = (offset + 1).next_multiple_of(4096);
        let grant = grant(file, len, false, PROT_READ)?;
        let address = sys::map_object(grant, 0, len, PROT_READ as usize, false)?;
        sys::handle_close(grant)?;
        client.close(file)?;
        let mut value = [0];
        sys::copy_from_mapping(address + offset, &mut value);
        sys::unmap(Handle::SELF_PROC, address, len)?;
        Ok(value[0])
    }

    fn change_generation() -> Result<(), Errno> {
        // Page 131 was touched by the child. Pages 1..130 were not.
        // Truncating across that gap must retire the high resident frame.
        let client = Client::new();
        let offset = 132 * 4096 - 1;
        let marker = !PIE[offset];
        let file = client.open(PATH, 3)?;
        if client.pwrite(file, offset as u64, &[marker])? != 1
            || client.fstat(file)?.size != PIE.len() as u64
        {
            return Err(Errno::EIO);
        }
        let request = CallRequest::new(Call::Fallocate {
            offset: 0,
            len: 1 << 40,
        });
        let mut reply = [0; 128];
        let n = client.call_typed(file, &request, &mut reply)?;
        if !matches!(
            CallResponse::decode(request.op(), &reply[..n]),
            Ok(CallResponse::Status(code)) if code == -i32::from(Errno::ENOSPC.0)
        ) || client.fstat(file)?.size != PIE.len() as u64
        {
            return Err(Errno::EPROTO);
        }
        client.close(file)?;
        if mapped_byte(offset)? != marker {
            return Err(Errno::EIO);
        }
        fs::truncate(PATH, 4096)?;
        fs::truncate(PATH, PIE.len() as u64)?;
        if mapped_byte(offset)? != 0 || mapped_byte(0)? != 0x7f {
            return Err(Errno::EIO);
        }
        println!("exec-vm: overwrite, sparse shrink and regrow ok");
        Ok(())
    }

    fn live_resize() -> Result<(), Errno> {
        let client = Client::new();
        let file = client.open(PATH, 3)?;
        let rw = PROT_READ | PROT_WRITE;
        if client.pwrite(file, 8192, b"x")? != 1 {
            return Err(Errno::EIO);
        }
        let object = grant(file, 12288, false, rw)?;
        let a = sys::map_object(object, 0, 12288, rw as usize, false)?;
        let b = sys::map_object(object, 0, 12288, rw as usize, false)?;
        sys::handle_close(object)?;
        client.close(file)?;
        let mut data = [0];
        sys::copy_from_mapping(a + 8192, &mut data);
        if data != *b"x" {
            return Err(Errno::EIO);
        }
        sys::copy_to_mapping(b + 8192, b"y");
        sys::copy_from_mapping(b + 8192, &mut data);
        if data != *b"y" {
            return Err(Errno::EIO);
        }
        fs::truncate(PATH, 2048)?;
        fs::truncate(PATH, PIE.len() as u64)?;
        for base in [a, b] {
            sys::copy_from_mapping(base + 8192, &mut data);
            if data != [0] {
                return Err(Errno::EIO);
            }
            sys::unmap(Handle::SELF_PROC, base, 12288)?;
        }
        println!("exec-vm: aborted reservation and live COW shrink ok");
        Ok(())
    }

    extern "C" fn dirty_child(addr: usize) -> ! {
        let mut header = [0; 4];
        sys::copy_from_mapping(addr, &mut header);
        if header != *b"\x7fELF" {
            sys::exit(1);
        }
        sys::copy_to_mapping(addr + 4096, b"one");
        sys::copy_to_mapping(addr + 8192, b"two");
        // No msync or unmap. The VM owns the only modified bytes.
        sys::exit(0)
    }

    fn dirty_exit() -> Result<(), Errno> {
        const STACK: usize = 32768;
        let stack = sys::map_anonymous(STACK)?;
        let client = Client::new();
        let file = client.open(PATH, 3)?;
        let rw = PROT_READ | PROT_WRITE;
        let object = grant(file, 12288, true, rw)?;
        let addr = sys::map_object(object, 0, 12288, rw as usize, true)?;
        sys::handle_close(object)?;
        client.close(file)?;
        let child = sys::proc_fork(Handle::SELF_PROC)?;
        sys::unmap(Handle::SELF_PROC, addr, 12288)?;
        sys::unmap(Handle::SELF_PROC, stack, STACK)?;
        let thread = sys::thread_create(
            child,
            dirty_child as *const () as usize,
            stack + STACK,
            addr,
        )?;
        if sys::proc_wait(child)? != 0 {
            return Err(Errno::EIO);
        }
        sys::handle_close(thread)?;
        sys::handle_close(child)?;
        for phase in ["after exit", "after reclaim"] {
            let file = client.open(PATH, 1)?;
            for (offset, wanted) in [(4096, b"one"), (8192, b"two")] {
                let mut bytes = [0; 3];
                if client.pread(file, offset, &mut bytes)? != 3 || &bytes != wanted {
                    println!("exec-vm: dirty bytes lost {phase} at {offset}: {bytes:?}");
                    return Err(Errno::EIO);
                }
            }
            client.close(file)?;
            if phase == "after exit" {
                pressure(|| Ok(()))?;
            }
        }
        println!("exec-vm: shared writes survive exit and reclaim");
        Ok(())
    }

    fn reuse() -> Result<(), Errno> {
        let client = Client::new();
        // Give the replacement its own idle page. A dormant lease cannot
        // pin the namespace, and its last unlink must release the inode.
        if mapped_byte(0)? != b'n' {
            return Err(Errno::EIO);
        }
        fs::umount("/ufs")?;
        fs::mount("/ufs", "ufs:")?;
        if mapped_byte(0)? != b'n' {
            return Err(Errno::EIO);
        }
        let mut previous = None;
        let mut same = 0;
        for byte in b"12345678" {
            fs::unlink("/ufs/exec-vm")?;
            let file = client.open_at(Handle::NONE, 3 | 4, 0o755, PATH.as_bytes())?;
            let ino = client.fstat(file)?.ino;
            if previous == Some(ino) {
                same += 1;
            }
            previous = Some(ino);
            if client.write(file, 0, &[*byte; 4])? != 4 {
                return Err(Errno::EIO);
            }
            client.close(file)?;
            if mapped_byte(0)? != *byte {
                return Err(Errno::EIO);
            }
        }
        if same == 0 {
            return Err(Errno::EIO);
        }
        fs::unlink("/ufs/exec-vm")?;
        // A synchronous operation on this provider follows its last
        // queued FILE_RELEASE, even when the namespace can already detach.
        fs::stat("file:/ufs")?;
        fs::umount("/ufs")?;
        println!("exec-vm: inactive remount, inode reuse={same} and drain ok");
        Ok(())
    }

    fn partial_eof() -> Result<(), Errno> {
        let client = Client::new();
        for by_write in [false, true] {
            fs::truncate(PATH, 2048)?;
            let file = client.open(PATH, 3)?;
            let rw = PROT_READ | PROT_WRITE;
            let object = grant(file, 4096, true, rw)?;
            let addr = sys::map_object(object, 0, 4096, rw as usize, true)?;
            sys::handle_close(object)?;
            // Stores into page padding are outside the file. They must
            // never become file contents through a later extension.
            sys::copy_to_mapping(addr + 3072, b"!");
            sys::unmap(Handle::SELF_PROC, addr, 4096)?;
            if by_write {
                if client.pwrite(file, 4095, b"z")? != 1 {
                    return Err(Errno::EIO);
                }
            } else {
                fs::truncate(PATH, 4096)?;
            }
            client.close(file)?;
            if mapped_byte(3072)? != 0 || mapped_byte(4095)? != if by_write { b'z' } else { 0 } {
                println!("exec-vm: exposed EOF padding write={by_write}");
                return Err(Errno::EIO);
            }
        }
        println!("exec-vm: new bytes after partial EOF are zero");
        Ok(())
    }

    fn run() -> Result<(), Errno> {
        fs::mount("/ufs", "ufs:")?;
        if cfg!(feature = "pager-io") {
            return pager_io();
        }
        if cfg!(feature = "same-pid") {
            return same_pid();
        }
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
        pressure(|| Ok(()))?;
        let refault = launch("refault", pid, true)?;
        release(&refault)?;
        if refault.major == 0 {
            return Err(Errno::EIO);
        }
        change_generation()?;
        live_resize()?;
        dirty_exit()?;
        partial_eof()?;
        replacement()?;
        reuse()?;
        let launches = [first, second, third];
        let eager = launches.iter().filter(|x| x.bytes >= 512 * 1024).count();
        let dense = launches.iter().filter(|x| x.rss >= 512 * 1024).count();
        println!("exec-vm: eager={eager} dense={dense}");
        Ok(())
    }
}
