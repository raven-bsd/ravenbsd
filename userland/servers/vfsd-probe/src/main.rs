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

    use raven_abi::errno::Errno;
    use raven_abi::types::Handle;
    use raven_proto_fs::{
        Call, CallRequest, CallResponse, DirEntryIter, SetTime,
    };
    use raven_rt::entry;
    use raven_scheme::Client;

    entry!(main);

    const READ: u32 = 1;
    const WRITE: u32 = 2;
    const CREATE: u32 = 4;
    const EXCL: u32 = 8;
    const DIRECTORY: u32 = 64;
    const NOFOLLOW: u32 = 128;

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

        raven_rt::fs::mount("/tmp/m", "ramfs:")
            .map_err(|error| alloc::format!("mount: {}", error.description()))?;
        write_file(&client, "file:/tmp/m/y", b"mounted")?;
        if read_file(&client, "file:/tmp/m/y")? != b"mounted" {
            return Err("second mount round trip failed".to_string());
        }
        raven_rt::fs::umount("/tmp/m")
            .map_err(|error| alloc::format!("umount: {}", error.description()))?;
        match client.open("file:/tmp/m/y", READ) {
            Err(Errno::ENOENT) => {}
            _ => return Err("unmounted path still resolves".to_string()),
        }

        // VF-12 names/mount: a pinned cwd anchor holds the directory OFD and therefore the mount
        // lease; moving the anchor releases it.
        raven_rt::fs::mkdir("/tmp/anchor", 0o755)
            .map_err(|error| alloc::format!("mkdir anchor: {}", error.description()))?;
        raven_rt::fs::mount("/tmp/anchor", "ramfs:")
            .map_err(|error| alloc::format!("mount anchor: {}", error.description()))?;
        let anchored = open(&client, "file:/tmp/anchor", READ)?;
        client
            .set_cwd(anchored)
            .map_err(|error| alloc::format!("set cwd: {}", error.description()))?;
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
        raven_rt::println!("vfsd: cwd-busy ok");

        // OPEN_NODE is server-only: an ordinary client cannot mint a provider OFD.
        if Client::new().open_node(1, READ) != Err(Errno::EPERM) {
            return Err("unregistered OPEN_NODE accepted".to_string());
        }
        raven_rt::println!("vfsd: open-node-denied ok");

        // R05: a simple absolute initfs path is resolved by pinned ROOT/CHILD/OPEN_FINAL, and
        // vfsd keeps the provider OFD as the proxy target.
        let init = open(&client, "file:/sbin/initfsd", READ)?;
        let mut magic = [0u8; 4];
        let length = client
            .read(init, 0, &mut magic)
            .map_err(|error| alloc::format!("pinned read: {}", error.description()))?;
        let _ = client.close(init);
        if &magic[..length] != b"\x7fELF" {
            return Err("pinned open did not read the initfs ELF".to_string());
        }
        raven_rt::println!("vfsd: pinned-open ok");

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
        raven_rt::println!("vfsd: pinned-link ok");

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
        raven_rt::println!("vfsd: pinned-abs-link ok");

        // R05 mount-root `..`: cross from the ramfs mount back to `/` and walk `/sbin/initfsd`.
        raven_rt::fs::mkdir("/tmp/pinned-mnt", 0o755)
            .map_err(|error| alloc::format!("mkdir pinned-mnt: {}", error.description()))?;
        raven_rt::fs::mount("/tmp/pinned-mnt", "ramfs:")
            .map_err(|error| alloc::format!("mount pinned-mnt: {}", error.description()))?;
        let dotdot = open(&client, "file:/tmp/pinned-mnt/../../sbin/initfsd", READ)?;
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
        raven_rt::println!("vfsd: pinned-dotdot ok");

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
                String::from("/sbin/initfsd")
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
                String::from("/sbin/initfsd")
            } else {
                alloc::format!("l{}", index + 1)
            };
            raven_rt::fs::symlink(&name, &target)
                .map_err(|error| alloc::format!("link l{index}: {}", error.description()))?;
        }
        if client.open("file:/tmp/l0", READ) != Err(Errno::ELOOP) {
            return Err("33-link chain was not ELOOP".to_string());
        }
        raven_rt::println!("vfsd: names/resolve ok");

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
        raven_rt::println!("vfsd: names/flags ok");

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
        raven_rt::println!("vfsd: umount-busy ok");
        // VF-10: a non-root client cannot chown a root-owned file through the broker. The
        // Fchown request must carry this process's authenticated IDs, not vfsd's. Re-mount a
        // fresh tmpfs after the lease test, then drop uid; no root operation follows.
        raven_rt::fs::mount("/tmp", "tmpfs:")
            .map_err(|error| alloc::format!("cred mount: {}", error.description()))?;
        write_file(&client, "file:/tmp/cred-root", b"root")?;
        raven_rt::proc::setresuid(1000)
            .map_err(|error| alloc::format!("setresuid: {}", error.description()))?;
        write_file(&client, "file:/tmp/cred-user", b"user")?;
        let root_file = open(&client, "file:/tmp/cred-root", READ)?;
        let denied = call_status(
            &client,
            root_file,
            Call::Fchown {
                uid: 1000,
                gid: u32::MAX,
            },
        );
        let _ = client.close(root_file);
        if !matches!(denied, Err(Errno::EPERM) | Err(Errno::EACCES)) {
            return Err(alloc::format!("non-root chown result: {denied:?}"));
        }
        let user_file = open(&client, "file:/tmp/cred-user", READ | WRITE)?;
        call_status(
            &client,
            user_file,
            Call::Fchown {
                uid: u32::MAX,
                gid: u32::MAX,
            },
        )
        .map_err(|error| alloc::format!("user fchown: {}", error.description()))?;
        let _ = client.close(user_file);

        // Path metadata uses the same delegation: explicit utimens/chmod on a root-owned file is
        // denied to the non-root client, while the owned file accepts a NOW update.
        let root_file = open(&client, "file:/tmp/cred-root", READ)?;
        let denied_time = call_status(
            &client,
            root_file,
            Call::Utimens {
                path: b"/tmp/cred-root",
                atime: SetTime::Now,
                mtime: SetTime::Now,
                follow: true,
            },
        );
        if !matches!(denied_time, Err(Errno::EPERM) | Err(Errno::EACCES)) {
            return Err(alloc::format!("non-root utimens result: {denied_time:?}"));
        }
        let denied_chmod = call_status(
            &client,
            root_file,
            Call::Chmod {
                mode: 0o600,
                path: b"/tmp/cred-root",
            },
        );
        if !matches!(denied_chmod, Err(Errno::EPERM) | Err(Errno::EACCES)) {
            return Err(alloc::format!("non-root chmod result: {denied_chmod:?}"));
        }
        let _ = client.close(root_file);
        let owner_file = open(&client, "file:/tmp/cred-user", READ | WRITE)?;
        call_status(
            &client,
            owner_file,
            Call::Utimens {
                path: b"/tmp/cred-user",
                atime: SetTime::Now,
                mtime: SetTime::Now,
                follow: true,
            },
        )
        .map_err(|error| alloc::format!("owner utimens: {}", error.description()))?;
        let _ = client.close(owner_file);
        raven_rt::println!("vfsd: names/credentials ok");
        Ok(())
    }

    fn call_status(
        client: &Client,
        file: raven_abi::types::Handle,
        call: Call<'_>,
    ) -> Result<(), Errno> {
        let request = CallRequest::new(call);
        let mut response = [0u8; 64];
        let length = client
            .call_typed(file, &request, &mut response)
            .map_err(|error| error)?;
        match CallResponse::decode(request.op(), &response[..length])
            .map_err(|_| Errno::EPROTO)?
        {
            CallResponse::Status(0) => Ok(()),
            CallResponse::Status(status) => Err(Errno(u16::try_from(status.unsigned_abs()).map_err(|_| Errno::EPROTO)?)),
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
