// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! One-shot read-write UFS client for the K55 qtest.
//!
//! It creates/updates/removes files, syncs, stops the server, runs the
//! `ufs-core` read-only checker on the same block device, restarts the server
//! and verifies that the data persisted.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use alloc::format;
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;

    use fsd_ufs::block::open_partition;
    use raven_abi::errno::Errno;
    use raven_abi::types::{Handle, prot};
    use raven_proto_fs::{
        Call, CallRequest, CallResponse, FILE_MAP_LEN, FileMapRequest, O_APPEND, O_CREAT, O_RDONLY,
        O_RDWR, O_WRONLY, PROT_READ, PROT_WRITE, S_IFCHR, S_IFIFO, S_IFMT, S_IFREG, SetTime,
        StatVfs,
    };
    use raven_proto_svc::{Op, State, Status};
    use raven_rt::entry;
    use raven_rt::fs;
    use raven_scheme::Client;
    use ufs_core::BlockIo;
    use ufs_core::check::{Mode, check};
    use ufs_core::mkfs::{MkfsOptions, format_journaled};

    entry!(main);

    const WRITE_PATH: &str = "file:/ufs/write.txt";
    const MOVED_PATH: &str = "file:/ufs/rwdir/moved.txt";
    const PERSIST_PATH: &str = "file:/ufs/persist.txt";

    fn main(_args: raven_rt::Args) -> i32 {
        match run() {
            Ok(()) => {
                raven_rt::println!("fsd-ufs-rw: probe ok");
                0
            }
            Err(message) => {
                raven_rt::eprintln!("fsd-ufs-rw: probe: {message}");
                1
            }
        }
    }

    fn run() -> Result<(), String> {
        fs::mount("/ufs", "ufs:").map_err(|error| format!("mount: {}", error.description()))?;
        raven_rt::println!("fsd-ufs-rw: probe mount ok");

        create_write_truncate()?;
        invalid_name()?;
        namespace()?;
        posix_operations()?;
        sparse_file()?;
        mmap_file()?;
        identity()?;
        persistence()?;
        refusal()?;
        journal()?;
        restricted_root()?;
        credentials()?;
        open_exhaustion()?;
        Ok(())
    }

    /// R05: an invalid UTF-8 UFS name through the vfsd provider byte-open fallback.
    fn invalid_name() -> Result<(), String> {
        const PATH: &[u8] = b"file:/ufs/\xff";
        let client = Client::new();
        let file = client
            .open_at(Handle::NONE, 3 | 4, 0o644, PATH)
            .map_err(|error| format!("invalid open: {}", error.description()))?;
        client
            .write(file, 0, b"invalid")
            .map_err(|error| format!("invalid write: {}", error.description()))?;
        let _ = client.close(file);
        let file = client
            .open_at(Handle::NONE, 1, 0, PATH)
            .map_err(|error| format!("invalid reopen: {}", error.description()))?;
        let mut data = [0u8; 7];
        let length = client
            .read(file, 0, &mut data)
            .map_err(|error| format!("invalid read: {}", error.description()))?;
        let _ = client.close(file);
        if &data[..length] != b"invalid" {
            return Err("invalid name read bytes".to_string());
        }
        let root = client
            .open("file:/", 1)
            .map_err(|error| format!("invalid root: {}", error.description()))?;
        let request = CallRequest::new(Call::Unlink { path: b"/ufs/\xff" });
        let mut response = [0u8; 64];
        let length = client
            .call_typed(root, &request, &mut response)
            .map_err(|error| format!("invalid unlink: {}", error.description()))?;
        let _ = client.close(root);
        match CallResponse::decode(request.op(), &response[..length])
            .map_err(|_| "invalid unlink decode".to_string())?
        {
            CallResponse::Status(0) => {}
            other => return Err(format!("invalid unlink status: {other:?}")),
        }
        raven_rt::println!("fsd-ufs-rw: probe invalid-name ok");
        Ok(())
    }

    fn create_write_truncate() -> Result<(), String> {
        let mut file = fs::open(WRITE_PATH, O_RDWR | O_CREAT)
            .map_err(|error| format!("create: {}", error.description()))?;
        file.write(b"first\n")
            .map_err(|error| format!("write: {}", error.description()))?;
        file.close()
            .map_err(|error| format!("close: {}", error.description()))?;
        let data = fs::read_to_vec(WRITE_PATH)
            .map_err(|error| format!("read back: {}", error.description()))?;
        if data.as_slice() != b"first\n" {
            return Err(format!("create/write read {} bytes", data.len()));
        }
        raven_rt::println!("fsd-ufs-rw: probe create/write ok");

        truncate_file(WRITE_PATH, 3)?;
        let data = fs::read_to_vec(WRITE_PATH)
            .map_err(|error| format!("read truncated: {}", error.description()))?;
        if data.as_slice() != b"fir" {
            return Err(format!("truncate left {} bytes", data.len()));
        }
        let mut file = fs::open(WRITE_PATH, O_WRONLY | O_APPEND)
            .map_err(|error| format!("append open: {}", error.description()))?;
        file.write(b"st\n")
            .map_err(|error| format!("append write: {}", error.description()))?;
        file.close()
            .map_err(|error| format!("append close: {}", error.description()))?;
        let data = fs::read_to_vec(WRITE_PATH)
            .map_err(|error| format!("read appended: {}", error.description()))?;
        if data.as_slice() != b"first\n" {
            return Err(format!("append left {} bytes", data.len()));
        }
        raven_rt::println!("fsd-ufs-rw: probe truncate/append ok");
        Ok(())
    }

    /// `raven_rt::fs::truncate` opens a write-only handle and then sends a
    /// CALL, which the kernel denies because CALL needs READ.  Open read-write
    /// directly so the truncate path itself is exercised.
    fn truncate_file(path: &str, size: u64) -> Result<(), String> {
        let client = Client::new();
        let handle = client
            .open(path, 3)
            .map_err(|error| format!("truncate open: {}", error.description()))?;
        let request = CallRequest::new(Call::Truncate { size });
        let mut encoded = [0u8; 32];
        let length = request
            .encode(&mut encoded)
            .map_err(|_| "encode TRUNCATE".to_string())?;
        let mut response = [0u8; 8];
        let result = client.call(handle, &encoded[..length], &mut response);
        let _ = client.close(handle);
        let length = result.map_err(|error| format!("truncate call: {}", error.description()))?;
        match CallResponse::decode(request.op(), &response[..length])
            .map_err(|_| "decode TRUNCATE".to_string())?
        {
            CallResponse::Status(0) => Ok(()),
            CallResponse::Status(status) => Err(format!("truncate status {status}")),
            other => Err(format!("truncate returned {other:?}")),
        }
    }

    /// Shrink a three-page file to `P+17`, reopen it, and grow it again. The surviving prefix
    /// must keep its bytes, the tail past the new EOF must read as zero, and the regrown hole
    /// must not expose the old page data.
    fn eof_transition() -> Result<(), String> {
        let path = "file:/ufs/eof.txt";
        let vfs_path = "/ufs/eof.txt";
        let payload = alloc::vec![b'A'; 3 * 4096];
        let mut file = fs::open(path, O_RDWR | O_CREAT)
            .map_err(|error| format!("eof create: {}", error.description()))?;
        file.write(&payload)
            .map_err(|error| format!("eof write: {}", error.description()))?;
        file.close()
            .map_err(|error| format!("eof close: {}", error.description()))?;

        let keep = 4096 + 17;
        truncate_file(path, keep)?;
        let stat = fs::stat(path).map_err(|error| format!("eof stat: {}", error.description()))?;
        if stat.size != keep {
            return Err(format!("eof shrink size={}", stat.size));
        }
        let data =
            fs::read_to_vec(path).map_err(|error| format!("eof read: {}", error.description()))?;
        if data.len() != keep as usize || data.iter().any(|byte| *byte != b'A') {
            return Err(format!("eof shrink left {} bytes", data.len()));
        }

        truncate_file(path, 2 * 4096)?;
        let data =
            fs::read_to_vec(path).map_err(|error| format!("eof grow: {}", error.description()))?;
        if data.len() != 2 * 4096 {
            return Err(format!("eof grow left {} bytes", data.len()));
        }
        if data[..keep as usize].iter().any(|byte| *byte != b'A') {
            return Err("eof grow lost the surviving prefix".to_string());
        }
        if data[keep as usize..].iter().any(|byte| *byte != 0) {
            return Err("eof grow exposed stale bytes".to_string());
        }
        fs::unlink(vfs_path).map_err(|error| format!("eof unlink: {}", error.description()))?;
        raven_rt::println!("fsd-ufs-rw: probe eof-transition ok");
        Ok(())
    }

    /// Keep a file open across its last unlink: the held description must still read the old
    /// bytes, a fresh pathname open must fail, and the allocator must not hand the inode to a
    /// second file while the description is held.
    fn pinned_unlink() -> Result<(), String> {
        let path = "file:/ufs/pinned.txt";
        let vfs_path = "/ufs/pinned.txt";
        let mut writer = fs::open(path, O_RDWR | O_CREAT)
            .map_err(|error| format!("pinned create: {}", error.description()))?;
        writer
            .write(b"pinned bytes")
            .map_err(|error| format!("pinned write: {}", error.description()))?;
        let mut reader = fs::open(path, O_RDONLY)
            .map_err(|error| format!("pinned read open: {}", error.description()))?;
        let pinned = writer
            .fstat()
            .map_err(|error| format!("pinned stat: {}", error.description()))?
            .ino;

        fs::unlink(vfs_path).map_err(|error| format!("pinned unlink: {}", error.description()))?;
        match fs::open(path, O_RDONLY) {
            Err(Errno::ENOENT) => {}
            Err(error) => return Err(format!("pinned reopen: {}", error.description())),
            Ok(_) => return Err("unlinked file still opens".to_string()),
        }
        let data = reader
            .read_to_vec()
            .map_err(|error| format!("pinned read: {}", error.description()))?;
        if data.as_slice() != b"pinned bytes" {
            return Err(format!("pinned read returned {} bytes", data.len()));
        }

        let reused = fs::open("file:/ufs/after-unlink", O_RDWR | O_CREAT)
            .map_err(|error| format!("pinned reuse create: {}", error.description()))?;
        let new_ino = reused
            .fstat()
            .map_err(|error| format!("pinned reuse stat: {}", error.description()))?
            .ino;
        if new_ino == pinned {
            return Err(format!("allocator reused live inode {pinned}"));
        }
        reused
            .close()
            .map_err(|error| format!("pinned reuse close: {}", error.description()))?;
        fs::unlink("/ufs/after-unlink")
            .map_err(|error| format!("pinned reuse unlink: {}", error.description()))?;

        writer
            .close()
            .map_err(|error| format!("pinned writer close: {}", error.description()))?;
        reader
            .close()
            .map_err(|error| format!("pinned reader close: {}", error.description()))?;
        match fs::open(path, O_RDONLY) {
            Err(Errno::ENOENT) => {}
            Err(error) => return Err(format!("pinned retired open: {}", error.description())),
            Ok(_) => return Err("retired file opens after the last close".to_string()),
        }
        raven_rt::println!("fsd-ufs-rw: probe pinned-unlink ok");
        Ok(())
    }

    fn namespace() -> Result<(), String> {
        fs::mkdir("/ufs/rwdir", 0o755)
            .map_err(|error| format!("mkdir: {}", error.description()))?;
        fs::rename("/ufs/write.txt", "/ufs/rwdir/moved.txt")
            .map_err(|error| format!("rename: {}", error.description()))?;
        let data = fs::read_to_vec(MOVED_PATH)
            .map_err(|error| format!("read renamed: {}", error.description()))?;
        if data.as_slice() != b"first\n" {
            return Err(format!("renamed file has {} bytes", data.len()));
        }

        fs::symlink("/ufs/rwdir/link", "moved.txt")
            .map_err(|error| format!("symlink: {}", error.description()))?;
        let target = fs::readlink("/ufs/rwdir/link")
            .map_err(|error| format!("readlink: {}", error.description()))?;
        if target != "moved.txt" {
            return Err(format!("readlink returned {target}"));
        }
        let data = fs::read_to_vec("file:/ufs/rwdir/link")
            .map_err(|error| format!("read through link: {}", error.description()))?;
        if data.as_slice() != b"first\n" {
            return Err(format!("link target has {} bytes", data.len()));
        }

        fs::chmod("/ufs/rwdir/moved.txt", 0o600)
            .map_err(|error| format!("chmod: {}", error.description()))?;
        let stat = fs::stat(MOVED_PATH)
            .map_err(|error| format!("stat renamed: {}", error.description()))?;
        if stat.mode & 0o777 != 0o600 || stat.mode & S_IFMT != S_IFREG {
            return Err(format!("renamed mode is {:o}", stat.mode));
        }
        let data = fs::read_to_vec("file:/ufs/rwdir/../rwdir/moved.txt")
            .map_err(|error| format!("parent dotdot: {}", error.description()))?;
        if data.as_slice() != b"first\n" {
            return Err(format!("parent dotdot has {} bytes", data.len()));
        }
        raven_rt::println!("fsd-ufs-rw: probe parent ok");
        raven_rt::println!("fsd-ufs-rw: probe mkdir/rename/symlink/chmod ok");
        Ok(())
    }

    fn posix_operations() -> Result<(), String> {
        fs::mkdir("/ufs/posix", 0o755)
            .map_err(|error| format!("posix mkdir: {}", error.description()))?;
        let mut file = fs::open("file:/ufs/posix/file", O_RDWR | O_CREAT)
            .map_err(|error| format!("posix create: {}", error.description()))?;
        file.write(b"link-data")
            .map_err(|error| format!("posix write: {}", error.description()))?;
        file.close()
            .map_err(|error| format!("posix close: {}", error.description()))?;

        call_root(Call::Link {
            path: b"/ufs/posix/hard",
            target: b"/ufs/posix/file",
        })?;
        let stat = fs::stat("file:/ufs/posix/hard")
            .map_err(|error| format!("link stat: {}", error.description()))?;
        if stat.nlink != 2 {
            return Err(format!("hard link count {}", stat.nlink));
        }

        call_root(Call::Chown {
            uid: 1000,
            gid: 100,
            path: b"/ufs/posix/file",
        })?;
        let stat = fs::stat("file:/ufs/posix/file")
            .map_err(|error| format!("chown stat: {}", error.description()))?;
        if (stat.uid, stat.gid) != (1000, 100) {
            return Err(format!("chown uid={} gid={}", stat.uid, stat.gid));
        }

        call_root(Call::Utimens {
            path: b"/ufs/posix/file",
            atime: SetTime::Set(111),
            mtime: SetTime::Set(222),
            follow: true,
        })?;
        let stat = fs::stat("file:/ufs/posix/file")
            .map_err(|error| format!("utimens stat: {}", error.description()))?;
        if (stat.atime, stat.mtime) != (111, 222) {
            return Err(format!("utimens atime={} mtime={}", stat.atime, stat.mtime));
        }

        call_root(Call::Mkfifo {
            mode: 0o640,
            path: b"/ufs/posix/fifo",
        })?;
        let stat = fs::stat("file:/ufs/posix/fifo")
            .map_err(|error| format!("fifo stat: {}", error.description()))?;
        if stat.mode & S_IFMT != S_IFIFO {
            return Err(format!("fifo mode {:o}", stat.mode));
        }
        call_root(Call::Mknod {
            mode: 0o020600,
            dev: 0,
            path: b"/ufs/posix/node",
        })?;
        let stat = fs::stat("file:/ufs/posix/node")
            .map_err(|error| format!("mknod stat: {}", error.description()))?;
        if stat.mode & S_IFMT != S_IFCHR {
            return Err(format!("mknod mode {:o}", stat.mode));
        }

        let client = Client::new();
        let root = client
            .open("file:/ufs/posix", 1)
            .map_err(|error| format!("statvfs open: {}", error.description()))?;
        let request = CallRequest::new(Call::Statvfs);
        let mut response = [0u8; 128];
        let result = client.call_typed(root, &request, &mut response);
        let _ = client.close(root);
        let length = result.map_err(|error| format!("statvfs call: {}", error.description()))?;
        match CallResponse::decode(request.op(), &response[..length])
            .map_err(|_| "statvfs decode".to_string())?
        {
            CallResponse::StatVfs { status: 0, statvfs } => check_statvfs(&statvfs)?,
            CallResponse::StatVfs { status, .. } | CallResponse::Status(status) => {
                return Err(format!("statvfs status {status}"));
            }
            other => return Err(format!("statvfs response {other:?}")),
        }

        raven_rt::println!("fsd-ufs-rw: probe posix operations ok");
        Ok(())
    }

    fn mmap_file() -> Result<(), String> {
        let path = "file:/ufs/mmap";
        let mut file = fs::open(path, O_RDWR | O_CREAT)
            .map_err(|error| format!("mmap create: {}", error.description()))?;
        let data = [0x42u8; 8192];
        file.write(&data)
            .map_err(|error| format!("mmap write: {}", error.description()))?;
        file.close()
            .map_err(|error| format!("mmap close: {}", error.description()))?;
        let client = Client::new();
        let handle = client
            .open(path, 3)
            .map_err(|error| format!("mmap open: {}", error.description()))?;
        let request = FileMapRequest::new(0, 8192, true, PROT_READ | PROT_WRITE);
        let mut encoded = [0u8; FILE_MAP_LEN];
        request
            .encode(&mut encoded)
            .map_err(|_| "mmap encode".to_string())?;
        let length = FILE_MAP_LEN;
        let mut response = [0u8; 8];
        let count = client
            .call(handle, &encoded[..length], &mut response)
            .map_err(|error| format!("mmap call: {}", error.description()))?;
        if count < 8 {
            return Err(format!("mmap response {count}"));
        }
        let object = Handle(u32::from_le_bytes(
            response[..4]
                .try_into()
                .map_err(|_| "mmap handle".to_string())?,
        ));
        let address =
            raven_rt::sys::map_object(object, 0, 8192, (prot::READ | prot::WRITE) as usize, true)
                .map_err(|error| format!("mmap map: {}", error.description()))?;
        raven_rt::sys::copy_to_mapping(address, b"UFS!");
        raven_rt::sys::msync(Handle::SELF_PROC, address, 8192, 4)
            .map_err(|error| format!("mmap msync: {}", error.description()))?;
        raven_rt::sys::unmap(Handle::SELF_PROC, address, 8192)
            .map_err(|error| format!("mmap unmap: {}", error.description()))?;
        let _ = raven_rt::sys::handle_close(object);
        let _ = client.close(handle);
        let contents =
            fs::read_to_vec(path).map_err(|error| format!("mmap read: {}", error.description()))?;
        if contents.get(..4) != Some(b"UFS!") {
            return Err("mmap write-back".to_string());
        }
        raven_rt::println!("fsd-ufs-rw: probe mmap ok");
        Ok(())
    }

    /// VF05 UFS identity: absolute overlapping windows, hard link/rename, held unlink and
    /// actual inode reuse after the last pin.
    fn identity() -> Result<(), String> {
        const PAGE: usize = 4096;
        let client = Client::new();
        let path = "file:/ufs/ident";
        let mut content = alloc::vec![0u8; 3 * PAGE];
        for (index, byte) in content.iter_mut().enumerate() {
            *byte = 0x30u8.wrapping_add(u8::try_from(index / PAGE).unwrap_or(0));
        }
        {
            let mut file = fs::open(path, O_RDWR | O_CREAT)
                .map_err(|error| format!("identity create: {}", error.description()))?;
            file.write(&content)
                .map_err(|error| format!("identity write: {}", error.description()))?;
            file.close()
                .map_err(|error| format!("identity close: {}", error.description()))?;
        }
        let ino = fs::stat(path)
            .map_err(|error| format!("identity stat: {}", error.description()))?
            .ino;

        // Two shared grants on one live file: a whole-file window and a one-page window at
        // page one. Both map absolute object pages.
        let first = client
            .open(path, 3)
            .map_err(|error| format!("identity first open: {}", error.description()))?;
        let second = client
            .open(path, 3)
            .map_err(|error| format!("identity second open: {}", error.description()))?;
        let whole_object = mmap_attach(&client, first, 0, 3 * PAGE, true)?;
        let slice_object = mmap_attach(&client, second, PAGE as u64, 2 * PAGE, true)?;
        let whole = map_shared(whole_object, 0, 3 * PAGE)?;
        let slice = map_shared(slice_object, PAGE, 2 * PAGE)?;
        expect_byte(whole + PAGE, 0x31, "UFS whole-file page one")?;
        expect_byte(slice, 0x31, "UFS one-page overlap page one")?;
        expect_byte(whole + 2 * PAGE, 0x32, "UFS whole-file page two")?;
        expect_byte(slice + PAGE, 0x32, "UFS one-page overlap page two")?;
        raven_rt::sys::copy_to_mapping(whole + PAGE, &[0x99]);
        expect_byte(slice, 0x99, "UFS shared store across windows")?;

        // Hard link and rename keep the same live backing.
        let directory = client
            .open("file:/ufs", 1 | 64)
            .map_err(|error| format!("identity dir open: {}", error.description()))?;
        if call_handle_code(
            &client,
            directory,
            Call::Link {
                path: b"ident-link",
                target: b"ident",
            },
        )? != 0
        {
            return Err("identity hard link failed".to_string());
        }
        let linked = client
            .open("file:/ufs/ident-link", 3)
            .map_err(|error| format!("identity link open: {}", error.description()))?;
        let linked_object = mmap_attach(&client, linked, 0, PAGE, true)?;
        let linked_map = map_shared(linked_object, 0, PAGE)?;
        raven_rt::sys::copy_to_mapping(linked_map, &[0x77]);
        expect_byte(whole, 0x77, "UFS hard link shares the backing")?;
        fs::rename("/ufs/ident-link", "/ufs/ident-renamed")
            .map_err(|error| format!("identity rename: {}", error.description()))?;
        let renamed = client
            .open("file:/ufs/ident-renamed", 3)
            .map_err(|error| format!("identity renamed open: {}", error.description()))?;
        let renamed_object = mmap_attach(&client, renamed, 0, PAGE, true)?;
        let renamed_map = map_shared(renamed_object, 0, PAGE)?;
        expect_byte(renamed_map, 0x77, "UFS rename keeps the backing")?;

        // Remove both names while the mappings are live; the pinned LiveNode keeps the bytes.
        fs::unlink("/ufs/ident")
            .map_err(|error| format!("identity unlink: {}", error.description()))?;
        fs::unlink("/ufs/ident-renamed")
            .map_err(|error| format!("identity renamed unlink: {}", error.description()))?;
        expect_byte(renamed_map, 0x77, "UFS held unlink keeps the bytes")?;
        expect_byte(whole, 0x77, "UFS held unlink keeps the old mapping")?;

        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, whole, 3 * PAGE);
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, slice, 2 * PAGE);
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, linked_map, PAGE);
        let _ = raven_rt::sys::unmap(Handle::SELF_PROC, renamed_map, PAGE);
        let _ = raven_rt::sys::handle_close(whole_object);
        let _ = raven_rt::sys::handle_close(slice_object);
        let _ = raven_rt::sys::handle_close(linked_object);
        let _ = raven_rt::sys::handle_close(renamed_object);
        let _ = client.close(first);
        let _ = client.close(second);
        let _ = client.close(linked);
        let _ = client.close(renamed);
        let _ = client.close(directory);
        // Let vfsd retire the last lease and fsd-ufs call inactive before reuse.
        let _ = raven_rt::sys::nanosleep(500_000_000);

        // Force actual inode reuse: create one-page files in the same directory until the
        // allocator returns the retired inode. The new file's sentinel must be read through a
        // new backing; an ino-only key would reach the retired mapping's bytes or fail.
        let mut reused = None;
        for attempt in 0..64 {
            let reuse_path = alloc::format!("/ufs/ident-reuse-{attempt}");
            let attempt_path = alloc::format!("file:{reuse_path}");
            let sentinel = 0x5cu8.wrapping_add(u8::try_from(attempt).unwrap_or(0));
            let mut file = fs::open(&reuse_path, O_RDWR | O_CREAT)
                .map_err(|error| format!("reuse create: {}", error.description()))?;
            file.write(&alloc::vec![sentinel; PAGE])
                .map_err(|error| format!("reuse write: {}", error.description()))?;
            file.close()
                .map_err(|error| format!("reuse close: {}", error.description()))?;
            let stat = fs::stat(&reuse_path)
                .map_err(|error| format!("reuse stat: {}", error.description()))?;
            if stat.ino != ino {
                fs::unlink(&reuse_path)
                    .map_err(|error| format!("reuse unlink: {}", error.description()))?;
                let _ = raven_rt::sys::nanosleep(10_000_000);
                continue;
            }
            let handle = client
                .open(&attempt_path, 3)
                .map_err(|error| format!("reuse open: {}", error.description()))?;
            let object = mmap_attach(&client, handle, 0, PAGE, true)?;
            let address = map_shared(object, 0, PAGE)?;
            expect_byte(address, sentinel, "reuse reads the new incarnation")?;
            let _ = raven_rt::sys::unmap(Handle::SELF_PROC, address, PAGE);
            let _ = raven_rt::sys::handle_close(object);
            let _ = client.close(handle);
            fs::unlink(&reuse_path)
                .map_err(|error| format!("reuse final unlink: {}", error.description()))?;
            reused = Some(stat.ino);
            break;
        }
        let Some(reused) = reused else {
            return Err(format!("identity: inode {ino} was not reused"));
        };
        raven_rt::println!("fsd-ufs-rw: probe identity ok ino={reused}");
        Ok(())
    }

    fn mmap_attach(
        client: &Client,
        file: Handle,
        offset: u64,
        len: usize,
        shared: bool,
    ) -> Result<Handle, String> {
        let request = FileMapRequest::new(offset, len as u64, shared, PROT_READ | PROT_WRITE);
        let mut encoded = [0u8; FILE_MAP_LEN];
        request
            .encode(&mut encoded)
            .map_err(|_| "identity mmap encode".to_string())?;
        let length = FILE_MAP_LEN;
        let mut response = [0u8; 8];
        let count = client
            .call(file, &encoded[..length], &mut response)
            .map_err(|error| format!("identity mmap call: {}", error.description()))?;
        if count < 8 {
            return Err(format!("identity mmap response {count}"));
        }
        let handle = u32::from_le_bytes(
            response[..4]
                .try_into()
                .map_err(|_| "identity mmap handle".to_string())?,
        );
        Ok(Handle(handle))
    }

    fn map_shared(object: Handle, offset: usize, len: usize) -> Result<usize, String> {
        raven_rt::sys::map_object(
            object,
            offset,
            len,
            (prot::READ | prot::WRITE) as usize,
            true,
        )
        .map_err(|error| format!("identity map: {}", error.description()))
    }

    fn expect_byte(address: usize, expected: u8, what: &str) -> Result<(), String> {
        let mut byte = [0u8; 1];
        raven_rt::sys::copy_from_mapping(address, &mut byte);
        if byte[0] != expected {
            return Err(format!(
                "{what}: byte={:#x} expected={expected:#x}",
                byte[0]
            ));
        }
        Ok(())
    }

    fn sparse_file() -> Result<(), String> {
        let path = "file:/ufs/posix/sparse";
        let file = fs::open(path, O_RDWR | O_CREAT)
            .map_err(|error| format!("sparse create: {}", error.description()))?;
        file.close()
            .map_err(|error| format!("sparse close: {}", error.description()))?;
        truncate_file(path, 1024 * 1024)?;
        let stat =
            fs::stat(path).map_err(|error| format!("sparse stat: {}", error.description()))?;
        if stat.size != 1024 * 1024 || stat.blocks * 512 >= stat.size / 4 {
            return Err(format!("sparse size={} blocks={}", stat.size, stat.blocks));
        }
        let mut file = fs::open(path, O_RDONLY)
            .map_err(|error| format!("sparse open: {}", error.description()))?;
        let mut data = [0xffu8; 4096];
        let mut position = 0usize;
        while position < 512 * 1024 + data.len() {
            let read = file
                .read(&mut data)
                .map_err(|error| format!("sparse read: {}", error.description()))?;
            if read == 0 {
                return Err("sparse file ended early".to_string());
            }
            if data[..read].iter().any(|byte| *byte != 0) {
                return Err("sparse hole did not read as zeros".to_string());
            }
            position += read;
        }
        file.close()
            .map_err(|error| format!("sparse close: {}", error.description()))?;
        raven_rt::println!("fsd-ufs-rw: probe sparse ok");
        Ok(())
    }

    fn check_statvfs(statvfs: &StatVfs) -> Result<(), String> {
        if statvfs.block_size == 0
            || statvfs.blocks == 0
            || statvfs.free_blocks > statvfs.blocks
            || statvfs.name_max == 0
        {
            return Err(format!("statvfs {statvfs:?}"));
        }
        Ok(())
    }

    fn call_root(call: Call<'_>) -> Result<(), String> {
        let client = Client::new();
        let root = client
            .open("file:/", 1)
            .map_err(|error| format!("root open: {}", error.description()))?;
        let request = CallRequest::new(call);
        let mut response = [0u8; 512];
        let result = client.call_typed(root, &request, &mut response);
        let _ = client.close(root);
        let length = result.map_err(|error| format!("root call: {}", error.description()))?;
        match CallResponse::decode(request.op(), &response[..length])
            .map_err(|_| "root response decode".to_string())?
        {
            CallResponse::Status(0) => Ok(()),
            CallResponse::Status(status)
            | CallResponse::Readlink { status, .. }
            | CallResponse::StatFs { status, .. }
            | CallResponse::StatVfs { status, .. }
            | CallResponse::Stat { status, .. } => {
                Err(format!("root status {status} op={}", request.op()))
            }
        }
    }

    fn persistence() -> Result<(), String> {
        let mut file = fs::open(PERSIST_PATH, O_RDWR | O_CREAT)
            .map_err(|error| format!("persist create: {}", error.description()))?;
        file.write(b"persist\n")
            .map_err(|error| format!("persist write: {}", error.description()))?;
        file.close()
            .map_err(|error| format!("persist close: {}", error.description()))?;

        fs::unlink("/ufs/rwdir/moved.txt")
            .map_err(|error| format!("unlink: {}", error.description()))?;
        match fs::open(MOVED_PATH, O_RDWR) {
            Err(Errno::ENOENT) => {}
            Err(error) => return Err(format!("unlinked open: {}", error.description())),
            Ok(_) => return Err("unlinked file still opens".to_string()),
        }
        fs::unlink("/ufs/rwdir/link")
            .map_err(|error| format!("unlink link: {}", error.description()))?;
        fs::rmdir("/ufs/rwdir").map_err(|error| format!("rmdir: {}", error.description()))?;
        let entries = fs::read_dir("file:/ufs")
            .map_err(|error| format!("readdir: {}", error.description()))?;
        if entries.iter().any(|entry| entry.name == "rwdir") {
            return Err("rwdir survived rmdir".to_string());
        }
        raven_rt::println!("fsd-ufs-rw: probe unlink/rmdir ok");

        fs::sync().map_err(|error| format!("sync: {}", error.description()))?;
        raven_rt::println!("fsd-ufs-rw: probe fsync ok");

        fs::umount("/ufs").map_err(|error| format!("umount: {}", error.description()))?;
        raven_rt::println!("fsd-ufs-rw: probe umount ok");

        let client = Client::new();
        svc_control(&client, "fsd-ufs", Op::Stop)?;
        wait_state(&client, "fsd-ufs", State::Stopped)?;
        raven_rt::println!("fsd-ufs-rw: probe server stopped");

        let mut disk = open_partition("block:0", 1)?;
        let report =
            check(&mut disk, Mode::ReadOnly).map_err(|error| format!("ufs-fsck: {error}"))?;
        if !report.clean_after {
            for finding in &report.findings {
                raven_rt::println!(
                    "fsd-ufs-rw: fsck phase={} problem={:?} inode={:?} block={:?}",
                    finding.phase,
                    finding.problem,
                    finding.inode,
                    finding.block
                );
            }
            return Err(format!(
                "ufs-fsck reported {} findings",
                report.findings.len()
            ));
        }
        raven_rt::println!("fsd-ufs-rw: ufs-fsck -n clean");

        svc_control(&client, "fsd-ufs", Op::Start)?;
        wait_state(&client, "fsd-ufs", State::Running)?;
        raven_rt::println!("fsd-ufs-rw: probe server restarted");

        fs::mount("/ufs", "ufs:").map_err(|error| format!("remount: {}", error.description()))?;
        let data = fs::read_to_vec(PERSIST_PATH)
            .map_err(|error| format!("read persisted: {}", error.description()))?;
        if data.as_slice() != b"persist\n" {
            return Err(format!("persisted file has {} bytes", data.len()));
        }
        let entries = fs::read_dir("file:/ufs")
            .map_err(|error| format!("remount readdir: {}", error.description()))?;
        if entries.iter().any(|entry| entry.name == "rwdir") {
            return Err("rwdir reappeared after remount".to_string());
        }
        fs::umount("/ufs").map_err(|error| format!("remount umount: {}", error.description()))?;
        raven_rt::println!("fsd-ufs-rw: probe remount ok");

        fs::mount("/ufs", "ufs:")
            .map_err(|error| format!("crash mount: {}", error.description()))?;
        let mut file = fs::open("file:/ufs/crash.txt", O_RDWR | O_CREAT)
            .map_err(|error| format!("crash create: {}", error.description()))?;
        file.write(b"crash-checkpoint")
            .map_err(|error| format!("crash write: {}", error.description()))?;
        file.close()
            .map_err(|error| format!("crash close: {}", error.description()))?;
        let client = Client::new();
        let _ = fs::umount("/ufs");
        svc_control(&client, "fsd-ufs", Op::Stop)?;
        wait_state(&client, "fsd-ufs", State::Stopped)?;
        let mut disk = open_partition("block:0", 1)?;
        let (findings, clean) = match check(&mut disk, Mode::ReadOnly) {
            Ok(report) => {
                for finding in &report.findings {
                    raven_rt::println!(
                        "fsd-ufs-rw: probe crash finding phase={} problem={:?} inode={:?} block={:?}",
                        finding.phase,
                        finding.problem,
                        finding.inode,
                        finding.block
                    );
                }
                (report.findings.len(), report.clean_after)
            }
            Err(_) => (usize::MAX, false),
        };
        raven_rt::println!("fsd-ufs-rw: probe crash findings={findings} clean={clean}");
        let replay = if svc_control(&client, "fsd-ufs", Op::Start).is_err()
            || wait_state(&client, "fsd-ufs", State::Running).is_err()
        {
            "fail-closed"
        } else {
            match fs::mount("/ufs", "ufs:") {
                Ok(()) => {
                    let _ = fs::read_to_vec("file:/ufs/crash.txt");
                    let _ = fs::umount("/ufs");
                    "mounted"
                }
                Err(_) => "fail-closed",
            }
        };
        raven_rt::println!("fsd-ufs-rw: probe crash replay={replay}");
        raven_rt::println!("fsd-ufs-rw: probe crash ok");
        Ok(())
    }

    /// Corrupt the superblock magic so `fsd-ufs` must refuse to mount, then restore it and
    /// verify a clean image mounts again.
    fn refusal() -> Result<(), String> {
        let client = Client::new();
        svc_control(&client, "fsd-ufs", Op::Stop)?;
        wait_state(&client, "fsd-ufs", State::Stopped)?;

        // UFS2 magic lives at the superblock (8192) plus 1372 bytes.
        let magic_offset = 8192u64 + 1372;
        let mut magic = [0u8; 4];
        {
            let mut disk = open_partition("block:0", 1)?;
            disk.read_at(magic_offset, &mut magic)
                .map_err(|_| "read magic".to_string())?;
            let zero = [0u8; 4];
            disk.write_at(magic_offset, &zero)
                .map_err(|_| "corrupt magic".to_string())?;
        }

        svc_control(&client, "fsd-ufs", Op::Start)?;
        if reaches_running(&client) {
            return Err("fsd-ufs mounted a corrupted image".to_string());
        }
        raven_rt::println!("fsd-ufs-rw: probe refuse ok");

        {
            let mut disk = open_partition("block:0", 1)?;
            disk.write_at(magic_offset, &magic)
                .map_err(|_| "restore magic".to_string())?;
        }
        // The refused start waits out the readiness timeout; once svcd marks it failed,
        // restart it and verify the restored clean image mounts.
        let _ = wait_state(&client, "fsd-ufs", State::Failed);
        let _ = svc_control(&client, "fsd-ufs", Op::Start);
        wait_state(&client, "fsd-ufs", State::Running)?;
        let _ = fs::umount("/ufs");
        fs::mount("/ufs", "ufs:")
            .map_err(|error| format!("refuse-clean mount: {}", error.description()))?;
        let _ = fs::read_to_vec(PERSIST_PATH);
        fs::umount("/ufs")
            .map_err(|error| format!("refuse-clean umount: {}", error.description()))?;
        raven_rt::println!("fsd-ufs-rw: probe refuse-clean ok");
        Ok(())
    }

    fn reaches_running(client: &Client) -> bool {
        for _ in 0..300 {
            if service_state(client, "fsd-ufs").is_ok_and(|state| state == State::Running) {
                return true;
            }
            let _ = raven_rt::nanosleep(10_000_000);
        }
        false
    }

    /// Format a journaled image, restart fsd-ufs on it, and verify a writable journaled mount.
    fn journal() -> Result<(), String> {
        let client = Client::new();
        let _ = svc_control(&client, "fsd-ufs", Op::Stop);
        wait_state(&client, "fsd-ufs", State::Stopped)?;

        let disk = open_partition("block:0", 1)?;
        let options = MkfsOptions {
            size: disk.size_bytes(),
            version: 2,
            block_size: 4096,
            fragment_size: 512,
            bytes_per_inode: 4096,
            minfree: 5,
            label: "p5f",
            timestamp: 0,
        };
        let ufs = format_journaled(disk, &options, 1024 * 1024)
            .map_err(|error| format!("journal format: {error:?}"))?;
        let _ = ufs
            .unmount()
            .map_err(|error| format!("journal unmount: {error:?}"))?;

        svc_control(&client, "fsd-ufs", Op::Start)?;
        wait_state(&client, "fsd-ufs", State::Running)?;
        fs::mount("/ufs", "ufs:")
            .map_err(|error| format!("journal mount: {}", error.description()))?;
        let mut file = fs::open("file:/ufs/jtest", O_RDWR | O_CREAT)
            .map_err(|error| format!("journal create: {}", error.description()))?;
        file.write(b"journal-data")
            .map_err(|error| format!("journal write: {}", error.description()))?;
        file.close()
            .map_err(|error| format!("journal close: {}", error.description()))?;
        fs::sync().map_err(|error| format!("journal sync: {}", error.description()))?;
        let data = fs::read_to_vec("file:/ufs/jtest")
            .map_err(|error| format!("journal read: {}", error.description()))?;
        if data.as_slice() != b"journal-data" {
            return Err(format!("journal read {} bytes", data.len()));
        }
        raven_rt::println!("fsd-ufs-rw: probe journal mount ok");
        fs::umount("/ufs").map_err(|error| format!("journal umount: {}", error.description()))?;
        Ok(())
    }

    /// R05 restricted root: a pinned path CALL (chmod) is confined by provider ancestry, an
    /// outside path is ENOENT, and an operation without a pinned provider form is refused.
    fn restricted_root() -> Result<(), String> {
        fs::mount("/ufs", "ufs:")
            .map_err(|error| format!("jail mount: {}", error.description()))?;
        match fs::mkdir("/ufs/jail", 0o755) {
            Ok(()) | Err(Errno::EEXIST) => {}
            Err(error) => return Err(format!("jail mkdir: {}", error.description())),
        }
        let mut file = fs::open("file:/ufs/jail/inside", O_RDWR | O_CREAT)
            .map_err(|error| format!("jail create: {}", error.description()))?;
        file.write(b"jail-data")
            .map_err(|error| format!("jail write: {}", error.description()))?;
        file.close()
            .map_err(|error| format!("jail close: {}", error.description()))?;

        raven_rt::proc::chroot("/ufs/jail")
            .map_err(|error| format!("jail chroot: {}", error.description()))?;
        call_root(Call::Chmod {
            mode: 0o600,
            path: b"/inside",
        })?;
        let stat = fs::stat("file:/inside")
            .map_err(|error| format!("jail stat: {}", error.description()))?;
        if stat.mode & 0o777 != 0o600 {
            return Err(format!("jail chmod mode={:o}", stat.mode & 0o777));
        }
        match fs::stat("file:/outside") {
            Err(Errno::ENOENT) => {}
            other => return Err(format!("jail escape was not ENOENT: {other:?}")),
        }
        // The pinned create/lookup forms are provider-checked and confined.
        call_root(Call::Mkdir {
            mode: 0o755,
            path: b"/new",
        })?;
        call_root(Call::Rename {
            from: b"/new",
            to: b"/renamed",
        })?;
        call_root(Call::Link {
            path: b"/hard",
            target: b"/inside",
        })?;
        let hard = fs::stat("file:/hard")
            .map_err(|error| format!("jail hard stat: {}", error.description()))?;
        if hard.nlink != 2 {
            return Err(format!("jail hard nlink {}", hard.nlink));
        }
        call_root(Call::Symlink {
            path: b"/link",
            target: b"inside",
        })?;
        let target = call_root_readlink(Call::Readlink { path: b"/link" })?;
        if target != b"inside" {
            return Err(format!("jail readlink {target:?}"));
        }
        call_root(Call::Access {
            mode: 4,
            path: b"/inside",
        })?;
        let denied = call_root_code(Call::Access {
            mode: 1,
            path: b"/inside",
        })?;
        if denied != -i32::from(Errno::EACCES.0) {
            return Err(format!("jail access status {denied}"));
        }
        raven_rt::println!("fsd-ufs-rw: probe restricted-root ok");
        Ok(())
    }

    fn call_root_code(call: Call<'_>) -> Result<i32, String> {
        let client = Client::new();
        let root = client
            .open("file:/", 1)
            .map_err(|error| format!("root open: {}", error.description()))?;
        let request = CallRequest::new(call);
        let mut response = [0u8; 512];
        let result = client.call_typed(root, &request, &mut response);
        let _ = client.close(root);
        let length = result.map_err(|error| {
            format!("root code op={} err={}", request.op(), error.description())
        })?;
        match CallResponse::decode(request.op(), &response[..length])
            .map_err(|_| "root response decode".to_string())?
        {
            CallResponse::Status(status) => Ok(status),
            _ => Err("unexpected root response".to_string()),
        }
    }

    fn call_root_readlink(call: Call<'_>) -> Result<Vec<u8>, String> {
        let client = Client::new();
        let root = client
            .open("file:/", 1)
            .map_err(|error| format!("root open: {}", error.description()))?;
        let request = CallRequest::new(call);
        let mut response = [0u8; 512];
        let result = client.call_typed(root, &request, &mut response);
        let _ = client.close(root);
        let length = result.map_err(|error| format!("root call: {}", error.description()))?;
        match CallResponse::decode(request.op(), &response[..length])
            .map_err(|_| "root response decode".to_string())?
        {
            CallResponse::Readlink { status: 0, target } => Ok(target.to_vec()),
            other => Err(format!("unexpected root readlink: {other:?}")),
        }
    }

    /// R05 names/credentials on the mounted UFS: actor authority, real-ID access, group
    /// ordering, lchown-vs-chown and explicit/NOW/OMIT, all through the `file:` broker.
    fn credentials() -> Result<(), String> {
        for (path, data) in [
            ("/cred-root", b"root".as_slice()),
            ("/cred-own", b"own".as_slice()),
            ("/cred-target", b"target".as_slice()),
            ("/cred-g200", b"g200".as_slice()),
            ("/cred-g300", b"g300".as_slice()),
            ("/cred-g400", b"g400".as_slice()),
            ("/ro", b"readonly".as_slice()),
            ("/real", b"real".as_slice()),
            ("/real-group", b"rg".as_slice()),
        ] {
            let mut file = fs::open(&format!("file:{path}"), O_RDWR | O_CREAT)
                .map_err(|error| format!("cred create {path}: {}", error.description()))?;
            file.write(data)
                .map_err(|error| format!("cred write {path}: {}", error.description()))?;
            file.close()
                .map_err(|error| format!("cred close {path}: {}", error.description()))?;
        }
        fs::symlink("/cred-link", "cred-target")
            .map_err(|error| format!("cred link: {}", error.description()))?;
        call_root(Call::Chmod {
            mode: 0o600,
            path: b"/cred-root",
        })?;
        call_root(Call::Chmod {
            mode: 0o444,
            path: b"/ro",
        })?;
        for (path, uid, gid, mode) in [
            (b"/cred-own".as_slice(), 1000, 100, 0o600),
            (b"/cred-target".as_slice(), 1000, 100, 0o600),
            (b"/cred-g200".as_slice(), 2000, 200, 0o640),
            (b"/cred-g300".as_slice(), 2000, 300, 0o640),
            (b"/cred-g400".as_slice(), 2000, 400, 0o640),
            (b"/real".as_slice(), 0, 0, 0o600),
            (b"/real-group".as_slice(), 0, 500, 0o640),
        ] {
            call_root(Call::Chown { uid, gid, path })?;
            call_root(Call::Chmod { mode, path })?;
        }
        // Open the root-owned file as the opener identity; the fchown below must use the
        // authenticated caller, not this opener.
        let client = Client::new();
        let inside = client
            .open("file:/inside", 1)
            .map_err(|error| format!("cred inside: {}", error.description()))?;

        // access(2) uses the real ids; the effective root may still chmod.
        raven_rt::proc::setresuid_ex(1000, 0, 0)
            .map_err(|error| format!("cred setresuid_ex: {}", error.description()))?;
        if call_root_code(Call::Access {
            mode: 4,
            path: b"/real",
        })? != -i32::from(Errno::EACCES.0)
        {
            return Err("ufs access used effective uid".to_string());
        }
        call_root(Call::Chmod {
            mode: 0o600,
            path: b"/real",
        })?;
        raven_rt::proc::setresuid_ex(0, 0, 0)
            .map_err(|error| format!("cred restore uid: {}", error.description()))?;

        raven_rt::proc::setresuid_ex(1000, 0, 0)
            .map_err(|error| format!("cred gid uid: {}", error.description()))?;
        raven_rt::proc::setgroups(&[200])
            .map_err(|error| format!("cred setgroups: {}", error.description()))?;
        raven_rt::proc::setresgid_ex(1000, 0, 0)
            .map_err(|error| format!("cred setresgid_ex: {}", error.description()))?;
        if call_root_code(Call::Access {
            mode: 4,
            path: b"/real-group",
        })? != -i32::from(Errno::EACCES.0)
        {
            return Err("ufs access used effective gid".to_string());
        }
        if call_root_code(Call::Access {
            mode: 4,
            path: b"/cred-g200",
        })? != 0
        {
            return Err("ufs supplementary group access denied".to_string());
        }
        if call_root_code(Call::Access {
            mode: 4,
            path: b"/cred-g300",
        })? != -i32::from(Errno::EACCES.0)
        {
            return Err("ufs access ignored the group set".to_string());
        }
        raven_rt::proc::setresgid_ex(0, 0, 0)
            .map_err(|error| format!("cred restore gid: {}", error.description()))?;
        raven_rt::proc::setresuid_ex(0, 0, 0)
            .map_err(|error| format!("cred restore gid uid: {}", error.description()))?;

        raven_rt::proc::setgroups(&[200, 300])
            .map_err(|error| format!("cred setgroups two: {}", error.description()))?;
        raven_rt::proc::setresgid(1000)
            .map_err(|error| format!("cred setresgid: {}", error.description()))?;
        raven_rt::proc::setresuid(1000)
            .map_err(|error| format!("cred setresuid: {}", error.description()))?;

        // The pre-opened root-owned OFD must not lend root authority to the caller.
        let opener_denied = call_handle_code(
            &client,
            inside,
            Call::Fchown {
                uid: 1000,
                gid: u32::MAX,
            },
        );
        if !denied(opener_denied) {
            return Err("ufs opener fchown was not denied".to_string());
        }
        if !denied(call_root_code(Call::Chown {
            uid: 1000,
            gid: u32::MAX,
            path: b"/inside",
        })) {
            return Err("ufs non-owner chown was not denied".to_string());
        }
        let before = call_root_stat(Call::Lstat { path: b"/inside" })?;
        if !denied(call_root_code(Call::Chmod {
            mode: 0o666,
            path: b"/inside",
        })) {
            return Err("ufs non-owner chmod was not denied".to_string());
        }
        let after = call_root_stat(Call::Lstat { path: b"/inside" })?;
        if (before.uid, before.gid, before.mode) != (after.uid, after.gid, after.mode) {
            return Err("ufs denied chmod changed the file".to_string());
        }

        match fs::open("file:/cred-root", O_WRONLY).map(|_| ()) {
            Err(Errno::EACCES) => {}
            Err(error) => {
                return Err(format!(
                    "ufs non-root write-only open: {}",
                    error.description()
                ));
            }
            Ok(()) => return Err("ufs non-root write-only open succeeded".to_string()),
        }
        let mut ro = fs::open("file:/ro", O_RDONLY)
            .map_err(|error| format!("ufs ro open: {}", error.description()))?;
        let mut ro_data = [0u8; 16];
        let ro_len = ro
            .read(&mut ro_data)
            .map_err(|error| format!("ufs ro read: {}", error.description()))?;
        ro.close()
            .map_err(|error| format!("ufs ro close: {}", error.description()))?;
        if &ro_data[..ro_len] != b"readonly" {
            return Err("ufs ro bytes".to_string());
        }
        match fs::open("file:/ro", O_WRONLY).map(|_| ()) {
            Err(Errno::EACCES) => {}
            Err(error) => return Err(format!("ufs 0444 write-only open: {}", error.description())),
            Ok(()) => return Err("ufs 0444 write-only open succeeded".to_string()),
        }
        for (path, expected) in [("/cred-g200", 0), ("/cred-g300", 0), ("/cred-g400", -13)] {
            let code = call_root_code(Call::Access {
                mode: 4,
                path: path.as_bytes(),
            })?;
            if code != expected {
                return Err(format!("ufs group access {path} -> {code}"));
            }
        }

        let own = fs::open("file:/cred-own", O_RDWR)
            .map_err(|error| format!("ufs own open: {}", error.description()))?;
        call_root(Call::Chown {
            uid: 1000,
            gid: u32::MAX,
            path: b"/cred-own",
        })?;
        if !denied(call_root_code(Call::Chown {
            uid: 0,
            gid: u32::MAX,
            path: b"/cred-own",
        })) {
            return Err("ufs owner chown to root was not denied".to_string());
        }
        if !denied(call_root_code(Call::Chown {
            uid: u32::MAX,
            gid: 400,
            path: b"/cred-own",
        })) {
            return Err("ufs owner chown to foreign group was not denied".to_string());
        }
        call_root(Call::Chown {
            uid: u32::MAX,
            gid: 200,
            path: b"/cred-own",
        })?;
        call_root(Call::Chmod {
            mode: 0o640,
            path: b"/cred-own",
        })?;
        let stat = call_root_stat(Call::Lstat { path: b"/cred-own" })?;
        if stat.mode & 0o777 != 0o640 || stat.gid != 200 {
            return Err(format!(
                "ufs owner mode={:o} gid={}",
                stat.mode & 0o777,
                stat.gid
            ));
        }
        call_root(Call::Utimens {
            path: b"/cred-own",
            atime: SetTime::Set(1000),
            mtime: SetTime::Set(2000),
            follow: true,
        })?;
        let stat = call_root_stat(Call::Lstat { path: b"/cred-own" })?;
        if (stat.atime, stat.mtime) != (1000, 2000) {
            return Err(format!("ufs explicit times {} {}", stat.atime, stat.mtime));
        }
        call_root(Call::Utimens {
            path: b"/cred-own",
            atime: SetTime::Now,
            mtime: SetTime::Now,
            follow: true,
        })?;
        let stat = call_root_stat(Call::Lstat { path: b"/cred-own" })?;
        if stat.atime <= 2000 || stat.mtime <= 2000 {
            return Err(format!("ufs now times {} {}", stat.atime, stat.mtime));
        }
        let now_atime = stat.atime;
        call_root(Call::Utimens {
            path: b"/cred-own",
            atime: SetTime::Omit,
            mtime: SetTime::Set(3000),
            follow: true,
        })?;
        let stat = call_root_stat(Call::Lstat { path: b"/cred-own" })?;
        if stat.atime != now_atime || stat.mtime != 3000 {
            return Err(format!("ufs omit times {} {}", stat.atime, stat.mtime));
        }
        own.close()
            .map_err(|error| format!("ufs own close: {}", error.description()))?;

        // lchown acts on the link; chown follows it to the target.
        let link_before = call_root_stat(Call::Lstat {
            path: b"/cred-link",
        })?;
        if link_before.uid != 0 {
            return Err(format!("ufs link uid {}", link_before.uid));
        }
        if !denied(call_root_code(Call::Lchown {
            uid: 1000,
            gid: u32::MAX,
            path: b"/cred-link",
        })) {
            return Err("ufs non-owner lchown was not denied".to_string());
        }
        call_root(Call::Chown {
            uid: 1000,
            gid: u32::MAX,
            path: b"/cred-link",
        })?;
        let link_after = call_root_stat(Call::Lstat {
            path: b"/cred-link",
        })?;
        let target_after = call_root_stat(Call::Lstat {
            path: b"/cred-target",
        })?;
        if link_after.uid != 0 || target_after.uid != 1000 {
            return Err(format!(
                "ufs lchown/chown link uid={} target uid={}",
                link_after.uid, target_after.uid
            ));
        }

        // A failed forwarding attempt must not taint the next request.
        let bad = call_handle_code(
            &client,
            Handle(1_000_000),
            Call::Fchown {
                uid: u32::MAX,
                gid: u32::MAX,
            },
        );
        if !matches!(bad, Err(_)) {
            return Err("ufs invalid handle did not fail".to_string());
        }
        call_root(Call::Utimens {
            path: b"/cred-own",
            atime: SetTime::Now,
            mtime: SetTime::Now,
            follow: true,
        })?;
        if !denied(call_root_code(Call::Utimens {
            path: b"/cred-root",
            atime: SetTime::Now,
            mtime: SetTime::Now,
            follow: true,
        })) {
            return Err("ufs post-failure root utimens was not denied".to_string());
        }
        let _ = client.close(inside);
        raven_rt::println!("fsd-ufs-rw: probe credentials ok");
        Ok(())
    }

    /// R05 ref/open budget: exhaust the provider's open-description table, close everything,
    /// and prove a fresh open works again (all pins returned to baseline).
    fn open_exhaustion() -> Result<(), String> {
        let mut handles = Vec::new();
        let mut exhausted = false;
        for _ in 0..400 {
            match fs::open("file:/cred-own", O_RDONLY) {
                Ok(file) => handles.push(file),
                Err(Errno::EMFILE) => {
                    exhausted = true;
                    break;
                }
                Err(error) => {
                    return Err(format!("ref open: {}", error.description()));
                }
            }
        }
        if !exhausted {
            return Err("open budget was not exhausted".to_string());
        }
        let held = handles.len();
        for file in handles {
            file.close()
                .map_err(|error| format!("ref close: {}", error.description()))?;
        }
        let file = fs::open("file:/cred-own", O_RDONLY)
            .map_err(|error| format!("ref reopen: {}", error.description()))?;
        file.close()
            .map_err(|error| format!("ref reopen close: {}", error.description()))?;
        raven_rt::println!("fsd-ufs-rw: probe ref-exhaustion ok ({held} held)");
        Ok(())
    }

    fn call_handle_code(client: &Client, handle: Handle, call: Call<'_>) -> Result<i32, String> {
        let request = CallRequest::new(call);
        let mut response = [0u8; 128];
        let length = client
            .call_typed(handle, &request, &mut response)
            .map_err(|error| format!("handle call: {}", error.description()))?;
        match CallResponse::decode(request.op(), &response[..length])
            .map_err(|_| "handle response decode".to_string())?
        {
            CallResponse::Status(status) => Ok(status),
            other => Err(format!("unexpected handle response: {other:?}")),
        }
    }

    fn denied(result: Result<i32, String>) -> bool {
        matches!(result, Ok(code) if code == -i32::from(Errno::EPERM.0) || code == -i32::from(Errno::EACCES.0))
    }

    fn call_root_stat(call: Call<'_>) -> Result<raven_proto_fs::Stat, String> {
        let client = Client::new();
        let root = client
            .open("file:/", 1)
            .map_err(|error| format!("root open: {}", error.description()))?;
        let request = CallRequest::new(call);
        let mut response = [0u8; 512];
        let result = client.call_typed(root, &request, &mut response);
        let _ = client.close(root);
        let length = result.map_err(|error| {
            format!(
                "root stat call op={}: {}",
                request.op(),
                error.description()
            )
        })?;
        match CallResponse::decode(request.op(), &response[..length])
            .map_err(|_| "root response decode".to_string())?
        {
            CallResponse::Stat { status: 0, stat } => Ok(stat),
            other => Err(format!("unexpected root stat: {other:?}")),
        }
    }

    fn svc_control(client: &Client, name: &str, operation: Op) -> Result<(), String> {
        let path = format!("svc:/{name}");
        let handle = client
            .open(&path, 1)
            .map_err(|error| format!("{name}: {}", error.description()))?;
        let mut response = [0u8; 1];
        let result = client.call(handle, &[operation.as_u8()], &mut response);
        let _ = client.close(handle);
        result
            .map(|_| ())
            .map_err(|error| format!("{name}: {}", error.description()))
    }

    fn wait_state(client: &Client, name: &str, wanted: State) -> Result<(), String> {
        for _ in 0..7000 {
            if service_state(client, name)? == wanted {
                return Ok(());
            }
            let _ = raven_rt::nanosleep(10_000_000);
        }
        Err(format!("{name}: timed out waiting for {:?}", wanted))
    }

    fn service_state(client: &Client, name: &str) -> Result<State, String> {
        let path = format!("svc:/{name}");
        let handle = client
            .open(&path, 1)
            .map_err(|error| format!("{name}: {}", error.description()))?;
        let mut buffer = [0u8; 128];
        let read = client
            .read(handle, 0, &mut buffer)
            .map_err(|error| format!("{name}: {}", error.description()))?;
        let _ = client.close(handle);
        let line = buffer
            .get(..read)
            .ok_or_else(|| format!("{name}: short status"))?;
        let status = Status::decode(line).map_err(|_| format!("{name}: bad status line"))?;
        Ok(status.state)
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
