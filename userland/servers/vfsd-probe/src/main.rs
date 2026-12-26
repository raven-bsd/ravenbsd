// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! One-shot `file:` client used by the `vfsd` qtest.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;
    use core::sync::atomic::{AtomicU32, Ordering};

    use raven_abi::errno::Errno;
    use raven_abi::types::{Handle, Rights, prot};
    use raven_initfs::Initfs;
    use raven_pager::PagerPacket;
    use raven_proto_fs::{
        Call, CallRequest, CallResponse, DirEntryIter, FileMapRequest, PROT_EXEC, PROT_READ,
        SetTime, Stat,
    };
    use raven_rt::entry;
    use raven_rt::spawn::{SpawnOptions, spawn};
    use raven_rt::thread;
    use raven_scheme::Client;

    entry!(main);

    const READ: u32 = 1;
    const WRITE: u32 = 2;
    const CREATE: u32 = 4;
    const EXCL: u32 = 8;
    const TRUNC: u32 = 16;
    const DIRECTORY: u32 = 64;
    const NOFOLLOW: u32 = 128;

    static GO: AtomicU32 = AtomicU32::new(0);
    static OPEN_READY: AtomicU32 = AtomicU32::new(0);
    static OPEN_DONE: AtomicU32 = AtomicU32::new(0);
    static OPEN_HANDLE: AtomicU32 = AtomicU32::new(0);
    static OPEN_ERR: AtomicU32 = AtomicU32::new(0);
    static WALK_DONE: AtomicU32 = AtomicU32::new(0);
    static WALK_ERR: AtomicU32 = AtomicU32::new(0);

    fn main(args: raven_rt::Args) -> i32 {
        match run(args) {
            Ok(()) => {
                raven_rt::console_println!("vfsd: probe ok");
                0
            }
            Err(message) => {
                raven_rt::console_eprintln!("vfsd: {}", message);
                1
            }
        }
    }

    fn refs(client: &Client, label: &str) -> Result<(), String> {
        match client.open("file:__refs__", READ) {
            Err(Errno::EINVAL) => {}
            Err(error) => return Err(alloc::format!("refs {label}: {}", error.description())),
            Ok(handle) => {
                let _ = client.close(handle);
                return Err("refs diagnostic opened".to_string());
            }
        }
        raven_rt::console_println!("vfsd: refs-{label}");
        Ok(())
    }

    fn renamed_hold(client: &Client) -> Result<(), String> {
        raven_rt::fs::mount("/tmp/rc", "ramfs:")
            .map_err(|error| alloc::format!("renamed mount: {}", error.description()))?;
        raven_rt::fs::mkdir("/tmp/rc/d", 0o755)
            .map_err(|error| alloc::format!("renamed mkdir: {}", error.description()))?;
        let held = open(client, "file:/tmp/rc/d", READ)?;
        raven_rt::fs::rename("/tmp/rc/d", "/tmp/rc/e")
            .map_err(|error| alloc::format!("renamed rename: {}", error.description()))?;
        match raven_rt::fs::umount("/tmp/rc") {
            Err(Errno::EBUSY) => {}
            _ => return Err("renamed directory OFD did not hold the mount".to_string()),
        }
        let _ = client.close(held);
        raven_rt::fs::umount("/tmp/rc")
            .map_err(|error| alloc::format!("renamed umount: {}", error.description()))?;
        raven_rt::console_println!("vfsd: renamed-cwd ok");
        Ok(())
    }

    fn stream_change(client: &Client) -> Result<(), String> {
        let held = open(client, "file:/", READ)?;
        let first = read_all(client, held)?;
        raven_rt::fs::mount("/stream", "ramfs:")
            .map_err(|error| alloc::format!("stream mount: {}", error.description()))?;
        let during = rewind_read(client, held)?;
        raven_rt::fs::umount("/stream")
            .map_err(|error| alloc::format!("stream umount: {}", error.description()))?;
        let after = rewind_read(client, held)?;
        if first != during || first != after {
            let _ = client.close(held);
            return Err("root stream changed with an unrelated mount".to_string());
        }
        let mut names = Vec::new();
        for entry in DirEntryIter::new(&first) {
            let entry = entry.map_err(|_| "bad root stream record".to_string())?;
            let name = String::from_utf8(entry.name.to_vec())
                .map_err(|_| "non-UTF-8 root stream name".to_string())?;
            if names.iter().any(|seen| seen == &name) {
                let _ = client.close(held);
                return Err(alloc::format!("duplicate root stream name {name}"));
            }
            names.push(name);
        }
        if !names.iter().any(|name| name == "tmp") {
            let _ = client.close(held);
            return Err("root stream lost the /tmp name".to_string());
        }
        let _ = client.close(held);
        raven_rt::console_println!("vfsd: stream-change ok");
        Ok(())
    }

    fn concurrent_open(client: &Client) -> Result<(), String> {
        const ROUNDS: usize = 16;
        let mut open_won = 0u32;
        let mut unmount_won = 0u32;
        for round in 0..ROUNDS {
            raven_rt::fs::mount("/tmp/m", "ramfs:")
                .map_err(|error| alloc::format!("race mount: {}", error.description()))?;
            write_file(client, "file:/tmp/m/y", b"mounted")?;
            GO.store(0, Ordering::Release);
            OPEN_READY.store(0, Ordering::Release);
            OPEN_DONE.store(0, Ordering::Release);
            OPEN_HANDLE.store(0, Ordering::Release);
            OPEN_ERR.store(0, Ordering::Release);
            let thread =
                thread::spawn(open_thread, 0, 64 * 1024).map_err(|_| "race thread".to_string())?;
            wait_flag(&OPEN_READY)?;
            GO.store(1, Ordering::Release);
            if round % 2 == 0 {
                wait_flag(&OPEN_DONE)?;
            }
            let unmount = raven_rt::fs::umount("/tmp/m");
            thread.join().map_err(|_| "race join".to_string())?;
            let handle = OPEN_HANDLE.load(Ordering::Acquire);
            let error = OPEN_ERR.load(Ordering::Acquire);
            if handle != 0 {
                if unmount.is_ok() {
                    let _ = client.close(Handle(handle));
                    return Err("OPEN succeeded on a removed mount row".to_string());
                }
                if !matches!(unmount, Err(Errno::EBUSY)) {
                    let _ = client.close(Handle(handle));
                    return Err("OPEN won without an EBUSY unmount".to_string());
                }
                let _ = client.close(Handle(handle));
                raven_rt::fs::umount("/tmp/m").map_err(|error| {
                    alloc::format!("race cleanup umount: {}", error.description())
                })?;
                open_won += 1;
            } else {
                if unmount.is_err() {
                    return Err("unmount failed after the OPEN lost".to_string());
                }
                if error != Errno::ENOENT.0 as u32 && error != Errno::EBUSY.0 as u32 {
                    return Err(alloc::format!("OPEN lost with unexpected errno {error}"));
                }
                unmount_won += 1;
            }
        }
        if open_won == 0 {
            return Err("concurrent OPEN never won a round".to_string());
        }
        raven_rt::console_println!(
            "vfsd: concurrent-open ok open={open_won} unmount={unmount_won}"
        );
        Ok(())
    }

    fn walk_race(client: &Client) -> Result<(), String> {
        const ROUNDS: usize = 16;
        let mut completed = 0u32;
        for _ in 0..ROUNDS {
            raven_rt::fs::mount("/tmp/w", "ramfs:")
                .map_err(|error| alloc::format!("walk mount: {}", error.description()))?;
            write_file(client, "file:/tmp/w/y", b"walked")?;
            GO.store(0, Ordering::Release);
            OPEN_READY.store(0, Ordering::Release);
            WALK_DONE.store(0, Ordering::Release);
            WALK_ERR.store(0, Ordering::Release);
            let thread =
                thread::spawn(walk_thread, 0, 64 * 1024).map_err(|_| "walk thread".to_string())?;
            wait_flag(&OPEN_READY)?;
            GO.store(1, Ordering::Release);
            let unmount = raven_rt::fs::umount("/tmp/w");
            thread.join().map_err(|_| "walk join".to_string())?;
            let error = WALK_ERR.load(Ordering::Acquire);
            if error == 0 {
                completed += 1;
            } else if error != Errno::ENOENT.0 as u32 && error != Errno::EBUSY.0 as u32 {
                return Err(alloc::format!("walk lost with unexpected errno {error}"));
            }
            if unmount.is_err() {
                let _ = raven_rt::fs::umount("/tmp/w");
            }
        }
        raven_rt::console_println!("vfsd: walk-race ok completed={completed} rounds={ROUNDS}");
        Ok(())
    }

    fn wait_flag(flag: &AtomicU32) -> Result<(), String> {
        for _ in 0..100_000 {
            if flag.load(Ordering::Acquire) != 0 {
                return Ok(());
            }
            raven_rt::yield_now();
        }
        Err("thread barrier timeout".to_string())
    }

    fn open_thread(_: usize) {
        OPEN_READY.store(1, Ordering::Release);
        while GO.load(Ordering::Acquire) == 0 {
            raven_rt::yield_now();
        }
        match Client::new().open("file:/tmp/m/y", READ) {
            Ok(handle) => OPEN_HANDLE.store(handle.0, Ordering::Release),
            Err(error) => OPEN_ERR.store(error.0 as u32, Ordering::Release),
        }
        OPEN_DONE.store(1, Ordering::Release);
    }

    fn walk_thread(_: usize) {
        OPEN_READY.store(1, Ordering::Release);
        while GO.load(Ordering::Acquire) == 0 {
            raven_rt::yield_now();
        }
        if let Err(error) = raven_rt::fs::stat("file:/tmp/w/y") {
            WALK_ERR.store(error.0 as u32, Ordering::Release);
        }
        WALK_DONE.store(1, Ordering::Release);
    }

    fn read_all(client: &Client, handle: Handle) -> Result<Vec<u8>, String> {
        let mut data = Vec::new();
        let mut buffer = [0u8; 1024];
        loop {
            let length = client
                .read(handle, 0, &mut buffer)
                .map_err(|error| alloc::format!("read stream: {}", error.description()))?;
            if length == 0 {
                break;
            }
            data.extend_from_slice(&buffer[..length]);
        }
        Ok(data)
    }

    fn rewind_read(client: &Client, handle: Handle) -> Result<Vec<u8>, String> {
        client
            .seek(handle, 0, 0)
            .map_err(|error| alloc::format!("rewind stream: {}", error.description()))?;
        read_all(client, handle)
    }

    fn run(args: raven_rt::Args) -> Result<(), String> {
        // The probe uses DEBUG_WRITE, not libc standard descriptors. Retire the supervisor's
        // inherited /dev/null handles before measuring the unchanged zero-OFD baseline.
        // RFDM v1 is emitted by raven_rt::spawn_attrs::encode_fdmap for these services.
        if let Some(address) = args.auxv(raven_rt::spawn_attrs::AT_RAVEN_FDMAP) {
            let mut header = [0u8; 8];
            raven_rt::sys::copy_from_mapping(address, &mut header);
            if &header[..4] != b"RFDM" || u16::from_le_bytes([header[4], header[5]]) != 1 {
                return Err("unexpected probe fdmap format".to_string());
            }
            let count = usize::from(u16::from_le_bytes([header[6], header[7]]));
            if count > 3 {
                return Err("unexpected probe stdio descriptor count".to_string());
            }
            for index in 0..count {
                let mut entry = [0u8; 18];
                raven_rt::sys::copy_from_mapping(address + 8 + index * 18, &mut entry);
                let fd = i32::from_le_bytes(entry[..4].try_into().map_err(|_| "probe fd")?);
                if !(0..=2).contains(&fd) {
                    return Err("unexpected inherited probe fd".to_string());
                }
                let handle = Handle(u32::from_le_bytes(
                    entry[4..8].try_into().map_err(|_| "probe handle")?,
                ));
                Client::new().close(handle).map_err(|error| {
                    alloc::format!("close inherited probe stdio: {}", error.description())
                })?;
            }
        }
        let image = raven_rt::sys::map_initfs()
            .map_err(|error| alloc::format!("initfs map: {}", error.description()))?;
        let initfs = Initfs::parse(image).map_err(|_| "initfs parse".to_string())?;
        let client = Client::new();
        refs(&client, "baseline")?;
        let root = directory(&client, "file:/")?;
        for expected in ["bin", "etc", "tmp"] {
            if !root.contains(&expected.to_string()) {
                return Err(alloc::format!("root listing missing {expected}"));
            }
        }
        let bin = directory(&client, "file:/bin")?;
        if !bin.contains(&"uname".to_string()) {
            return Err("bin listing missing uname".to_string());
        }

        write_file(&client, "file:/tmp/x", b"hello")?;
        if read_file(&client, "file:/tmp/x")? != b"hello" {
            return Err("tmp/x round trip failed".to_string());
        }
        fifo_round_trip(&client)?;

        let mounts = read_file(&client, "file:/etc/mounts")?;
        let mounts = String::from_utf8(mounts).map_err(|_| "mounts is not UTF-8".to_string())?;
        if !mounts.contains("/tmp tmpfs:") {
            return Err("etc/mounts does not list /tmp".to_string());
        }

        raven_rt::fs::mkdir("/tmp/d", 0o755)
            .map_err(|error| alloc::format!("mkdir: {}", error.description()))?;
        raven_rt::fs::symlink("/tmp/d/l", "x")
            .map_err(|error| alloc::format!("symlink: {}", error.description()))?;
        let target = raven_rt::fs::readlink("/tmp/d/l")
            .map_err(|error| alloc::format!("readlink: {}", error.description()))?;
        if target != "x" {
            return Err("readlink returned the wrong target".to_string());
        }
        raven_rt::fs::unlink("/tmp/d/l")
            .map_err(|error| alloc::format!("unlink: {}", error.description()))?;
        raven_rt::fs::rmdir("/tmp/d")
            .map_err(|error| alloc::format!("rmdir: {}", error.description()))?;

        let null = client
            .open("file:/dev/null", WRITE)
            .map_err(|error| alloc::format!("open null: {}", error.description()))?;
        client
            .write(null, 0, b"discard")
            .map_err(|error| alloc::format!("write null: {}", error.description()))?;
        let _ = client.close(null);

        let zero = client
            .open("file:/dev/zero", READ)
            .map_err(|error| alloc::format!("open zero: {}", error.description()))?;
        let mut zeros = [0xaa; 16];
        let length = client
            .read(zero, 0, &mut zeros)
            .map_err(|error| alloc::format!("read zero: {}", error.description()))?;
        let _ = client.close(zero);
        if length != zeros.len() || zeros.iter().any(|byte| *byte != 0) {
            return Err("dev/zero is not zero".to_string());
        }

        match raven_rt::fs::rename("/tmp/x", "/etc/x") {
            Err(Errno::EXDEV) => {}
            _ => return Err("cross-mount rename did not return EXDEV".to_string()),
        }

        renamed_hold(&client)?;
        stream_change(&client)?;
        concurrent_open(&client)?;
        walk_race(&client)?;

        raven_rt::fs::mount("/tmp/m", "ramfs:")
            .map_err(|error| alloc::format!("mount: {}", error.description()))?;
        write_file(&client, "file:/tmp/m/y", b"mounted")?;
        if read_file(&client, "file:/tmp/m/y")? != b"mounted" {
            return Err("second mount round trip failed".to_string());
        }
        let held = open(&client, "file:/tmp/m/y", READ)?;
        match raven_rt::fs::umount("/tmp/m") {
            Err(Errno::EBUSY) => {}
            _ => return Err("umount with a live OFD did not return EBUSY".to_string()),
        }
        let _ = client.close(held);
        raven_rt::console_println!("vfsd: umount-busy ok");
        raven_rt::fs::umount("/tmp/m")
            .map_err(|error| alloc::format!("umount: {}", error.description()))?;
        match client.open("file:/tmp/m/y", READ) {
            Err(Errno::ENOENT) => {}
            _ => return Err("unmounted path still resolves".to_string()),
        }

        mount_streams(&client)?;
        map_origin_mount(&client)?;

        // VF-12 names/mount: a pinned cwd anchor holds the directory OFD and therefore the mount
        // lease; moving the anchor releases it.
        raven_rt::fs::mkdir("/tmp/anchor", 0o755)
            .map_err(|error| alloc::format!("mkdir anchor: {}", error.description()))?;
        raven_rt::fs::mount("/tmp/anchor", "ramfs:")
            .map_err(|error| alloc::format!("mount anchor: {}", error.description()))?;
        raven_rt::fs::mkdir("/tmp/anchor/cwd-before", 0o755)
            .map_err(|error| alloc::format!("mkdir cwd anchor: {}", error.description()))?;
        let anchored = open(&client, "file:/tmp/anchor/cwd-before", READ)?;
        client
            .set_cwd(anchored)
            .map_err(|error| alloc::format!("set cwd: {}", error.description()))?;
        raven_rt::fs::rename("/tmp/anchor/cwd-before", "/tmp/anchor/cwd-after")
            .map_err(|error| alloc::format!("rename cwd anchor: {}", error.description()))?;
        let mut cwd_bytes = [0u8; 64];
        let cwd_len = client
            .get_cwd(&mut cwd_bytes)
            .map_err(|error| alloc::format!("renamed anchor getcwd: {}", error.description()))?;
        if &cwd_bytes[..cwd_len] != b"/tmp/anchor/cwd-after" {
            return Err(alloc::format!(
                "renamed anchor cwd {:?}",
                &cwd_bytes[..cwd_len]
            ));
        }
        match raven_rt::fs::umount("/tmp/anchor") {
            Err(Errno::EBUSY) => {}
            _ => return Err("umount with a pinned cwd did not return EBUSY".to_string()),
        }
        let root_dir = open(&client, "file:/", READ)?;
        client
            .set_cwd(root_dir)
            .map_err(|error| alloc::format!("reset cwd: {}", error.description()))?;
        raven_rt::fs::umount("/tmp/anchor")
            .map_err(|error| alloc::format!("anchor umount: {}", error.description()))?;
        raven_rt::console_println!("vfsd: cwd-busy ok");
        raven_rt::console_println!("vfsd: renamed-process-cwd ok");
        rooted_mount(&client, &initfs)?;

        // OPEN_NODE is server-only: an ordinary client cannot mint a provider OFD.
        if Client::new().open_node(1, READ) != Err(Errno::EPERM) {
            return Err("unregistered OPEN_NODE accepted".to_string());
        }
        raven_rt::console_println!("vfsd: open-node-denied ok");

        // R05: a simple absolute initfs path is resolved by pinned ROOT/CHILD/OPEN_FINAL, and
        // vfsd keeps the provider OFD as the proxy target.
        let init = open(&client, "file:/usr/libexec/initfsd", READ)?;
        let mut magic = [0u8; 4];
        let length = client
            .read(init, 0, &mut magic)
            .map_err(|error| alloc::format!("pinned read: {}", error.description()))?;
        let _ = client.close(init);
        if &magic[..length] != b"\x7fELF" {
            return Err("pinned open did not read the initfs ELF".to_string());
        }
        raven_rt::console_println!("vfsd: pinned-open ok");

        // R05 symlink: the pinned CHILD reports the relative target and the walker restarts.
        let linked = open(&client, "file:/pinned-link", READ)?;
        let mut link_magic = [0u8; 4];
        let link_len = client
            .read(linked, 0, &mut link_magic)
            .map_err(|error| alloc::format!("pinned link read: {}", error.description()))?;
        let _ = client.close(linked);
        if &link_magic[..link_len] != b"\x7fELF" {
            return Err("pinned symlink did not resolve the ELF".to_string());
        }
        raven_rt::console_println!("vfsd: pinned-link ok");

        // R05 absolute symlink: the target re-resolves from the root.
        let absolute = open(&client, "file:/pinned-abs-link", READ)?;
        let mut abs_magic = [0u8; 4];
        let abs_len = client
            .read(absolute, 0, &mut abs_magic)
            .map_err(|error| alloc::format!("pinned abs read: {}", error.description()))?;
        let _ = client.close(absolute);
        if &abs_magic[..abs_len] != b"\x7fELF" {
            return Err("pinned absolute symlink did not resolve the ELF".to_string());
        }
        raven_rt::console_println!("vfsd: pinned-abs-link ok");

        // R05 mount-root `..`: cross from the ramfs mount back to `/` and walk `/usr/libexec/initfsd`.
        raven_rt::fs::mkdir("/tmp/pinned-mnt", 0o755)
            .map_err(|error| alloc::format!("mkdir pinned-mnt: {}", error.description()))?;
        raven_rt::fs::mount("/tmp/pinned-mnt", "ramfs:")
            .map_err(|error| alloc::format!("mount pinned-mnt: {}", error.description()))?;
        let dotdot = open(&client, "file:/tmp/pinned-mnt/../../usr/libexec/initfsd", READ)?;
        let mut dot_magic = [0u8; 4];
        let dot_len = client
            .read(dotdot, 0, &mut dot_magic)
            .map_err(|error| alloc::format!("pinned dotdot read: {}", error.description()))?;
        let _ = client.close(dotdot);
        raven_rt::fs::umount("/tmp/pinned-mnt")
            .map_err(|error| alloc::format!("umount pinned-mnt: {}", error.description()))?;
        if &dot_magic[..dot_len] != b"\x7fELF" {
            return Err("pinned mount-root .. did not resolve the ELF".to_string());
        }
        raven_rt::console_println!("vfsd: pinned-dotdot ok");

        // names/resolve: 255-byte component / >256-byte path through the captured OPEN_AT,
        // 256-byte component refused by the kernel, and 32/33-link expansion bounds.
        let long = alloc::vec![b'a'; 255];
        let mut long_path = b"file:/tmp/".to_vec();
        long_path.extend_from_slice(&long);
        let long_file = client
            .open_at(Handle::NONE, WRITE | CREATE, 0o644, &long_path)
            .map_err(|error| alloc::format!("long path open: {}", error.description()))?;
        client
            .write(long_file, 0, b"long")
            .map_err(|error| alloc::format!("long path write: {}", error.description()))?;
        let _ = client.close(long_file);
        let too_long = alloc::vec![b'b'; 256];
        let mut bad_path = b"file:/tmp/".to_vec();
        bad_path.extend_from_slice(&too_long);
        if client.open_at(Handle::NONE, WRITE | CREATE, 0o644, &bad_path)
            != Err(Errno::ENAMETOOLONG)
        {
            return Err("256-byte component accepted".to_string());
        }
        for index in 0..32 {
            let name = alloc::format!("/tmp/m{index}");
            let target = if index == 31 {
                String::from("/usr/libexec/initfsd")
            } else {
                alloc::format!("m{}", index + 1)
            };
            raven_rt::fs::symlink(&name, &target)
                .map_err(|error| alloc::format!("link m{index}: {}", error.description()))?;
        }
        let chained = open(&client, "file:/tmp/m0", READ)?;
        let mut chain_magic = [0u8; 4];
        let chain_len = client
            .read(chained, 0, &mut chain_magic)
            .map_err(|error| alloc::format!("chain read: {}", error.description()))?;
        let _ = client.close(chained);
        if &chain_magic[..chain_len] != b"\x7fELF" {
            return Err("32-link chain did not resolve".to_string());
        }
        for index in 0..33 {
            let name = alloc::format!("/tmp/l{index}");
            let target = if index == 32 {
                String::from("/usr/libexec/initfsd")
            } else {
                alloc::format!("l{}", index + 1)
            };
            raven_rt::fs::symlink(&name, &target)
                .map_err(|error| alloc::format!("link l{index}: {}", error.description()))?;
        }
        if client.open("file:/tmp/l0", READ) != Err(Errno::ELOOP) {
            return Err("33-link chain was not ELOOP".to_string());
        }
        // R05 names/resolve: 4096-byte path, invalid UTF-8, `/link/../x`, a cross-mount
        // absolute link, a removed dirfd, and a dirfd/cwd held across a rename.
        let mut huge = b"file:/".to_vec();
        for _ in 0..2045 {
            huge.extend_from_slice(b"a/");
        }
        if huge.len() != 4096 {
            return Err(alloc::format!("huge path length {}", huge.len()));
        }
        match client.open_at(Handle::NONE, READ, 0, &huge) {
            Err(Errno::EINVAL) | Err(Errno::ENAMETOOLONG) => {}
            other => return Err(alloc::format!("4096-byte path result {other:?}")),
        }

        raven_rt::fs::mkdir("/tmp/bytes", 0o755)
            .map_err(|error| alloc::format!("mkdir bytes: {}", error.description()))?;
        const BAD: &[u8] = b"file:/tmp/bytes/bad-\xff";
        let bad = client
            .open_at(Handle::NONE, WRITE | CREATE, 0o644, BAD)
            .map_err(|error| alloc::format!("byte create: {}", error.description()))?;
        client
            .write(bad, 0, b"byte")
            .map_err(|error| alloc::format!("byte write: {}", error.description()))?;
        let _ = client.close(bad);
        let entries = raven_rt::fs::read_dir_bytes("file:/tmp/bytes")
            .map_err(|error| alloc::format!("byte readdir: {}", error.description()))?;
        if !entries.iter().any(|entry| entry.name == b"bad-\xff") {
            return Err("invalid UTF-8 name missing from read_dir_bytes".to_string());
        }
        if read_file_bytes(&client, BAD)? != b"byte" {
            return Err("invalid UTF-8 name did not read back".to_string());
        }
        let tmp_dir = open(&client, "file:/tmp/bytes", READ)?;
        call_status(&client, tmp_dir, Call::Unlink { path: b"bad-\xff" })
            .map_err(|error| alloc::format!("byte unlink: {}", error.description()))?;
        let _ = client.close(tmp_dir);

        raven_rt::fs::mkdir("/tmp/rd", 0o755)
            .map_err(|error| alloc::format!("mkdir rd: {}", error.description()))?;
        raven_rt::fs::mkdir("/tmp/rd/sub", 0o755)
            .map_err(|error| alloc::format!("mkdir rd/sub: {}", error.description()))?;
        write_file(&client, "file:/tmp/rd/x", b"top")?;
        write_file(&client, "file:/tmp/rd/sub/x", b"sub")?;
        raven_rt::fs::symlink("/tmp/rd/link", "sub")
            .map_err(|error| alloc::format!("symlink rd: {}", error.description()))?;
        if read_file(&client, "file:/tmp/rd/link/../x")? != b"top" {
            return Err("link/../x did not resolve lexically".to_string());
        }
        raven_rt::fs::symlink("/tmp/rd/cross", "/etc/mounts")
            .map_err(|error| alloc::format!("symlink cross: {}", error.description()))?;
        let mounts_via_link = read_file(&client, "file:/tmp/rd/cross")?;
        if !mounts_via_link.windows(6).any(|window| window == b"tmpfs:") {
            return Err("cross-mount link did not read initfs".to_string());
        }
        raven_rt::fs::mkdir("/tmp/gone", 0o755)
            .map_err(|error| alloc::format!("mkdir gone: {}", error.description()))?;
        let gone = open(&client, "file:/tmp/gone", READ)?;
        raven_rt::fs::rmdir("/tmp/gone")
            .map_err(|error| alloc::format!("rmdir gone: {}", error.description()))?;
        if client.open_at(gone, READ, 0, b"x") != Err(Errno::ENOENT) {
            return Err("removed dirfd still resolves".to_string());
        }
        let _ = client.close(gone);

        raven_rt::fs::mkdir("/tmp/ren-a", 0o755)
            .map_err(|error| alloc::format!("mkdir ren-a: {}", error.description()))?;
        raven_rt::fs::mkdir("/tmp/ren-a/child", 0o755)
            .map_err(|error| alloc::format!("mkdir ren-a/child: {}", error.description()))?;
        write_file(&client, "file:/tmp/ren-a/child/f", b"ren")?;
        let ren = open(&client, "file:/tmp/ren-a", READ)?;
        raven_rt::fs::rename("/tmp/ren-a", "/tmp/ren-b")
            .map_err(|error| alloc::format!("rename ren: {}", error.description()))?;
        let child = client
            .open_at(ren, READ, 0, b"child/f")
            .map_err(|error| alloc::format!("ren dirfd: {}", error.description()))?;
        let mut ren_data = [0u8; 8];
        let ren_len = client
            .read(child, 0, &mut ren_data)
            .map_err(|error| alloc::format!("ren read: {}", error.description()))?;
        let _ = client.close(child);
        if &ren_data[..ren_len] != b"ren" {
            return Err("renamed dirfd bytes".to_string());
        }
        client
            .set_cwd(ren)
            .map_err(|error| alloc::format!("ren set cwd: {}", error.description()))?;
        let via_cwd = client
            .open_at(Handle::NONE, READ, 0, b"child/f")
            .map_err(|error| alloc::format!("ren cwd: {}", error.description()))?;
        let ren_len = client
            .read(via_cwd, 0, &mut ren_data)
            .map_err(|error| alloc::format!("ren cwd read: {}", error.description()))?;
        let _ = client.close(via_cwd);
        if &ren_data[..ren_len] != b"ren" {
            return Err("renamed cwd bytes".to_string());
        }
        let mut cwd_buf = [0u8; 64];
        let cwd_len = client
            .get_cwd(&mut cwd_buf)
            .map_err(|error| alloc::format!("ren getcwd: {}", error.description()))?;
        if &cwd_buf[..cwd_len] != b"/tmp/ren-b" {
            return Err(alloc::format!("ren getcwd {:?}", &cwd_buf[..cwd_len]));
        }
        let reset = open(&client, "file:/", READ)?;
        client
            .set_cwd(reset)
            .map_err(|error| alloc::format!("ren reset cwd: {}", error.description()))?;
        let _ = client.close(ren);

        // Step count: a depth-d normal path uses d CHILD legs and one OPEN_FINAL.
        for path in [
            "/tmp/deep",
            "/tmp/deep/a",
            "/tmp/deep/a/b",
            "/tmp/deep/a/b/c",
        ] {
            raven_rt::fs::mkdir(path, 0o755)
                .map_err(|error| alloc::format!("mkdir {path}: {}", error.description()))?;
        }
        write_file(&client, "file:/tmp/deep/a/b/c/f", b"deep")?;
        if read_file(&client, "file:/tmp/deep/a/b/c/f")? != b"deep" {
            return Err("deep path bytes".to_string());
        }

        raven_rt::console_println!("vfsd: names/resolve ok");

        // names/flags: exclusive create, nofollow, and requires-dir on a regular file.
        let flag = open(&client, "file:/tmp/flag", WRITE | CREATE | EXCL)?;
        let _ = client.close(flag);
        if client.open("file:/tmp/flag", WRITE | CREATE | EXCL) != Err(Errno::EEXIST) {
            return Err("exclusive create did not return EEXIST".to_string());
        }
        raven_rt::fs::symlink("/tmp/flag-link", "flag")
            .map_err(|error| alloc::format!("flag link: {}", error.description()))?;
        if client.open("file:/tmp/flag-link", READ | NOFOLLOW) != Err(Errno::ELOOP) {
            return Err("nofollow link did not return ELOOP".to_string());
        }
        if client.open("file:/tmp/flag", READ | DIRECTORY) != Err(Errno::ENOTDIR) {
            return Err("directory flag on file did not return ENOTDIR".to_string());
        }
        // R05 names/flags: a dangling link with O_CREAT|O_EXCL is EEXIST and creates nothing;
        // a trailing-slash regular file with O_TRUNC is ENOTDIR before truncation.
        raven_rt::fs::symlink("/tmp/dangle", "/tmp/absent")
            .map_err(|error| alloc::format!("symlink dangle: {}", error.description()))?;
        if client.open("file:/tmp/dangle", WRITE | CREATE | EXCL) != Err(Errno::EEXIST) {
            return Err("dangling exclusive create was not EEXIST".to_string());
        }
        if client.open("file:/tmp/absent", READ) != Err(Errno::ENOENT) {
            return Err("dangling exclusive create created its target".to_string());
        }
        write_file(&client, "file:/tmp/trunc", b"keep")?;
        if client.open("file:/tmp/trunc/", WRITE | TRUNC) != Err(Errno::ENOTDIR) {
            return Err("regular/ + TRUNC was not ENOTDIR".to_string());
        }
        if read_file(&client, "file:/tmp/trunc")? != b"keep" {
            return Err("regular/ + TRUNC changed the bytes".to_string());
        }
        raven_rt::console_println!("vfsd: names/flags ok");

        // VF-12: an open description is a live mount lease; unmount must stay EBUSY until the
        // last close.
        let leaser = open(&client, "file:/tmp/lease", WRITE | CREATE)?;
        client
            .write(leaser, 0, b"lease")
            .map_err(|error| alloc::format!("lease write: {}", error.description()))?;
        match raven_rt::fs::umount("/tmp") {
            Err(Errno::EBUSY) => {}
            _ => return Err("umount with an open lease did not return EBUSY".to_string()),
        }
        let _ = client.close(leaser);
        raven_rt::fs::umount("/tmp")
            .map_err(|error| alloc::format!("lease umount: {}", error.description()))?;
        raven_rt::console_println!("vfsd: umount-busy ok");
        // R05 names/mount + restricted root: remount /tmp, build a jail, chroot, and prove the
        // pinned root clamps `..` and dirfd escapes.
        raven_rt::fs::mount("/tmp", "tmpfs:")
            .map_err(|error| alloc::format!("cred mount: {}", error.description()))?;
        raven_rt::fs::mkdir("/tmp/slow", 0o755)
            .map_err(|error| alloc::format!("mkdir slow: {}", error.description()))?;
        raven_rt::fs::mount("/tmp/slow", "slowfs:")
            .map_err(|error| alloc::format!("mount slowfs: {}", error.description()))?;
        maps_admit(&client, &initfs)?;
        maps_identity(&client)?;
        maps_lifetime_slow(&client, &initfs)?;
        raven_rt::fs::mkdir("/tmp/jail", 0o755)
            .map_err(|error| alloc::format!("mkdir jail: {}", error.description()))?;
        write_file(&client, "file:/tmp/jail/inside", b"inside")?;
        raven_rt::fs::mkdir("/tmp/jail/sub", 0o755)
            .map_err(|error| alloc::format!("mkdir sub: {}", error.description()))?;
        write_file(&client, "file:/tmp/jail/sub/f", b"sub")?;
        raven_rt::proc::chroot("/tmp/jail")
            .map_err(|error| alloc::format!("chroot: {}", error.description()))?;
        let mut cwd_buf = [0u8; 16];
        let cwd_len = client
            .get_cwd(&mut cwd_buf)
            .map_err(|error| alloc::format!("jail getcwd: {}", error.description()))?;
        if &cwd_buf[..cwd_len] != b"/" {
            return Err(alloc::format!("jail getcwd {:?}", &cwd_buf[..cwd_len]));
        }
        if read_file(&client, "file:/inside")? != b"inside" {
            return Err("jail absolute open failed".to_string());
        }
        if read_file(&client, "file:/../inside")? != b"inside" {
            return Err("jail dotdot clamp failed".to_string());
        }
        if client.open("file:/../../etc/mounts", READ) != Err(Errno::ENOENT) {
            return Err("jail absolute escape was not ENOENT".to_string());
        }
        let sub = open(&client, "file:/sub", READ)?;
        let via_sub = client
            .open_at(sub, READ, 0, b"../inside")
            .map_err(|error| alloc::format!("jail dirfd clamp: {}", error.description()))?;
        let mut clamp_data = [0u8; 8];
        let clamp_len = client
            .read(via_sub, 0, &mut clamp_data)
            .map_err(|error| alloc::format!("jail dirfd read: {}", error.description()))?;
        let _ = client.close(via_sub);
        if &clamp_data[..clamp_len] != b"inside" {
            return Err("jail dirfd `..` did not clamp".to_string());
        }
        if client.open_at(sub, READ, 0, b"../../etc/mounts") != Err(Errno::ENOENT) {
            return Err("jail dirfd escape was not ENOENT".to_string());
        }
        let _ = client.close(sub);
        raven_rt::console_println!("vfsd: restricted-root ok");

        // Credential fixture, created as root inside the jail. The lifetime files are created
        // here, before the credential switch, so the later non-root probe can read them.
        let lifetime_root = open(&client, "file:/", READ)?;
        write_file(&client, "file:/lifetime", b"lifetime")?;
        {
            let mut content = Vec::new();
            content.resize(2usize.saturating_mul(4096), 0x5a);
            for (index, byte) in content.iter_mut().enumerate() {
                *byte = u8::try_from(index % 251).unwrap_or(0);
            }
            write_file(&client, "file:/lifetime-split", &content)?;
        }
        write_file(&client, "file:/eof-bus", &[0x5a; 4096])?;
        set_path_mode(&client, lifetime_root, b"/lifetime", 0o644)?;
        set_path_mode(&client, lifetime_root, b"/lifetime-split", 0o644)?;
        set_path_mode(&client, lifetime_root, b"/eof-bus", 0o644)?;
        let _ = client.close(lifetime_root);
        write_file(&client, "file:/cred-root", b"root")?;
        write_file(&client, "file:/cred-own", b"own")?;
        write_file(&client, "file:/cred-target", b"target")?;
        write_file(&client, "file:/cred-g200", b"g200")?;
        write_file(&client, "file:/cred-g300", b"g300")?;
        write_file(&client, "file:/cred-g400", b"g400")?;
        write_file(&client, "file:/ro", b"readonly")?;
        write_file(&client, "file:/real", b"real")?;
        write_file(&client, "file:/real-group", b"rg")?;
        raven_rt::fs::symlink("/cred-link", "cred-target")
            .map_err(|error| alloc::format!("cred link: {}", error.description()))?;
        raven_rt::fs::symlink("/dangle", "/absent")
            .map_err(|error| alloc::format!("cred dangle: {}", error.description()))?;
        let root = open(&client, "file:/", READ)?;
        set_path_mode(&client, root, b"/cred-root", 0o600)?;
        set_path_mode(&client, root, b"/ro", 0o444)?;
        set_path_owner(&client, root, b"/cred-own", 1000, 100)?;
        set_path_mode(&client, root, b"/cred-own", 0o600)?;
        set_path_owner(&client, root, b"/cred-target", 1000, 100)?;
        set_path_mode(&client, root, b"/cred-target", 0o600)?;
        set_path_owner(&client, root, b"/cred-g200", 2000, 200)?;
        set_path_mode(&client, root, b"/cred-g200", 0o640)?;
        set_path_owner(&client, root, b"/cred-g300", 2000, 300)?;
        set_path_mode(&client, root, b"/cred-g300", 0o640)?;
        set_path_owner(&client, root, b"/cred-g400", 2000, 400)?;
        set_path_mode(&client, root, b"/cred-g400", 0o640)?;
        set_path_mode(&client, root, b"/real", 0o600)?;
        set_path_owner(&client, root, b"/real-group", 0, 500)?;
        set_path_mode(&client, root, b"/real-group", 0o640)?;

        // access(2) uses the real ids: a process with real uid 1000 and effective uid 0 is
        // denied on a root-only file, while chmod (an effective-id operation) succeeds.
        raven_rt::proc::setresuid_ex(1000, 0, 0)
            .map_err(|error| alloc::format!("setresuid_ex: {}", error.description()))?;
        if !matches!(
            call_status(
                &client,
                root,
                Call::Access {
                    mode: 4,
                    path: b"/real",
                },
            ),
            Err(Errno::EACCES)
        ) {
            return Err("access used effective uid instead of real uid".to_string());
        }
        call_status(
            &client,
            root,
            Call::Chmod {
                mode: 0o600,
                path: b"/real",
            },
        )
        .map_err(|error| alloc::format!("effective-root chmod: {}", error.description()))?;
        raven_rt::proc::setresuid_ex(0, 0, 0)
            .map_err(|error| alloc::format!("restore uid: {}", error.description()))?;

        // Real gid, supplementary groups and effective gid are distinct for access and open.
        // Keep the real uid non-root so the real-id access matrix applies.
        raven_rt::proc::setresuid_ex(1000, 0, 0)
            .map_err(|error| alloc::format!("gid-test uid: {}", error.description()))?;
        raven_rt::proc::setgroups(&[200])
            .map_err(|error| alloc::format!("setgroups: {}", error.description()))?;
        raven_rt::proc::setresgid_ex(1000, 0, 0)
            .map_err(|error| alloc::format!("setresgid_ex: {}", error.description()))?;
        if !matches!(
            call_status(
                &client,
                root,
                Call::Access {
                    mode: 4,
                    path: b"/real-group",
                },
            ),
            Err(Errno::EACCES)
        ) {
            return Err("access used effective gid instead of real gid".to_string());
        }
        call_status(
            &client,
            root,
            Call::Access {
                mode: 4,
                path: b"/cred-g200",
            },
        )
        .map_err(|error| alloc::format!("supplementary access: {}", error.description()))?;
        if !matches!(
            call_status(
                &client,
                root,
                Call::Access {
                    mode: 4,
                    path: b"/cred-g300",
                },
            ),
            Err(Errno::EACCES)
        ) {
            return Err("access ignored the supplementary group set".to_string());
        }
        raven_rt::proc::setresgid_ex(0, 0, 0)
            .map_err(|error| alloc::format!("restore gid: {}", error.description()))?;
        raven_rt::proc::setresuid_ex(0, 0, 0)
            .map_err(|error| alloc::format!("restore gid-test uid: {}", error.description()))?;

        raven_rt::proc::setgroups(&[200, 300])
            .map_err(|error| alloc::format!("setgroups two: {}", error.description()))?;
        raven_rt::proc::setresgid(1000)
            .map_err(|error| alloc::format!("setresgid: {}", error.description()))?;
        raven_rt::proc::setresuid(1000)
            .map_err(|error| alloc::format!("setresuid: {}", error.description()))?;

        // Denied: root-owned mode 0600, root-only bytes.
        if !matches!(
            call_status(
                &client,
                root,
                Call::Access {
                    mode: 4,
                    path: b"/cred-root",
                },
            ),
            Err(Errno::EACCES)
        ) {
            return Err("non-root access to a root-only file succeeded".to_string());
        }
        if client.open("file:/cred-root", WRITE) != Err(Errno::EACCES) {
            return Err("non-root write-only open succeeded".to_string());
        }
        if read_file(&client, "file:/ro")? != b"readonly" {
            return Err("read-only file changed".to_string());
        }
        if client.open("file:/ro", WRITE) != Err(Errno::EACCES) {
            return Err("write-only open of a 0444 file succeeded".to_string());
        }
        // Group bits: both supplementary groups read, a non-member group does not.
        for (path, expected) in [
            ("/cred-g200", true),
            ("/cred-g300", true),
            ("/cred-g400", false),
        ] {
            let allowed = call_status(
                &client,
                root,
                Call::Access {
                    mode: 4,
                    path: path.as_bytes(),
                },
            )
            .is_ok();
            if allowed != expected {
                return Err(alloc::format!("group access {path} -> {allowed}"));
            }
        }
        let g200 = open(&client, "file:/cred-g200", READ)?;
        let _ = client.close(g200);

        // Owner operations and the explicit/NOW/OMIT timestamp split.
        let own = open(&client, "file:/cred-own", READ | WRITE)?;
        call_status(
            &client,
            own,
            Call::Fchown {
                uid: u32::MAX,
                gid: u32::MAX,
            },
        )
        .map_err(|error| alloc::format!("owner fchown: {}", error.description()))?;
        if !matches!(
            call_status(
                &client,
                own,
                Call::Fchown {
                    uid: 0,
                    gid: u32::MAX,
                },
            ),
            Err(Errno::EPERM)
        ) {
            return Err("owner chown to root was not EPERM".to_string());
        }
        if !matches!(
            call_status(
                &client,
                own,
                Call::Fchown {
                    uid: u32::MAX,
                    gid: 400,
                },
            ),
            Err(Errno::EPERM)
        ) {
            return Err("owner chown to a foreign group was not EPERM".to_string());
        }
        call_status(
            &client,
            own,
            Call::Fchown {
                uid: u32::MAX,
                gid: 200,
            },
        )
        .map_err(|error| alloc::format!("owner group chown: {}", error.description()))?;
        set_path_mode(&client, root, b"/cred-own", 0o640)?;
        let stat = call_lstat(&client, root, b"/cred-own")?;
        if stat.mode & 0o777 != 0o640 || stat.gid != 200 {
            return Err(alloc::format!(
                "owner metadata mode={:o} gid={}",
                stat.mode & 0o777,
                stat.gid
            ));
        }
        call_status(
            &client,
            root,
            Call::Utimens {
                path: b"/cred-own",
                atime: SetTime::Set(1000),
                mtime: SetTime::Set(2000),
                follow: true,
            },
        )
        .map_err(|error| alloc::format!("explicit utimens: {}", error.description()))?;
        let stat = call_lstat(&client, root, b"/cred-own")?;
        if (stat.atime, stat.mtime) != (1000, 2000) {
            return Err(alloc::format!(
                "explicit times {} {}",
                stat.atime,
                stat.mtime
            ));
        }
        call_status(
            &client,
            root,
            Call::Utimens {
                path: b"/cred-own",
                atime: SetTime::Now,
                mtime: SetTime::Now,
                follow: true,
            },
        )
        .map_err(|error| alloc::format!("now utimens: {}", error.description()))?;
        let stat = call_lstat(&client, root, b"/cred-own")?;
        if stat.atime <= 2000 || stat.mtime <= 2000 {
            return Err(alloc::format!("now times {} {}", stat.atime, stat.mtime));
        }
        let now_atime = stat.atime;
        call_status(
            &client,
            root,
            Call::Utimens {
                path: b"/cred-own",
                atime: SetTime::Omit,
                mtime: SetTime::Set(3000),
                follow: true,
            },
        )
        .map_err(|error| alloc::format!("omit utimens: {}", error.description()))?;
        let stat = call_lstat(&client, root, b"/cred-own")?;
        if stat.atime != now_atime || stat.mtime != 3000 {
            return Err(alloc::format!("omit times {} {}", stat.atime, stat.mtime));
        }

        // Denied ownership/time changes on a root-owned file leave it untouched.
        let before = call_lstat(&client, root, b"/cred-root")?;
        for call in [
            Call::Chown {
                uid: 1000,
                gid: u32::MAX,
                path: b"/cred-root",
            },
            Call::Chmod {
                mode: 0o666,
                path: b"/cred-root",
            },
            Call::Utimens {
                path: b"/cred-root",
                atime: SetTime::Set(1),
                mtime: SetTime::Set(2),
                follow: true,
            },
        ] {
            let denied = call_status(&client, root, call);
            if !matches!(denied, Err(Errno::EPERM) | Err(Errno::EACCES)) {
                return Err(alloc::format!("root-owned mutation: {denied:?}"));
            }
        }
        if !matches!(
            call_status(
                &client,
                root,
                Call::Utimens {
                    path: b"/cred-root",
                    atime: SetTime::Now,
                    mtime: SetTime::Now,
                    follow: true,
                },
            ),
            Err(Errno::EACCES)
        ) {
            return Err("now-utimens on a root-only file was not EACCES".to_string());
        }
        let after = call_lstat(&client, root, b"/cred-root")?;
        if (
            before.uid,
            before.gid,
            before.mode,
            before.atime,
            before.mtime,
        ) != (after.uid, after.gid, after.mode, after.atime, after.mtime)
        {
            return Err("denied mutation changed the root-owned file".to_string());
        }

        // lchown changes the link; chown follows it to the target.
        let link_before = call_lstat(&client, root, b"/cred-link")?;
        if link_before.uid != 0 {
            return Err(alloc::format!("link uid {}", link_before.uid));
        }
        if !matches!(
            call_status(
                &client,
                root,
                Call::Lchown {
                    uid: 1000,
                    gid: u32::MAX,
                    path: b"cred-link",
                },
            ),
            Err(Errno::EPERM)
        ) {
            return Err("non-owner lchown was not EPERM".to_string());
        }
        call_status(
            &client,
            root,
            Call::Chown {
                uid: 1000,
                gid: u32::MAX,
                path: b"cred-link",
            },
        )
        .map_err(|error| alloc::format!("follow chown link: {}", error.description()))?;
        let link_after = call_lstat(&client, root, b"/cred-link")?;
        let target_after = call_lstat(&client, root, b"/cred-target")?;
        if link_after.uid != 0 || target_after.uid != 1000 {
            return Err(alloc::format!(
                "lchown/chown link uid={} target uid={}",
                link_after.uid,
                target_after.uid
            ));
        }

        // A failed forwarding attempt must not taint the next request's stamp.
        if !matches!(
            call_status(
                &client,
                Handle(1_000_000),
                Call::Fchown {
                    uid: u32::MAX,
                    gid: u32::MAX,
                },
            ),
            Err(Errno::EBADF)
        ) {
            return Err("invalid handle did not return EBADF".to_string());
        }
        call_status(
            &client,
            own,
            Call::Utimens {
                path: b"/cred-own",
                atime: SetTime::Now,
                mtime: SetTime::Now,
                follow: true,
            },
        )
        .map_err(|error| alloc::format!("post-failure owner utimens: {}", error.description()))?;
        if !matches!(
            call_status(
                &client,
                root,
                Call::Utimens {
                    path: b"/cred-root",
                    atime: SetTime::Now,
                    mtime: SetTime::Now,
                    follow: true,
                },
            ),
            Err(Errno::EACCES)
        ) {
            return Err("post-failure root utimens was not denied".to_string());
        }
        let _ = client.close(own);
        let _ = client.close(root);
        raven_rt::console_println!("vfsd: names/credentials ok");
        maps_attach(&client)?;
        maps_lifetime(&client)?;
        maps_eof_bus(&client)?;
        Ok(())
    }

    /// Retain the accepted VF12 root-stream/pivot checks before the R05 rooted-process rows.
    fn mount_streams(client: &Client) -> Result<(), String> {
        let old_root = open(client, "file:/", READ)?;
        let mut first = [0u8; 1024];
        let first_len = client
            .read(old_root, 0, &mut first)
            .map_err(|error| alloc::format!("read old root: {}", error.description()))?;
        if first_len < 16 {
            return Err("old root returned a short record".to_string());
        }
        let record_len = (16 + usize::from(first[9]) + 7) & !7;
        if record_len > first_len {
            return Err("old root record is incomplete".to_string());
        }
        let mut short = [0u8; 8];
        if client.seek(old_root, 0, 0).is_err() {
            return Err("root stream rewind failed".to_string());
        }
        match client.read(old_root, 0, &mut short) {
            Err(Errno::EINVAL) => {}
            _ => return Err("a too-small first record buffer was accepted".to_string()),
        }
        if client.seek(old_root, record_len as i64, 0).is_err() {
            return Err("root stream seek failed".to_string());
        }
        let mut unaligned = [0u8; 1024];
        match client.pread(old_root, 1, &mut unaligned) {
            Err(Errno::EINVAL) => {}
            _ => return Err("a nonboundary root cookie was accepted".to_string()),
        }
        raven_rt::console_println!("vfsd: root-stream ok");
        raven_rt::fs::mount("/extra", "ramfs:")
            .map_err(|error| alloc::format!("extra mount: {}", error.description()))?;
        raven_rt::fs::mount("/", "ramfs:")
            .map_err(|error| alloc::format!("pivot: {}", error.description()))?;
        let mut old = first[..record_len].to_vec();
        let mut rest = [0u8; 1024];
        loop {
            let length = client
                .read(old_root, 0, &mut rest)
                .map_err(|error| alloc::format!("read old root tail: {}", error.description()))?;
            if length == 0 {
                break;
            }
            old.extend_from_slice(&rest[..length]);
        }
        let mut old_names = Vec::new();
        for entry in DirEntryIter::new(&old) {
            let entry = entry.map_err(|_| "bad old root record".to_string())?;
            old_names.push(
                String::from_utf8(entry.name.to_vec())
                    .map_err(|_| "non-UTF-8 old root name".to_string())?,
            );
        }
        for expected in ["bin", "etc", "tmp"] {
            if old_names
                .iter()
                .filter(|name| name.as_str() == expected)
                .count()
                != 1
            {
                return Err(alloc::format!("old root name {expected} changed"));
            }
        }
        if old_names.iter().any(|name| name == "extra") {
            return Err("old root stream picked up a later mount".to_string());
        }
        if client.seek(old_root, 0, 0).is_err() {
            return Err("root stream rewind failed".to_string());
        }
        let mut replay = [0u8; 1024];
        let replay_len = client
            .read(old_root, 0, &mut replay)
            .map_err(|error| alloc::format!("replay old root: {}", error.description()))?;
        if replay_len < record_len || replay[..record_len] != first[..record_len] {
            return Err("root stream rewind changed the first record".to_string());
        }
        let new_names = directory(client, "file:/")?;
        if new_names.iter().any(|name| name == "bin") {
            return Err("new root still shows the old provider".to_string());
        }
        if !new_names.iter().any(|name| name == "tmp") {
            return Err("new root lost the direct mount name".to_string());
        }
        let _ = client.close(old_root);
        raven_rt::console_println!("vfsd: pivot-stream ok");
        // The assembled probe continues with R05/R06 tests that need the initfs namespace.
        // Restore only after every old/new-root assertion and descriptor close above.
        raven_rt::fs::mount("/", "initfs:")
            .map_err(|error| alloc::format!("restore root: {}", error.description()))?;
        raven_rt::fs::umount("/extra")
            .map_err(|error| alloc::format!("extra umount: {}", error.description()))?;
        refs(client, "final")?;
        Ok(())
    }

    fn rooted_mount(client: &Client, initfs: &Initfs<'_>) -> Result<(), String> {
        raven_rt::fs::mount("/tmp/root-origin", "ramfs:")
            .map_err(|error| alloc::format!("root origin mount: {}", error.description()))?;
        raven_rt::fs::mkdir("/tmp/root-origin/root-before", 0o755)
            .map_err(|error| alloc::format!("root origin mkdir: {}", error.description()))?;
        write_file(
            client,
            "file:/tmp/root-origin/root-before/inside",
            b"root-held",
        )?;
        let ready = open(client, "ramfs:/root-ready", READ | WRITE | CREATE | TRUNC)?;
        let go = open(client, "ramfs:/root-go", READ | WRITE | CREATE | TRUNC)?;
        let child = spawn(
            initfs,
            "/usr/libexec/slow-client",
            &SpawnOptions {
                args: &["/usr/libexec/slow-client", "root-anchor"],
                env: &[],
            },
        )
        .map_err(|error| alloc::format!("root origin child: {error:?}"))?;
        wait_anchor_flag(client, ready, b'1')?;
        raven_rt::fs::rename(
            "/tmp/root-origin/root-before",
            "/tmp/root-origin/root-after",
        )
        .map_err(|error| alloc::format!("root origin rename: {}", error.description()))?;
        if raven_rt::fs::umount("/tmp/root-origin") != Err(Errno::EBUSY) {
            return Err("renamed process root did not hold origin mount".to_string());
        }
        client
            .pwrite(go, 0, b"1")
            .map_err(|error| alloc::format!("root origin verify: {}", error.description()))?;
        wait_anchor_flag(client, ready, b'2')?;
        if raven_rt::fs::umount("/tmp/root-origin") != Err(Errno::EBUSY) {
            return Err("live renamed process root lost origin mount".to_string());
        }
        client
            .pwrite(go, 0, b"2")
            .map_err(|error| alloc::format!("root origin release: {}", error.description()))?;
        let code = raven_rt::sys::proc_wait(child)
            .map_err(|error| alloc::format!("root origin wait: {}", error.description()))?;
        let _ = raven_rt::handle_close(child);
        let _ = client.close(ready);
        let _ = client.close(go);
        if code != 0 {
            return Err(alloc::format!("root origin child exit={code}"));
        }
        for _ in 0..128 {
            match raven_rt::fs::umount("/tmp/root-origin") {
                Ok(()) => {
                    raven_rt::console_println!("vfsd: renamed-process-root ok");
                    return Ok(());
                }
                Err(Errno::EBUSY) => raven_rt::yield_now(),
                Err(error) => {
                    return Err(alloc::format!(
                        "root origin unmount: {}",
                        error.description()
                    ));
                }
            }
        }
        Err("root origin retained after child retirement".to_string())
    }

    fn wait_anchor_flag(client: &Client, handle: Handle, expected: u8) -> Result<(), String> {
        for _ in 0..4000 {
            let mut byte = [0u8; 1];
            let len = client
                .pread(handle, 0, &mut byte)
                .map_err(|error| alloc::format!("anchor flag read: {}", error.description()))?;
            if len == 1 && byte[0] == expected {
                return Ok(());
            }
            raven_rt::yield_now();
        }
        Err(alloc::format!("anchor handshake did not reach {expected}"))
    }

    /// A mapping alone retains its mount of origin after both public handles close.
    fn map_origin_mount(client: &Client) -> Result<(), String> {
        const PAGE: usize = 4096;
        const MOUNT: &str = "/tmp/map-origin";
        raven_rt::fs::mount(MOUNT, "ramfs:")
            .map_err(|error| alloc::format!("map origin mount: {}", error.description()))?;
        write_file(client, "file:/tmp/map-origin/map-held", &[0x6d; PAGE])?;
        let file = open(client, "file:/tmp/map-origin/map-held", READ)?;
        let (grant, _) = mmap_attach(client, file, PAGE as u64, false)?;
        let address = raven_rt::sys::map_object(grant, 0, PAGE, prot::READ, false)
            .map_err(|error| alloc::format!("map origin map: {}", error.description()))?;
        client
            .close(file)
            .map_err(|error| alloc::format!("map origin fd close: {}", error.description()))?;
        raven_rt::sys::handle_close(grant)
            .map_err(|error| alloc::format!("map origin grant close: {}", error.description()))?;
        for _ in 0..32 {
            match raven_rt::fs::umount(MOUNT) {
                Err(Errno::EBUSY) => {}
                Err(error) => {
                    return Err(alloc::format!("map origin busy: {}", error.description()));
                }
                Ok(()) => return Err("map origin unmounted while mapping remained".to_string()),
            }
        }
        expect_byte(address, 0x6d, "map origin late fault")?;
        raven_rt::sys::unmap(Handle::SELF_PROC, address, PAGE)
            .map_err(|error| alloc::format!("map origin unmap: {}", error.description()))?;
        // Last-close notifications are deferred to the broker's receive loop.
        // Bound the protocol drain, not a sleep or a raised guest timeout.
        for _ in 0..128 {
            match raven_rt::fs::umount(MOUNT) {
                Ok(()) => {
                    raven_rt::console_println!("vfsd: map-origin-mount ok");
                    return Ok(());
                }
                Err(Errno::EBUSY) => raven_rt::yield_now(),
                Err(error) => {
                    return Err(alloc::format!(
                        "map origin release: {}",
                        error.description()
                    ));
                }
            }
        }
        Err("map origin retained after final unmap".to_string())
    }

    /// VF03 `maps/attach`: the live pager attachment carries exactly the open's rights.
    ///
    /// A read-only open attaches an object with `READ|MAP` and no `WRITE`; a writable open
    /// carries `WRITE` for a shared view. The deleted dormant cache is gone, so this is the one
    /// attachment path. A read-only object must reject a writable MAP before it can install a
    /// leaf, and the read mapping must expose the file bytes.
    fn maps_attach(client: &Client) -> Result<(), String> {
        const PAGE: usize = 4096;
        let path = "file:/cred-own";
        let original = b"own";
        write_file(client, path, original)?;

        // A read-only open attaches READ|MAP and no WRITE. A private writable mapping is COW:
        // the kernel may install a private leaf, but the file bytes must stay unchanged.
        let read_only = open(client, path, READ)?;
        let (object, rights) = mmap_attach(client, read_only, PAGE as u64, false)?;
        let needed = Rights::READ.union(Rights::MAP).0;
        if rights & needed != needed || rights & Rights::WRITE.0 != 0 {
            return Err(alloc::format!("read-only private mmap rights={rights:#x}"));
        }
        let address =
            raven_rt::sys::map_object(object, 0, PAGE, prot::READ | prot::WRITE, false)
                .map_err(|error| alloc::format!("private COW mmap: {}", error.description()))?;
        raven_rt::sys::copy_to_mapping(address, b"X");
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, address, PAGE);
        let _ = raven_rt::sys::handle_close(object);
        let _ = client.close(read_only);
        if read_file(client, path)? != original {
            return Err("private COW mapping modified the file".to_string());
        }

        // A shared writable mapping needs WRITE on the attached object, so the read-only
        // attachment must deny it. A shared read-only map is allowed.
        let read_only = open(client, path, READ)?;
        let (object, rights) = mmap_attach(client, read_only, PAGE as u64, true)?;
        if rights & Rights::WRITE.0 != 0 {
            return Err(alloc::format!("read-only shared mmap rights={rights:#x}"));
        }
        if raven_rt::sys::map_object(object, 0, PAGE, prot::READ | prot::WRITE, true).is_ok() {
            return Err("read-only pager object allowed a shared writable map".to_string());
        }
        let address = raven_rt::sys::map_object(object, 0, PAGE, prot::READ, true)
            .map_err(|error| alloc::format!("shared read mmap: {}", error.description()))?;
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, address, PAGE);
        let _ = raven_rt::sys::handle_close(object);
        let _ = client.close(read_only);

        // A writable open's shared attachment carries WRITE and admits the writable map.
        // The backing description must also be readable: the provider pager reads the bytes.
        let writable = open(client, path, READ | WRITE)?;
        let (object, rights) = mmap_attach(client, writable, PAGE as u64, true)?;
        if rights & Rights::WRITE.0 == 0 {
            return Err(alloc::format!("writable shared mmap rights={rights:#x}"));
        }
        let address = raven_rt::sys::map_object(object, 0, PAGE, prot::READ | prot::WRITE, true)
            .map_err(|error| alloc::format!("writable shared mmap: {}", error.description()))?;
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, address, PAGE);
        let _ = raven_rt::sys::handle_close(object);
        let _ = client.close(writable);
        raven_rt::console_println!("vfsd: maps/attach ok");
        Ok(())
    }

    /// VF07 `maps/admit`: exact grant admission before a lease and a kernel-only pager route.
    fn maps_admit(client: &Client, initfs: &Initfs<'_>) -> Result<(), String> {
        const PAGE: usize = 4096;
        let path = "file:/tmp/admit";
        write_file(client, path, &[0x41; 2 * PAGE])?;

        // EBADF: a write-only description has no read capability for a mapping.
        let write_only = open(client, path, WRITE)?;
        expect_mmap_errno(client, write_only, 0, PAGE as u64, false, Errno::EBADF)?;
        let _ = client.close(write_only);

        // ENODEV: a directory and a character device have no managed file pages.
        let directory = open(client, "file:/tmp", READ)?;
        expect_mmap_errno(client, directory, 0, PAGE as u64, false, Errno::ENODEV)?;
        let _ = client.close(directory);
        if let Ok(device) = client.open("file:/dev/null", READ | WRITE) {
            expect_mmap_errno(client, device, 0, PAGE as u64, false, Errno::ENODEV)?;
            let _ = client.close(device);
        }

        // EINVAL for zero length, misalignment and a window at EOF; EOVERFLOW for a grant
        // whose end cannot be represented.
        let read_only = open(client, path, READ)?;
        expect_mmap_errno(client, read_only, 0, 0, false, Errno::EINVAL)?;
        expect_mmap_errno(client, read_only, 1, PAGE as u64, false, Errno::EINVAL)?;
        expect_mmap_errno(
            client,
            read_only,
            PAGE as u64,
            !((PAGE as u64) - 1),
            false,
            Errno::EOVERFLOW,
        )?;

        // EACCES: a read-only backing grants no shared writable mapping. A private writable
        // mapping is COW and must leave the file bytes unchanged.
        let (read_object, rights) = mmap_attach_at(client, read_only, 0, PAGE as u64, true)?;
        if rights & Rights::WRITE.0 != 0 {
            return Err("read-only admission granted WRITE".to_string());
        }
        if raven_rt::sys::map_object(read_object, 0, PAGE, prot::READ | prot::WRITE, true).is_ok() {
            return Err("read-only object allowed a shared writable map".to_string());
        }
        let exec_request = FileMapRequest::new(0, PAGE as u64, false, PROT_READ | PROT_EXEC);
        let mut exec_encoded = [0u8; raven_proto_fs::FILE_MAP_LEN];
        exec_request
            .encode(&mut exec_encoded)
            .map_err(|_| "exec grant encode".to_string())?;
        let mut exec_reply = [0u8; 8];
        match client.call(read_only, &exec_encoded, &mut exec_reply) {
            Err(Errno::EACCES) => {}
            _ => return Err("executable grant was admitted".to_string()),
        }
        if raven_rt::sys::map_object(read_object, 0, PAGE, prot::READ | prot::EXEC, false).is_ok() {
            return Err("executable file map was admitted".to_string());
        }
        let (cow_object, _) = mmap_attach_at(client, read_only, 0, PAGE as u64, false)?;
        let cow = raven_rt::sys::map_object(cow_object, 0, PAGE, prot::READ | prot::WRITE, false)
            .map_err(|error| alloc::format!("admit private COW: {}", error.description()))?;
        raven_rt::sys::copy_to_mapping(cow, b"X");
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, cow, PAGE);
        let _ = raven_rt::sys::handle_close(cow_object);
        let _ = raven_rt::sys::handle_close(read_object);
        let _ = client.close(read_only);
        if read_file(client, path)? != [0x41; 2 * PAGE] {
            return Err("private COW changed the admitted file".to_string());
        }

        // A client CALL cannot construct a managed pager request: the kernel mints those with
        // scheme file id zero; a client OFD is nonzero.
        let client_file = open(client, path, READ)?;
        let mut pager_bytes = [0u8; raven_pager::PACKET_SIZE];
        PagerPacket::page_in(1, 0)
            .encode(&mut pager_bytes)
            .map_err(|_| "pager packet encode".to_string())?;
        let mut pager_reply = [0u8; 8];
        match client.call(client_file, &pager_bytes, &mut pager_reply) {
            Err(Errno::EPROTO) => {}
            _ => return Err("client-callable pager route was reachable".to_string()),
        }
        // Legacy opcode 23 is retired on the managed lane.
        let legacy = CallRequest::new(Call::Mmap {
            offset: 0,
            len: PAGE as u64,
            shared: false,
        });
        let mut legacy_bytes = [0u8; 64];
        let legacy_len = legacy
            .encode(&mut legacy_bytes)
            .map_err(|_| "legacy mmap encode".to_string())?;
        let mut legacy_reply = [0u8; 8];
        match client.call(client_file, &legacy_bytes[..legacy_len], &mut legacy_reply) {
            Err(Errno::ENOSYS) => {}
            _ => return Err("legacy Mmap was accepted".to_string()),
        }
        let _ = client.close(client_file);

        // A writable file's shared mapping starts read-only and may enable WRITE later under
        // the original ceiling. The store is visible through a second shared window.
        let mut shared_content = alloc::vec![0x22u8; 2 * PAGE];
        shared_content[PAGE..].fill(0x33);
        write_file(client, "file:/tmp/admit-shared", &shared_content)?;
        let writable = open(client, "file:/tmp/admit-shared", READ | WRITE)?;
        let (shared_object, _) = mmap_attach_at(client, writable, 0, (2 * PAGE) as u64, true)?;
        let shared = raven_rt::sys::map_object(shared_object, 0, 2 * PAGE, prot::READ, true)
            .map_err(|error| alloc::format!("admit shared map: {}", error.description()))?;
        let second = open(client, "file:/tmp/admit-shared", READ | WRITE)?;
        let (second_object, _) = mmap_attach_at(client, second, PAGE as u64, PAGE as u64, true)?;
        let second_map = raven_rt::sys::map_object(second_object, PAGE, PAGE, prot::READ, true)
            .map_err(|error| alloc::format!("admit second window: {}", error.description()))?;
        raven_rt::sys::protect(
            Handle::SELF_PROC,
            shared + PAGE,
            PAGE,
            prot::READ | prot::WRITE,
        )
        .map_err(|error| alloc::format!("admit late shared WRITE: {}", error.description()))?;
        raven_rt::sys::copy_to_mapping(shared + PAGE, &[0x77]);
        expect_byte(second_map, 0x77, "late shared WRITE visibility")?;
        // A provider read must copy the dirty resident shared page before raw storage.
        let mut resident = [0u8; 1];
        client
            .pread(second, PAGE as u64, &mut resident)
            .map_err(|error| alloc::format!("admit resident read: {}", error.description()))?;
        if resident[0] != 0x77 {
            return Err(alloc::format!(
                "resident-first read returned {:#x}",
                resident[0]
            ));
        }
        // An ordinary provider write is a committed prefix merged into the resident shared
        // frame by the kernel; the mapped alias sees it without another PageIn.
        let direct = open(client, "file:/tmp/admit-shared", READ | WRITE)?;
        client
            .pwrite(direct, PAGE as u64, &[0x88; 8])
            .map_err(|error| alloc::format!("admit ordinary pwrite: {}", error.description()))?;
        expect_byte(
            second_map,
            0x88,
            "ordinary write visible through shared map",
        )?;
        let _ = client.close(direct);
        // Shrink to a partial page: the prefix survives, the tail past EOF reads zero, and the
        // grant/mapping stay installed.
        let trunc = open(client, "file:/tmp/admit-shared", READ | WRITE)?;
        let truncate = CallRequest::new(Call::Truncate {
            size: PAGE as u64 + 8,
        });
        let mut trunc_reply = [0u8; 8];
        client
            .call_typed(trunc, &truncate, &mut trunc_reply)
            .map_err(|error| alloc::format!("admit shrink: {}", error.description()))?;
        let _ = client.close(trunc);
        expect_byte(second_map, 0x88, "shrink keeps the committed prefix")?;
        expect_byte(second_map + 8, 0x00, "shrink zeroes the partial tail")?;

        // Full pages past a shrink lose their leaf; a surviving VMA faults to the provider and
        // receives the terminal bus error, never the stale frame.
        let mut shrink_content = alloc::vec![0x55u8; 3 * PAGE];
        shrink_content[2 * PAGE..].fill(0x66);
        write_file(client, "file:/tmp/admit-shrink", &shrink_content)?;
        let shrink_file = open(client, "file:/tmp/admit-shrink", READ | WRITE)?;
        let (shrink_object, _) = mmap_attach_at(client, shrink_file, 0, (3 * PAGE) as u64, true)?;
        let shrink_map =
            raven_rt::sys::map_object(shrink_object, 0, 3 * PAGE, prot::READ | prot::WRITE, true)
                .map_err(|error| alloc::format!("admit shrink map: {}", error.description()))?;
        raven_rt::sys::copy_to_mapping(shrink_map + 2 * PAGE, b"Z");
        let shrink = CallRequest::new(Call::Truncate {
            size: PAGE as u64 + 13,
        });
        let mut shrink_reply = [0u8; 8];
        client
            .call_typed(shrink_file, &shrink, &mut shrink_reply)
            .map_err(|error| alloc::format!("admit page shrink: {}", error.description()))?;
        let mut stack = alloc::vec![0u8; 64usize.saturating_mul(1024)];
        let top = (stack.as_mut_ptr() as usize).saturating_add(stack.len()) & !0xf;
        let child = raven_rt::sys::proc_fork(Handle::SELF_PROC)
            .map_err(|error| alloc::format!("shrink child fork: {}", error.description()))?;
        let thread = raven_rt::sys::thread_create(
            child,
            eof_child as *const () as usize,
            top,
            shrink_map.saturating_add(2 * PAGE),
        )
        .map_err(|error| alloc::format!("shrink child thread: {}", error.description()))?;
        let code = raven_rt::sys::proc_wait(child)
            .map_err(|error| alloc::format!("shrink child wait: {}", error.description()))?;
        let _ = raven_rt::sys::handle_close(thread);
        let _ = raven_rt::sys::handle_close(child);
        drop(stack);
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, shrink_map, 3 * PAGE);
        let _ = raven_rt::sys::handle_close(shrink_object);
        let _ = client.close(shrink_file);
        if code == 0 {
            return Err("a page past the shrink was served".to_string());
        }

        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, second_map, PAGE);
        let _ = raven_rt::sys::handle_close(second_object);
        let _ = client.close(second);
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, shared, 2 * PAGE);
        let _ = raven_rt::sys::handle_close(shared_object);
        let _ = client.close(writable);
        let _ = raven_rt::fs::unlink("/tmp/admit-shared");

        // File size P+13: page 1 supplies exactly 13 bytes and a zero tail; page 2 is a
        // terminal EOF failure and vfsd returns before the provider read.
        let mut tail_content = alloc::vec![0x33u8; PAGE + 13];
        tail_content[PAGE..].fill(0x44);
        write_file(client, "file:/tmp/admit-tail", &tail_content)?;
        let tail = open(client, "file:/tmp/admit-tail", READ)?;
        let (tail_object, _) = mmap_attach_at(client, tail, 0, (3 * PAGE) as u64, false)?;
        let tail_map = raven_rt::sys::map_object(tail_object, 0, 3 * PAGE, prot::READ, false)
            .map_err(|error| alloc::format!("admit tail map: {}", error.description()))?;
        let mut page = [0xffu8; PAGE];
        raven_rt::sys::copy_from_mapping(tail_map + PAGE, &mut page);
        if page[..13] != [0x44u8; 13] || page[13..].iter().any(|byte| *byte != 0) {
            return Err("P+13 page tail is not 13 bytes plus zeroes".to_string());
        }
        let mut stack = alloc::vec![0u8; 64usize.saturating_mul(1024)];
        let top = (stack.as_mut_ptr() as usize).saturating_add(stack.len()) & !0xf;
        let child = raven_rt::sys::proc_fork(Handle::SELF_PROC)
            .map_err(|error| alloc::format!("admit EOF fork: {}", error.description()))?;
        let thread = raven_rt::sys::thread_create(
            child,
            eof_child as *const () as usize,
            top,
            tail_map.saturating_add(2 * PAGE),
        )
        .map_err(|error| alloc::format!("admit EOF thread: {}", error.description()))?;
        let code = raven_rt::sys::proc_wait(child)
            .map_err(|error| alloc::format!("admit EOF wait: {}", error.description()))?;
        let _ = raven_rt::sys::handle_close(thread);
        let _ = raven_rt::sys::handle_close(child);
        drop(stack);
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, tail_map, 3 * PAGE);
        let _ = raven_rt::sys::handle_close(tail_object);
        let _ = client.close(tail);
        if code == 0 {
            return Err("a page past EOF was served".to_string());
        }

        // A provider read error is terminal for the faulting client and must not be served as a
        // page. The child exits nonzero; the backing retires after the last reference.
        let failed = spawn_slow(initfs, "fail", false)?;
        let code = raven_rt::sys::proc_wait(failed).map_err(|error| {
            alloc::format!("admit provider-error wait: {}", error.description())
        })?;
        let _ = raven_rt::sys::handle_close(failed);
        let _ = raven_rt::sys::nanosleep(300_000_000);
        if code == 0 {
            return Err("a provider read error was served".to_string());
        }
        raven_rt::console_println!("vfsd: maps/admit provider-error ok");

        // Every negative grant and terminal child above must leave the pager table at the
        // exact baseline before the positive identity rows begin.
        let refs_root = open(client, "file:/", READ)?;
        let _ = call_lstat(client, refs_root, b"__refs__");
        let _ = client.close(refs_root);

        raven_rt::console_println!("vfsd: maps/admit ok");
        Ok(())
    }

    extern "C" fn eof_child(address: usize) -> ! {
        let mut word = [0u8; 8];
        raven_rt::sys::copy_from_mapping(address, &mut word);
        raven_rt::sys::exit(0)
    }

    fn expect_mmap_errno(
        client: &Client,
        file: Handle,
        offset: u64,
        len: u64,
        shared: bool,
        expected: Errno,
    ) -> Result<(), String> {
        let request = FileMapRequest::new(offset, len, shared, PROT_READ);
        let mut encoded = [0u8; raven_proto_fs::FILE_MAP_LEN];
        request
            .encode(&mut encoded)
            .map_err(|_| "admit mmap encode".to_string())?;
        let mut response = [0u8; 8];
        match client.call(file, &encoded, &mut response) {
            Err(error) if error == expected => Ok(()),
            Err(error) => Err(alloc::format!(
                "admit mmap expected {:?} got {:?}",
                expected,
                error
            )),
            Ok(_) => Err(alloc::format!(
                "admit mmap expected {:?} succeeded",
                expected
            )),
        }
    }

    /// VF07/§5.1 EOF mapping: a page-aligned interval starting at EOF is a valid reserved
    /// grant; the first access is a terminal bus error, not an admission failure.
    fn maps_eof_bus(client: &Client) -> Result<(), String> {
        const PAGE: usize = 4096;
        let action = raven_abi::signal::SigAction {
            handler: eof_sigbus_handler as *const () as usize,
            mask: [0; 2],
            flags: 0,
            restorer: 0,
        };
        raven_rt::sys::sigaction(raven_abi::signal::SIGBUS, &action)
            .map_err(|error| alloc::format!("eof sigaction: {}", error.description()))?;
        let file = open(client, "file:/eof-bus", READ)?;
        let (object, _) = mmap_attach_at(client, file, PAGE as u64, PAGE as u64, false)?;
        let address = raven_rt::sys::map_object(object, PAGE, PAGE, prot::READ, false)
            .map_err(|error| alloc::format!("eof map: {}", error.description()))?;
        let mut word = [0u8; 1];
        raven_rt::sys::copy_from_mapping(address, &mut word);
        Err("EOF mapping access returned without SIGBUS".to_string())
    }

    extern "C" fn eof_sigbus_handler(signo: i32, info: *const u8, _ctx: *const u8) {
        let code = raven_rt::sys::siginfo_code(info as usize);
        raven_rt::console_println!("vfsd: maps/admit eof-sigbus signo={} code={}", signo, code);
        raven_rt::console_println!("vfsd: probe ok");
        raven_rt::sys::exit(if code == 2 { 0 } else { 99 });
    }

    /// VF05 `maps/identity`: one page identity per live file, no alias across provider
    /// instances or inode incarnations.
    fn maps_identity(client: &Client) -> Result<(), String> {
        const PAGE: usize = 4096;

        // Two provider instances. The provider-local inode in both is 7 and the requested
        // window is the same, but the bytes are distinct: a key without the provider instance
        // would resolve the second file to the first backing.
        raven_rt::fs::mkdir("/tmp/slowb", 0o755)
            .map_err(|error| alloc::format!("mkdir slowb: {}", error.description()))?;
        raven_rt::fs::mount("/tmp/slowb", "slowfs-b:")
            .map_err(|error| alloc::format!("mount slowfs-b: {}", error.description()))?;
        let first = open(client, "file:/tmp/slow/id", READ)?;
        let (first_object, _) = mmap_attach_at(client, first, 0, PAGE as u64, false)?;
        let second = open(client, "file:/tmp/slowb/id", READ)?;
        let (second_object, _) = mmap_attach_at(client, second, 0, PAGE as u64, false)?;
        let first_map = raven_rt::sys::map_object(first_object, 0, PAGE, prot::READ, false)
            .map_err(|error| alloc::format!("identity first map: {}", error.description()))?;
        let second_map = raven_rt::sys::map_object(second_object, 0, PAGE, prot::READ, false)
            .map_err(|error| alloc::format!("identity second map: {}", error.description()))?;
        expect_byte(first_map, 0xa1, "provider-instance first sentinel")?;
        expect_byte(second_map, 0xb2, "provider-instance second sentinel")?;
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, first_map, PAGE);
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, second_map, PAGE);
        let _ = raven_rt::sys::handle_close(first_object);
        let _ = raven_rt::sys::handle_close(second_object);
        let _ = client.close(first);
        let _ = client.close(second);

        // Whole-file and one-page windows of one live file share one object and one page.
        let overlap = open(client, "file:/tmp/slow/overlap", READ)?;
        let (whole, _) = mmap_attach_at(client, overlap, 0, 3 * PAGE as u64, false)?;
        let (slice, _) = mmap_attach_at(client, overlap, PAGE as u64, 2 * PAGE as u64, false)?;
        let whole_map = raven_rt::sys::map_object(whole, 0, 3 * PAGE, prot::READ, false)
            .map_err(|error| alloc::format!("whole-file map: {}", error.description()))?;
        let slice_map = raven_rt::sys::map_object(slice, PAGE, 2 * PAGE, prot::READ, false)
            .map_err(|error| alloc::format!("one-page map: {}", error.description()))?;
        expect_byte(
            whole_map + PAGE,
            0x41,
            "whole-file overlap page one sentinel",
        )?;
        expect_byte(slice_map, 0x41, "one-page overlap page one sentinel")?;
        expect_byte(
            whole_map + 2 * PAGE,
            0x42,
            "whole-file overlap page two sentinel",
        )?;
        expect_byte(slice_map + PAGE, 0x42, "one-page overlap page two sentinel")?;
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, whole_map, 3 * PAGE);
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, slice_map, 2 * PAGE);
        let _ = raven_rt::sys::handle_close(whole);
        let _ = raven_rt::sys::handle_close(slice);
        let _ = client.close(overlap);

        // A page above 1 GiB on a sparse file is an absolute file page, not a window-relative
        // page zero. The object is sparse; no gigabyte is allocated before the fault.
        let sparse = open(client, "file:/tmp/slow/sparse", READ)?;
        let sparse_offset = 1usize << 30;
        let (sparse_object, _) =
            mmap_attach_at(client, sparse, sparse_offset as u64, PAGE as u64, false)?;
        let sparse_map =
            raven_rt::sys::map_object(sparse_object, sparse_offset, PAGE, prot::READ, false)
                .map_err(|error| alloc::format!("sparse map: {}", error.description()))?;
        expect_byte(sparse_map, 0x5a, "sparse page above 1 GiB")?;
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, sparse_map, PAGE);
        let _ = raven_rt::sys::handle_close(sparse_object);
        // Negative admission: an overflowing grant is rejected before a backing object is
        // created. A page-aligned interval starting at EOF is a valid reserved grant; its
        // first access is the SIGBUS row at the end of the probe.
        let sparse_len = 1u64 << 30;
        let overflowing = !((PAGE as u64) - 1);
        if mmap_attach_at(client, sparse, sparse_len, overflowing, false).is_ok() {
            return Err("overflowing grant was accepted".to_string());
        }
        let _ = client.close(sparse);

        // The same inode under a new incarnation is a new backing. `reuse-a` and `reuse-b`
        // report ino 11 with provider references 6 and 7; an ino-only key would alias them.
        let old = open(client, "file:/tmp/slow/reuse-a", READ)?;
        let (old_object, _) = mmap_attach_at(client, old, 0, PAGE as u64, false)?;
        let new = open(client, "file:/tmp/slow/reuse-b", READ)?;
        let (new_object, _) = mmap_attach_at(client, new, 0, PAGE as u64, false)?;
        let old_map = raven_rt::sys::map_object(old_object, 0, PAGE, prot::READ, false)
            .map_err(|error| alloc::format!("old-incarnation map: {}", error.description()))?;
        let new_map = raven_rt::sys::map_object(new_object, 0, PAGE, prot::READ, false)
            .map_err(|error| alloc::format!("new-incarnation map: {}", error.description()))?;
        expect_byte(old_map, 0x6a, "old incarnations bytes")?;
        expect_byte(new_map, 0x7b, "new incarnation bytes")?;
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, old_map, PAGE);
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, new_map, PAGE);
        let _ = raven_rt::sys::handle_close(old_object);
        let _ = raven_rt::sys::handle_close(new_object);
        let _ = client.close(old);
        let _ = client.close(new);

        // Shared store across overlapping windows of one writable file: a store through the
        // whole-file window is visible through the one-page window. The private COW write stays
        // private to its own page.
        let mut content = alloc::vec![0u8; 2 * PAGE];
        content[..PAGE].fill(0x11);
        content[PAGE..].fill(0x22);
        write_file(client, "file:/tmp/ident-data", &content)?;
        let writable = open(client, "file:/tmp/ident-data", READ | WRITE)?;
        let (shared_object, _) = mmap_attach_at(client, writable, 0, 2 * PAGE as u64, true)?;
        let shared_map =
            raven_rt::sys::map_object(shared_object, 0, 2 * PAGE, prot::READ | prot::WRITE, true)
                .map_err(|error| alloc::format!("shared store map: {}", error.description()))?;
        let second_window = open(client, "file:/tmp/ident-data", READ | WRITE)?;
        let (window_object, _) =
            mmap_attach_at(client, second_window, PAGE as u64, PAGE as u64, true)?;
        let window_map =
            raven_rt::sys::map_object(window_object, PAGE, PAGE, prot::READ | prot::WRITE, true)
                .map_err(|error| alloc::format!("shared window map: {}", error.description()))?;
        raven_rt::sys::copy_to_mapping(shared_map + PAGE, &[0x99]);
        expect_byte(window_map, 0x99, "shared store across overlapping windows")?;
        let cow_file = open(client, "file:/tmp/ident-data", READ)?;
        let (cow_object, _) = mmap_attach_at(client, cow_file, 0, PAGE as u64, false)?;
        let cow_map =
            raven_rt::sys::map_object(cow_object, 0, PAGE, prot::READ | prot::WRITE, false)
                .map_err(|error| alloc::format!("private COW map: {}", error.description()))?;
        raven_rt::sys::copy_to_mapping(cow_map, &[0x77]);
        expect_byte(
            shared_map,
            0x11,
            "private COW stayed private in the shared view",
        )?;
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, cow_map, PAGE);
        let _ = raven_rt::sys::handle_close(cow_object);
        let _ = client.close(cow_file);
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, window_map, PAGE);
        let _ = raven_rt::sys::handle_close(window_object);
        let _ = client.close(second_window);
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, shared_map, 2 * PAGE);
        let _ = raven_rt::sys::handle_close(shared_object);
        let _ = client.close(writable);
        let _ = raven_rt::fs::unlink("/tmp/ident-data");

        // Hard link and rename keep the same backing: a store through the new name is visible
        // through the old name and through the renamed name.
        write_file(client, "file:/tmp/ident-link", &content[..PAGE])?;
        let directory = open(client, "file:/tmp", READ)?;
        call_status(
            client,
            directory,
            Call::Link {
                path: b"ident-link-2",
                target: b"ident-link",
            },
        )
        .map_err(|error| alloc::format!("hard link: {}", error.description()))?;
        let linked = open(client, "file:/tmp/ident-link-2", READ | WRITE)?;
        let (linked_object, _) = mmap_attach_at(client, linked, 0, PAGE as u64, true)?;
        let linked_map =
            raven_rt::sys::map_object(linked_object, 0, PAGE, prot::READ | prot::WRITE, true)
                .map_err(|error| alloc::format!("hard-link map: {}", error.description()))?;
        raven_rt::sys::copy_to_mapping(linked_map, &[0x66]);
        let named = open(client, "file:/tmp/ident-link", READ | WRITE)?;
        let (named_object, _) = mmap_attach_at(client, named, 0, PAGE as u64, true)?;
        let named_map = raven_rt::sys::map_object(named_object, 0, PAGE, prot::READ, true)
            .map_err(|error| alloc::format!("hard-link old-name map: {}", error.description()))?;
        expect_byte(named_map, 0x66, "hard link shares the backing")?;
        let _ = client.close(named);
        let _ = raven_rt::sys::handle_close(named_object);
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, named_map, PAGE);
        raven_rt::fs::rename("/tmp/ident-link-2", "/tmp/ident-renamed")
            .map_err(|error| alloc::format!("identity rename: {}", error.description()))?;
        let renamed = open(client, "file:/tmp/ident-renamed", READ | WRITE)?;
        let (renamed_object, _) = mmap_attach_at(client, renamed, 0, PAGE as u64, true)?;
        let renamed_map = raven_rt::sys::map_object(renamed_object, 0, PAGE, prot::READ, true)
            .map_err(|error| alloc::format!("renamed map: {}", error.description()))?;
        expect_byte(renamed_map, 0x66, "rename keeps the backing")?;
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, renamed_map, PAGE);
        let _ = raven_rt::sys::handle_close(renamed_object);
        let _ = client.close(renamed);
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, linked_map, PAGE);
        let _ = raven_rt::sys::handle_close(linked_object);
        let _ = client.close(linked);
        let _ = client.close(directory);
        let _ = raven_rt::fs::unlink("/tmp/ident-link");
        let _ = raven_rt::fs::unlink("/tmp/ident-renamed");

        // A mount over the parent does not retarget an existing grant: the old mapping still
        // serves the file it was admitted to, while a new open resolves the new mount.
        raven_rt::fs::mkdir("/tmp/pivot-dir", 0o755)
            .map_err(|error| alloc::format!("mkdir pivot: {}", error.description()))?;
        write_file(client, "file:/tmp/pivot-dir/f", b"pivot-old")?;
        let pivot_file = open(client, "file:/tmp/pivot-dir/f", READ)?;
        let (pivot_object, _) = mmap_attach_at(client, pivot_file, 0, PAGE as u64, false)?;
        let pivot_map = raven_rt::sys::map_object(pivot_object, 0, PAGE, prot::READ, false)
            .map_err(|error| alloc::format!("pivot map: {}", error.description()))?;
        raven_rt::fs::mount("/tmp/pivot-dir", "tmpfs:")
            .map_err(|error| alloc::format!("pivot mount: {}", error.description()))?;
        let mut word = [0u8; 9];
        raven_rt::sys::copy_from_mapping(pivot_map, &mut word);
        if &word != b"pivot-old" {
            return Err("pivot retargeted an existing grant".to_string());
        }
        if client.open("file:/tmp/pivot-dir/f", READ) != Err(Errno::ENOENT) {
            return Err("pivot did not expose the new mount to a new open".to_string());
        }
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, pivot_map, PAGE);
        let _ = raven_rt::sys::handle_close(pivot_object);
        let _ = client.close(pivot_file);
        let _ = raven_rt::fs::umount("/tmp/pivot-dir");

        // A MAP outside every granted window is rejected before a VMA exists; the backing is
        // never reachable through a wider object.
        let guarded = open(client, "file:/tmp/slow/overlap", READ)?;
        let (guarded_object, _) = mmap_attach_at(client, guarded, 0, PAGE as u64, false)?;
        match raven_rt::sys::map_object(guarded_object, PAGE, PAGE, prot::READ, false) {
            Err(Errno::EINVAL) => {}
            _ => return Err("out-of-grant map was admitted".to_string()),
        }
        let _ = raven_rt::sys::handle_close(guarded_object);
        let _ = client.close(guarded);

        raven_rt::console_println!("vfsd: maps/identity ok");
        Ok(())
    }

    /// Inherited-mapping child: read the page after the parent has unmapped its own view.
    extern "C" fn lifetime_fork_child(address: usize) -> ! {
        let mut word = [0u8; 8];
        raven_rt::sys::copy_from_mapping(address, &mut word);
        let code = if &word == b"lifetime" { 0 } else { 1 };
        raven_rt::sys::exit(code)
    }

    /// Held-PageIn smoke row on a slow vfsd backing provider.
    fn maps_lifetime_slow(_client: &Client, initfs: &Initfs<'_>) -> Result<(), String> {
        // Held PageIn, no joiner: the child faults while the provider holds; the parent
        // terminates it before the supply and the release must still retire after the PageIn.
        let held = spawn_slow(initfs, "held", false)?;
        let _ = raven_rt::sys::nanosleep(300_000_000);
        let _ = raven_rt::sys::proc_terminate(held, 9);
        let _ = raven_rt::sys::proc_wait(held);
        let _ = raven_rt::sys::handle_close(held);
        let _ = raven_rt::sys::nanosleep(1_500_000_000);

        // Held PageIn with a surviving joiner: both children share the same pager object; the
        // first owns the held PageIn and the second joins it. Both must read the page and exit 0.
        let first = spawn_slow(initfs, "held", true)?;
        let _ = raven_rt::sys::nanosleep(50_000_000);
        let second = spawn_slow(initfs, "held", true)?;
        let _ = raven_rt::sys::nanosleep(50_000_000);
        let first_code = raven_rt::sys::proc_wait(first)
            .map_err(|error| alloc::format!("held joiner 1: {}", error.description()))?;
        let second_code = raven_rt::sys::proc_wait(second)
            .map_err(|error| alloc::format!("held joiner 2: {}", error.description()))?;
        let _ = raven_rt::sys::handle_close(first);
        let _ = raven_rt::sys::handle_close(second);
        if first_code != 0 || second_code != 0 {
            return Err(alloc::format!(
                "held joiner exit first={first_code} second={second_code}"
            ));
        }

        // Provider loss: the delayed read returns EIO and the fault terminates the child; the
        // release still retires the backing.
        let failed = spawn_slow(initfs, "fail", false)?;
        let failed_code = raven_rt::sys::proc_wait(failed)
            .map_err(|error| alloc::format!("provider loss wait: {}", error.description()))?;
        let _ = raven_rt::sys::handle_close(failed);
        let _ = raven_rt::sys::nanosleep(500_000_000);
        if failed_code == 0 {
            return Err("provider-loss child unexpectedly succeeded".to_string());
        }

        raven_rt::console_println!("vfsd: maps/lifetime held=1 joiner=1 fail=1 ok");
        Ok(())
    }

    fn spawn_slow(initfs: &Initfs<'_>, mode: &str, shared: bool) -> Result<Handle, String> {
        let shared = if shared { "shared" } else { "private" };
        let options = SpawnOptions {
            args: &["/usr/libexec/slow-client", mode, shared],
            env: &[],
        };
        spawn(initfs, "/usr/libexec/slow-client", &options)
            .map_err(|error| alloc::format!("spawn slow-client {mode}: {error:?}"))
    }

    /// VF04 `maps/lifetime`: the pager lease survives the source close and every surviving
    /// mapping, then retires exactly once at the last client reference.
    ///
    /// The 512-cycle loop exercises more distinct pager objects than the old 256-description
    /// cap. The split row keeps page 1 mapped after page 0 is unmapped, and the refs row runs
    /// only after every client handle/mapping is gone so `pagers=0` is a real baseline.
    fn maps_lifetime(client: &Client) -> Result<(), String> {
        const CYCLES: usize = 512;
        const PAGE: usize = 4096;
        let path = "file:/lifetime";
        let mut word = [0u8; 8];
        let mut cycle = 0usize;
        while cycle < CYCLES {
            let file = open(client, path, READ)?;
            let (object, _rights) = mmap_attach(client, file, PAGE as u64, false)?;
            let _ = client.close(file);
            let address = raven_rt::sys::map_object(object, 0, PAGE, prot::READ, false)
                .map_err(|error| alloc::format!("lifetime map: {}", error.description()))?;
            raven_rt::sys::copy_from_mapping(address, &mut word);
            if &word != b"lifetime" {
                return Err(alloc::format!("lifetime bytes at cycle {cycle}"));
            }
            if raven_rt::sys::unmap(Handle::SELF_PROC, address, PAGE).is_err() {
                return Err(alloc::format!("lifetime unmap at cycle {cycle}"));
            }
            let _ = raven_rt::sys::handle_close(object);
            cycle = cycle.saturating_add(1);
        }

        // A rejected grant must not create a backing or lease. The vfsd rejects a non-page
        // length before `PagerTable::insert`; the final pager baseline proves nothing leaked.
        let rejected = open(client, path, READ)?;
        if mmap_attach(client, rejected, PAGE.saturating_add(1) as u64, false).is_ok() {
            return Err("failed grant was accepted".to_string());
        }
        let _ = client.close(rejected);

        // Late fault and split: close the source fd before the first fault, keep page 1 mapped
        // while page 0 is unmapped, and fault page 1 again from the surviving mapping.
        let split = "file:/lifetime-split";
        let mut content = Vec::new();
        content.resize(2usize.saturating_mul(PAGE), 0x5a);
        for (index, byte) in content.iter_mut().enumerate() {
            *byte = u8::try_from(index % 251).unwrap_or(0);
        }
        let file = open(client, split, READ)?;
        let (object, _rights) = mmap_attach(client, file, 2u64.saturating_mul(PAGE as u64), false)?;
        let _ = client.close(file);
        let address =
            raven_rt::sys::map_object(object, 0, 2usize.saturating_mul(PAGE), prot::READ, false)
                .map_err(|error| alloc::format!("split map: {}", error.description()))?;
        let second = address
            .checked_add(PAGE)
            .ok_or_else(|| "split address overflow".to_string())?;
        raven_rt::sys::copy_from_mapping(address, &mut word);
        if word[0] != content[0] {
            return Err("split first page bytes".to_string());
        }
        raven_rt::sys::copy_from_mapping(second, &mut word);
        if word[0] != content[PAGE] {
            return Err("split second page bytes".to_string());
        }
        if raven_rt::sys::unmap(Handle::SELF_PROC, address, PAGE).is_err() {
            return Err("split first unmap".to_string());
        }
        raven_rt::sys::copy_from_mapping(second, &mut word);
        if word[0] != content[PAGE] {
            return Err("split survivor bytes".to_string());
        }
        if raven_rt::sys::unmap(Handle::SELF_PROC, second, PAGE).is_err() {
            return Err("split second unmap".to_string());
        }
        let _ = raven_rt::sys::handle_close(object);

        // The refs call is processed after every queued release; its line is the exact
        // Fork survivor: the child inherits the client handle and mapping. The parent drops its
        // own handle and unmaps its view before the child thread faults the inherited page, so
        // an early release would turn the child's read into EIO.
        let file = open(client, path, READ)?;
        let (object, _rights) = mmap_attach(client, file, PAGE as u64, false)?;
        let _ = client.close(file);
        let address = raven_rt::sys::map_object(object, 0, PAGE, prot::READ, false)
            .map_err(|error| alloc::format!("fork map: {}", error.description()))?;
        // Allocate the child stack before fork: the child gets a COW copy of these pages, so a
        // post-fork allocation is not mapped in the child and THREAD_CREATE would report EFAULT.
        let mut stack = alloc::vec![0u8; 64usize.saturating_mul(1024)];
        let top = (stack.as_mut_ptr() as usize).saturating_add(stack.len()) & !0xf;
        let child = raven_rt::sys::proc_fork(Handle::SELF_PROC)
            .map_err(|error| alloc::format!("fork: {}", error.description()))?;
        let _ = raven_rt::sys::handle_close(object);
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, address, PAGE);
        let thread = raven_rt::sys::thread_create(
            child,
            lifetime_fork_child as *const () as usize,
            top,
            address,
        )
        .map_err(|error| alloc::format!("fork thread: {}", error.description()))?;
        let code = raven_rt::sys::proc_wait(child)
            .map_err(|error| alloc::format!("fork wait: {}", error.description()))?;
        let _ = raven_rt::sys::handle_close(thread);
        let _ = raven_rt::sys::handle_close(child);
        drop(stack);
        if code != 0 {
            return Err(alloc::format!("fork survivor exit={code}"));
        }

        // The refs call is processed after every queued release; its line is the exact
        // provider baseline the qtest checks. The jail root is readable by the current user.
        // The child's release is queued before its parent notification, but the provider may
        // still be between receives; let the service drain it before taking the baseline.
        let _ = raven_rt::sys::nanosleep(500_000_000);
        let refs_root = open(client, "file:/", READ)?;
        // The first refs call can sit in front of the release request already queued by the
        // child's exit; the second one is the post-release baseline.
        let _ = call_lstat(client, refs_root, b"__refs__");
        let _ = call_lstat(client, refs_root, b"__refs__");
        let _ = client.close(refs_root);
        raven_rt::console_println!("vfsd: maps/lifetime cycles={CYCLES}");
        raven_rt::console_println!("vfsd: maps/lifetime late=1 split=1 fork=1");
        raven_rt::console_println!("vfsd: maps/lifetime failed-grant=1 slow=1 ok");
        Ok(())
    }

    /// Read one byte from a mapping the caller owns.
    fn expect_byte(address: usize, expected: u8, what: &str) -> Result<(), String> {
        let mut byte = [0u8; 1];
        raven_rt::sys::copy_from_mapping(address, &mut byte);
        if byte[0] != expected {
            return Err(alloc::format!(
                "{what}: byte={:#x} expected={expected:#x}",
                byte[0]
            ));
        }
        Ok(())
    }

    /// Send one `OP_MMAP` and read the installed `[handle, rights]` pair from the reply.
    fn mmap_attach(
        client: &Client,
        file: Handle,
        len: u64,
        shared: bool,
    ) -> Result<(Handle, u32), String> {
        mmap_attach_at(client, file, 0, len, shared)
    }

    /// Send one `OP_MMAP` for an absolute file window and read the attached object.
    fn mmap_attach_at(
        client: &Client,
        file: Handle,
        offset: u64,
        len: u64,
        shared: bool,
    ) -> Result<(Handle, u32), String> {
        let request = FileMapRequest::new(offset, len, shared, PROT_READ);
        let mut encoded = [0u8; raven_proto_fs::FILE_MAP_LEN];
        request
            .encode(&mut encoded)
            .map_err(|_| "mmap encode".to_string())?;
        let mut response = [0u8; 16];
        let length = client
            .call(file, &encoded, &mut response)
            .map_err(|error| alloc::format!("mmap call: {}", error.description()))?;
        if length != 8 {
            return Err(alloc::format!("mmap reply length={length}"));
        }
        let object = Handle(u32::from_le_bytes([
            response[0],
            response[1],
            response[2],
            response[3],
        ]));
        let rights = u32::from_le_bytes([response[4], response[5], response[6], response[7]]);
        if object == Handle::NONE {
            return Err("mmap reply attached no object".to_string());
        }
        Ok((object, rights))
    }

    fn call_lstat(client: &Client, file: Handle, path: &[u8]) -> Result<Stat, String> {
        let request = CallRequest::new(Call::Lstat { path });
        let mut response = [0u8; 512];
        let length = client
            .call_typed(file, &request, &mut response)
            .map_err(|error| alloc::format!("lstat {:?}: {}", path, error.description()))?;
        match CallResponse::decode(request.op(), &response[..length])
            .map_err(|_| "lstat response".to_string())?
        {
            CallResponse::Stat { status: 0, stat } => Ok(stat),
            CallResponse::Stat { status, .. } => Err(alloc::format!("lstat {:?}: {status}", path)),
            _ => Err("unexpected lstat response".to_string()),
        }
    }

    fn set_path_mode(client: &Client, file: Handle, path: &[u8], mode: u32) -> Result<(), String> {
        call_status(client, file, Call::Chmod { mode, path })
            .map_err(|error| alloc::format!("chmod {:?}: {}", path, error.description()))
    }

    fn set_path_owner(
        client: &Client,
        file: Handle,
        path: &[u8],
        uid: u32,
        gid: u32,
    ) -> Result<(), String> {
        call_status(client, file, Call::Chown { uid, gid, path })
            .map_err(|error| alloc::format!("chown {:?}: {}", path, error.description()))
    }

    fn fifo_round_trip(client: &Client) -> Result<(), String> {
        use raven_proto_fs::{WIRE_OPEN_NONBLOCK, WIRE_OPEN_WRITE};
        let tmp = open(client, "file:/tmp", READ)?;
        call_status(
            client,
            tmp,
            Call::Mkfifo {
                mode: 0o600,
                path: b"channel",
            },
        )
        .map_err(|error| alloc::format!("mkfifo: {error:?}"))?;
        let reader = open(client, "file:/tmp/channel", READ)?;
        let writer = open(
            client,
            "file:/tmp/channel",
            u32::from(WIRE_OPEN_WRITE | WIRE_OPEN_NONBLOCK),
        )?;
        call_status(client, tmp, Call::Unlink { path: b"channel" })
            .map_err(|error| alloc::format!("unlink FIFO: {error:?}"))?;
        let mut buf = [0];
        if client.write(writer, 0, b"x") != Ok(1)
            || client.close(writer).is_err()
            || client.read(reader, 0, &mut buf) != Ok(1)
            || &buf != b"x"
            || client.read(reader, 0, &mut buf) != Ok(0)
            || client.close(reader).is_err()
            || client.close(tmp).is_err()
        {
            return Err("brokered FIFO transfer or EOF".into());
        }
        raven_rt::console_println!("vfsd: FIFO transfer and EOF ok");
        Ok(())
    }

    fn call_status(
        client: &Client,
        file: raven_abi::types::Handle,
        call: Call<'_>,
    ) -> Result<(), Errno> {
        let request = CallRequest::new(call);
        let mut response = [0u8; 64];
        let length = client.call_typed(file, &request, &mut response)?;
        match CallResponse::decode(request.op(), &response[..length]).map_err(|_| Errno::EPROTO)? {
            CallResponse::Status(0) => Ok(()),
            CallResponse::Status(status) => Err(Errno(
                u16::try_from(status.unsigned_abs()).map_err(|_| Errno::EPROTO)?,
            )),
            _ => Err(Errno::EPROTO),
        }
    }

    fn open(client: &Client, path: &str, flags: u32) -> Result<raven_abi::types::Handle, String> {
        client
            .open(path, flags)
            .map_err(|error| alloc::format!("open {path}: {}", error.description()))
    }

    fn directory(client: &Client, path: &str) -> Result<Vec<String>, String> {
        let handle = open(client, path, READ)?;
        let mut names = Vec::new();
        let mut buffer = [0u8; 1024];
        loop {
            let length = client
                .read(handle, 0, &mut buffer)
                .map_err(|error| alloc::format!("read {path}: {}", error.description()))?;
            if length == 0 {
                break;
            }
            for entry in DirEntryIter::new(&buffer[..length]) {
                let entry = entry.map_err(|_| alloc::format!("bad entry in {path}"))?;
                names.push(
                    String::from_utf8(entry.name.to_vec())
                        .map_err(|_| alloc::format!("non-UTF-8 entry in {path}"))?,
                );
            }
        }
        let _ = client.close(handle);
        Ok(names)
    }

    fn read_file(client: &Client, path: &str) -> Result<Vec<u8>, String> {
        let handle = open(client, path, READ)?;
        let mut data = Vec::new();
        let mut buffer = [0u8; 1024];
        loop {
            let length = client
                .read(handle, 0, &mut buffer)
                .map_err(|error| alloc::format!("read {path}: {}", error.description()))?;
            if length == 0 {
                break;
            }
            data.extend_from_slice(&buffer[..length]);
        }
        let _ = client.close(handle);
        Ok(data)
    }

    fn read_file_bytes(client: &Client, path: &[u8]) -> Result<Vec<u8>, String> {
        let handle = client
            .open_at(Handle::NONE, READ, 0, path)
            .map_err(|error| alloc::format!("open bytes: {}", error.description()))?;
        let mut data = Vec::new();
        let mut buffer = [0u8; 1024];
        loop {
            let length = client
                .read(handle, 0, &mut buffer)
                .map_err(|error| alloc::format!("read bytes: {}", error.description()))?;
            if length == 0 {
                break;
            }
            data.extend_from_slice(&buffer[..length]);
        }
        let _ = client.close(handle);
        Ok(data)
    }

    fn write_file(client: &Client, path: &str, data: &[u8]) -> Result<(), String> {
        let handle = open(client, path, WRITE | CREATE)?;
        let written = client
            .write(handle, 0, data)
            .map_err(|error| alloc::format!("write {path}: {}", error.description()))?;
        let _ = client.close(handle);
        if written != data.len() {
            return Err(alloc::format!("short write to {path}"));
        }
        Ok(())
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
