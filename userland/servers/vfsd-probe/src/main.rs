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
    use raven_abi::types::Handle;
    use raven_proto_fs::DirEntryIter;
    use raven_rt::entry;
    use raven_rt::thread;
    use raven_scheme::Client;

    entry!(main);

    const READ: u32 = 1;
    const WRITE: u32 = 2;
    const CREATE: u32 = 4;

    static GO: AtomicU32 = AtomicU32::new(0);
    static OPEN_READY: AtomicU32 = AtomicU32::new(0);
    static OPEN_DONE: AtomicU32 = AtomicU32::new(0);
    static OPEN_HANDLE: AtomicU32 = AtomicU32::new(0);
    static OPEN_ERR: AtomicU32 = AtomicU32::new(0);
    static WALK_DONE: AtomicU32 = AtomicU32::new(0);
    static WALK_ERR: AtomicU32 = AtomicU32::new(0);

    fn main(_args: raven_rt::Args) -> i32 {
        match run() {
            Ok(()) => {
                raven_rt::println!("vfsd: probe ok");
                0
            }
            Err(message) => {
                raven_rt::eprintln!("vfsd: {}", message);
                1
            }
        }
    }

    fn run() -> Result<(), String> {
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
        raven_rt::println!("vfsd: umount-busy ok");
        raven_rt::fs::umount("/tmp/m")
            .map_err(|error| alloc::format!("umount: {}", error.description()))?;
        match client.open("file:/tmp/m/y", READ) {
            Err(Errno::ENOENT) => {}
            _ => return Err("unmounted path still resolves".to_string()),
        }

        // A held root stream keeps the snapshot and its byte cookies across a pivot.
        let old_root = open(&client, "file:/", READ)?;
        let mut first = [0u8; 1024];
        let first_len = client
            .read(old_root, 0, &mut first)
            .map_err(|error| alloc::format!("read old root: {}", error.description()))?;
        if first_len < 16 {
            return Err("old root returned a short record".to_string());
        }
        let record_len = {
            let name_len = usize::from(first[9]);
            (16 + name_len + 7) & !7
        };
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
        raven_rt::println!("vfsd: root-stream ok");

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
        let new_names = directory(&client, "file:/")?;
        if new_names.iter().any(|name| name == "bin") {
            return Err("new root still shows the old provider".to_string());
        }
        if !new_names.iter().any(|name| name == "tmp") {
            return Err("new root lost the direct mount name".to_string());
        }
        let _ = client.close(old_root);
        raven_rt::println!("vfsd: pivot-stream ok");
        refs(&client, "final")?;
        Ok(())
    }

    fn refs(client: &Client, label: &str) -> Result<(), String> {
        match client.open("file:__refs__", READ) {
            Err(Errno::EINVAL) => {}
            Err(error) => {
                return Err(alloc::format!("refs {label}: {}", error.description()));
            }
            Ok(handle) => {
                let _ = client.close(handle);
                return Err("refs diagnostic opened".to_string());
            }
        }
        raven_rt::println!("vfsd: refs-{label}");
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
        raven_rt::println!("vfsd: renamed-cwd ok");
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
        raven_rt::println!("vfsd: stream-change ok");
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
        raven_rt::println!("vfsd: concurrent-open ok open={open_won} unmount={unmount_won}");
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
        raven_rt::println!("vfsd: walk-race ok completed={completed} rounds={ROUNDS}");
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
