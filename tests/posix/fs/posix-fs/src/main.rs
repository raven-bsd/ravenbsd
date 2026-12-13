// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! P5 POSIX filesystem behaviour fixture.
//!
//! Starts `initfsd`, `ramfsd` and `vfsd` from the initfs, then exercises the
//! POSIX behaviours through `file:` (vfsd/ramfsd) and the typed control
//! protocol. Every printed line is a hard assertion; a failure exits non-zero.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // the path-control fixture issues one raw syscall

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use raven_abi::errno::Errno;
use raven_abi::syscall::VFS_PATH_CTL;
use raven_abi::types::{Handle, prot};
use raven_initfs::Initfs;
use raven_proto_fs::{
    Call, CallRequest, CallResponse, DT_CHR, DT_DIR, DT_FIFO, DT_REG, EXPECT_MISSING, FILE_MAP_LEN,
    FileMapRequest, FsNode, FsNodeReply, O_CREAT, O_RDONLY, O_WRONLY, OP_FORWARD,
    OP_REQUEST_ANCHORS, OP_SET_CWD, PROT_READ, PROT_WRITE, PathCtl, S_IFCHR, S_IFDIR, S_IFIFO,
    S_IFLNK, S_IFMT, S_IFREG, SetTime, Stat, StatVfs,
};
use raven_rt::entry;
use raven_rt::fs;
use raven_rt::println;
use raven_rt::spawn::{SpawnOptions, spawn};
use raven_scheme::{CallReply, Client, Ctx, Handler, HandlerResult, Opened, Server};

entry!(main);

const START: &str = "/tmp/fs";
const READ_WRITE: u32 = 3;
const READ_ONLY: u32 = 1;
const WRITE_ONLY: u32 = 2;
const CREATE: u32 = 4;
const PAGE: usize = 4096;
const MS_SYNC: usize = 4;

fn main(args: raven_rt::Args) -> i32 {
    let result = if args.iter().any(|arg| arg == "--mmap-eof-child") {
        mmap_eof_child()
    } else {
        run()
    };
    match result {
        Ok(()) => {
            println!("posix-fs: ok");
            0
        }
        Err(message) => {
            println!("posix-fs: fail {message}");
            1
        }
    }
}

fn run() -> Result<(), String> {
    start_services()?;
    setup()?;
    path_ctl()?;
    open_at_byte_path()?;
    dirfd_cwd()?;
    get_cwd_round_trip()?;
    fsnode_forward()?;
    open_final()?;
    mkdir_rmdir()?;
    directory()?;
    byte_names()?;
    path_resolution()?;
    stat_family()?;
    symlink()?;
    truncate()?;
    rename()?;
    hard_link()?;
    ownership()?;
    timestamp()?;
    special_file()?;
    statvfs()?;
    mmap_file()?;
    rename_stable_dirfd()?;
    restricted_root()?;
    Ok(())
}

/// R03: pin a directory through VFS_PATH_CTL and read the anchor back.
fn path_ctl() -> Result<(), String> {
    let client = Client::new();
    let dir = client
        .open("file:/tmp", READ_ONLY)
        .map_err(|error| format!("path-ctl open: {}", error.description()))?;
    let mut buffer = [0u8; 64];
    let set = PathCtl::SetCwd { dir: dir.0 };
    let len = set
        .encode(&mut buffer)
        .map_err(|_| "path-ctl set encode".to_string())?;
    let result = unsafe {
        raven_rt::sys::syscall3(
            VFS_PATH_CTL,
            OP_SET_CWD as usize,
            buffer.as_ptr() as usize,
            len,
        )
    };
    if result != 0 {
        return Err(format!("path-ctl set: {result}"));
    }
    let mut anchors = [0u8; 8];
    let request = PathCtl::RequestAnchors {
        request: Handle::NONE.0,
        out: anchors.as_mut_ptr() as u64,
    };
    let len = request
        .encode(&mut buffer)
        .map_err(|_| "path-ctl anchors encode".to_string())?;
    let result = unsafe {
        raven_rt::sys::syscall3(
            VFS_PATH_CTL,
            OP_REQUEST_ANCHORS as usize,
            buffer.as_ptr() as usize,
            len,
        )
    };
    if result != 0 {
        return Err(format!("path-ctl anchors: {result}"));
    }
    let cwd = u32::from_le_bytes(anchors[4..8].try_into().map_err(|_| "path-ctl bytes")?);
    if cwd != dir.0 {
        return Err(format!("path-ctl cwd={cwd} expected={}", dir.0));
    }
    let _ = client.close(dir);
    println!("posix-fs: path-ctl ok");
    Ok(())
}

/// R05 dirfd/cwd: a relative OPEN_AT resolves against the pinned directory OFD or cwd.
fn dirfd_cwd() -> Result<(), String> {
    write_file("/tmp/fs/byte", b"byte-path")?;
    let client = Client::new();
    let dir = client
        .open("file:/tmp/fs", READ_ONLY)
        .map_err(|error| format!("dirfd open: {}", error.description()))?;
    let file = client
        .open_at(dir, READ_ONLY, 0, b"byte")
        .map_err(|error| format!("dirfd open_at: {}", error.description()))?;
    let mut buffer = [0u8; 16];
    let length = client
        .read(file, 0, &mut buffer)
        .map_err(|error| format!("dirfd read: {}", error.description()))?;
    if &buffer[..length] != b"byte-path" {
        return Err("dirfd read bytes".to_string());
    }
    let _ = client.close(file);

    client
        .set_cwd(dir)
        .map_err(|error| format!("dirfd set_cwd: {}", error.description()))?;
    let cwd_file = client
        .open_at(Handle::NONE, READ_ONLY, 0, b"byte")
        .map_err(|error| format!("cwd open_at: {}", error.description()))?;
    let length = client
        .read(cwd_file, 0, &mut buffer)
        .map_err(|error| format!("cwd read: {}", error.description()))?;
    if &buffer[..length] != b"byte-path" {
        return Err("cwd read bytes".to_string());
    }
    let _ = client.close(cwd_file);
    let root = client
        .open("file:/", READ_ONLY)
        .map_err(|error| format!("cwd reset open: {}", error.description()))?;
    client
        .set_cwd(root)
        .map_err(|error| format!("cwd reset: {}", error.description()))?;

    let regular = client
        .open("file:/tmp/fs/byte", READ_ONLY)
        .map_err(|error| format!("dirfd file open: {}", error.description()))?;
    if client.open_at(regular, READ_ONLY, 0, b"x") != Err(Errno::ENOTDIR) {
        return Err("file dirfd was not ENOTDIR".to_string());
    }
    let _ = client.close(regular);
    let _ = client.close(dir);
    println!("posix-fs: dirfd-cwd ok");
    Ok(())
}

/// R05 byte-keyed names: a non-UTF-8 name is created, listed, lstat'd and unlinked through the
/// pinned byte walker on the writable ramfs.
fn byte_names() -> Result<(), String> {
    const BAD: &[u8] = b"bad-\xff";
    let client = Client::new();
    let file = client
        .open_at(
            Handle::NONE,
            WRITE_ONLY | CREATE,
            0o644,
            b"file:/tmp/fs/bad-\xff",
        )
        .map_err(|error| format!("bytes create: {}", error.description()))?;
    client
        .write(file, 0, b"byte-name")
        .map_err(|error| format!("bytes write: {}", error.description()))?;
    let _ = client.close(file);

    let entries = fs::read_dir_bytes("file:/tmp/fs")
        .map_err(|error| format!("bytes readdir: {}", error.description()))?;
    if !entries.iter().any(|entry| entry.name == BAD) {
        return Err("byte name missing from read_dir_bytes".to_string());
    }

    let dir = client
        .open("file:/tmp/fs", READ_ONLY)
        .map_err(|error| format!("bytes dir open: {}", error.description()))?;
    let stat = handle_lstat(&client, dir, BAD)?;
    if stat.mode & S_IFMT != S_IFREG {
        return Err(format!("byte name mode={:o}", stat.mode));
    }
    let unlink = handle_status_code(&client, dir, Call::Unlink { path: BAD })?;
    if unlink != 0 {
        return Err(format!("byte name unlink status {unlink}"));
    }
    if client.open_at(dir, READ_ONLY, 0, BAD) != Err(Errno::ENOENT) {
        return Err("byte name still opens after unlink".to_string());
    }
    let _ = client.close(dir);
    println!("posix-fs: byte-names ok");
    Ok(())
}

/// R05 rename-stable directory base: a relative open from a dirfd/cwd uses the provider
/// directory reference, so renaming the directory after it was opened does not break the child.
fn rename_stable_dirfd() -> Result<(), String> {
    for path in ["/tmp/ren-a", "/tmp/ren-a/child"] {
        match fs::mkdir(path, 0o755) {
            Ok(()) | Err(Errno::EEXIST) => {}
            Err(error) => return Err(format!("ren mkdir {path}: {}", error.description())),
        }
    }
    write_file("/tmp/ren-a/child/file", b"renamed")?;
    write_file("/tmp/ren-a/child/two", b"two")?;
    let client = Client::new();
    let dir = client
        .open("file:/tmp/ren-a", READ_ONLY)
        .map_err(|error| format!("ren open: {}", error.description()))?;
    fs::rename("/tmp/ren-a", "/tmp/ren-b")
        .map_err(|error| format!("ren rename: {}", error.description()))?;

    let child = client
        .open_at(dir, READ_ONLY, 0, b"child/file")
        .map_err(|error| format!("ren dirfd open: {}", error.description()))?;
    let mut data = [0u8; 16];
    let length = client
        .read(child, 0, &mut data)
        .map_err(|error| format!("ren dirfd read: {}", error.description()))?;
    let _ = client.close(child);
    if &data[..length] != b"renamed" {
        return Err("ren dirfd bytes".to_string());
    }

    client
        .set_cwd(dir)
        .map_err(|error| format!("ren cwd: {}", error.description()))?;
    let via_cwd = client
        .open_at(Handle::NONE, READ_ONLY, 0, b"child/file")
        .map_err(|error| format!("ren cwd open: {}", error.description()))?;
    let length = client
        .read(via_cwd, 0, &mut data)
        .map_err(|error| format!("ren cwd read: {}", error.description()))?;
    let _ = client.close(via_cwd);
    if &data[..length] != b"renamed" {
        return Err("ren cwd bytes".to_string());
    }

    // Path CALLs through the opened (renamed) directory use its provider reference.
    let stat = handle_lstat(&client, dir, b"child/file")?;
    if stat.mode & S_IFMT != S_IFREG {
        return Err(format!("ren lstat mode={:o}", stat.mode));
    }
    let chmod = handle_status_code(
        &client,
        dir,
        Call::Chmod {
            mode: 0o640,
            path: b"child/file",
        },
    )?;
    if chmod != 0 {
        return Err(format!("ren chmod status {chmod}"));
    }
    let stat = handle_lstat(&client, dir, b"child/file")?;
    if stat.mode & 0o777 != 0o640 {
        return Err(format!("ren chmod mode={:o}", stat.mode & 0o777));
    }
    let access = handle_status_code(
        &client,
        dir,
        Call::Access {
            mode: 4,
            path: b"child/file",
        },
    )?;
    if access != 0 {
        return Err(format!("ren access status {access}"));
    }
    let unlink = handle_status_code(
        &client,
        dir,
        Call::Unlink {
            path: b"child/file",
        },
    )?;
    if unlink != 0 {
        return Err(format!("ren unlink status {unlink}"));
    }
    if client.open_at(dir, READ_ONLY, 0, b"child/file") != Err(Errno::ENOENT) {
        return Err("ren unlinked child still opens".to_string());
    }

    // Rename/link second operands also resolve from the pinned base.
    let rename = handle_status_code(
        &client,
        dir,
        Call::Rename {
            from: b"child/two",
            to: b"child/three",
        },
    )?;
    if rename != 0 {
        return Err(format!("ren pair rename status {rename}"));
    }
    let link = handle_status_code(
        &client,
        dir,
        Call::Link {
            path: b"child/four",
            target: b"child/three",
        },
    )?;
    if link != 0 {
        return Err(format!("ren pair link status {link}"));
    }
    let linked = client
        .open_at(dir, READ_ONLY, 0, b"child/four")
        .map_err(|error| format!("ren pair open: {}", error.description()))?;
    let mut pair_data = [0u8; 8];
    let pair_len = client
        .read(linked, 0, &mut pair_data)
        .map_err(|error| format!("ren pair read: {}", error.description()))?;
    let _ = client.close(linked);
    if &pair_data[..pair_len] != b"two" {
        return Err("ren pair bytes".to_string());
    }
    if client.open_at(dir, READ_ONLY, 0, b"child/two") != Err(Errno::ENOENT) {
        return Err("ren pair old name still opens".to_string());
    }

    let mut buffer = [0u8; 64];
    let length = client
        .get_cwd(&mut buffer)
        .map_err(|error| format!("ren getcwd: {}", error.description()))?;
    if &buffer[..length] != b"/tmp/ren-b" {
        return Err(format!("ren getcwd {:?}", &buffer[..length]));
    }
    let root = client
        .open("file:/", READ_ONLY)
        .map_err(|error| format!("ren root open: {}", error.description()))?;
    client
        .set_cwd(root)
        .map_err(|error| format!("ren root cwd: {}", error.description()))?;
    let _ = client.close(dir);
    println!("posix-fs: rename-dirfd ok");
    Ok(())
}

/// R05 restricted root: O(1) chroot confinement through the pinned root anchor.
///
/// After chroot the cwd is the new root, an absolute path is resolved inside it, `..` clamps at
/// the root instead of escaping, and a dirfd above the root cannot be reached.
fn restricted_root() -> Result<(), String> {
    for path in ["/tmp/jail", "/tmp/jail/in"] {
        match fs::mkdir(path, 0o755) {
            Ok(()) | Err(Errno::EEXIST) => {}
            Err(error) => return Err(format!("jail mkdir {path}: {}", error.description())),
        }
    }
    write_file("/tmp/jail/in/file", b"inside")?;
    write_file("/tmp/outside", b"outside")?;
    raven_rt::proc::chroot("/tmp/jail")
        .map_err(|error| format!("chroot: {}", error.description()))?;

    let client = Client::new();
    let mut buffer = [0u8; 64];
    let length = client
        .get_cwd(&mut buffer)
        .map_err(|error| format!("jail getcwd: {}", error.description()))?;
    if &buffer[..length] != b"/" {
        return Err(format!("jail getcwd {:?}", &buffer[..length]));
    }

    let inside = client
        .open_at(Handle::NONE, READ_ONLY, 0, b"file:/in/file")
        .map_err(|error| format!("jail open: {}", error.description()))?;
    let mut data = [0u8; 16];
    let read = client
        .read(inside, 0, &mut data)
        .map_err(|error| format!("jail read: {}", error.description()))?;
    let _ = client.close(inside);
    if &data[..read] != b"inside" {
        return Err("jail read bytes".to_string());
    }

    if client.open_at(Handle::NONE, READ_ONLY, 0, b"file:/outside") != Err(Errno::ENOENT) {
        return Err("jail absolute escape was not ENOENT".to_string());
    }
    if client.open_at(Handle::NONE, READ_ONLY, 0, b"file:/../outside") != Err(Errno::ENOENT) {
        return Err("jail dotdot escape was not ENOENT".to_string());
    }

    let relative = client
        .open_at(Handle::NONE, READ_ONLY, 0, b"in/file")
        .map_err(|error| format!("jail relative open: {}", error.description()))?;
    let read = client
        .read(relative, 0, &mut data)
        .map_err(|error| format!("jail relative read: {}", error.description()))?;
    let _ = client.close(relative);
    if &data[..read] != b"inside" {
        return Err("jail relative read bytes".to_string());
    }

    let dir = client
        .open_at(Handle::NONE, READ_ONLY, 0, b"file:/in")
        .map_err(|error| format!("jail dir open: {}", error.description()))?;
    let via_dirfd = client
        .open_at(dir, READ_ONLY, 0, b"../in/file")
        .map_err(|error| format!("jail dirfd open: {}", error.description()))?;
    let read = client
        .read(via_dirfd, 0, &mut data)
        .map_err(|error| format!("jail dirfd read: {}", error.description()))?;
    let _ = client.close(via_dirfd);
    if &data[..read] != b"inside" {
        return Err("jail dirfd read bytes".to_string());
    }
    if client.open_at(dir, READ_ONLY, 0, b"../../outside") != Err(Errno::ENOENT) {
        return Err("jail dirfd escape was not ENOENT".to_string());
    }
    let _ = client.close(dir);

    // OPEN_AT of the root itself returns a fresh directory description.
    let root = client
        .open_at(Handle::NONE, READ_ONLY, 0, b"file:/")
        .map_err(|error| format!("jail root open: {}", error.description()))?;
    let stat = client
        .fstat(root)
        .map_err(|error| format!("jail root stat: {}", error.description()))?;
    let _ = client.close(root);
    if stat.mode & S_IFMT != S_IFDIR {
        return Err("jail root is not a directory".to_string());
    }
    // A provider without PATH_FINAL cannot serve a restricted-root path CALL; the broker must
    // refuse instead of falling back to the string-confined legacy call.
    // Raw OPEN under the chroot goes through the pinned root too.
    let raw = client
        .open("file:/in/file", READ_ONLY)
        .map_err(|error| format!("jail raw open: {}", error.description()))?;
    let mut raw_data = [0u8; 16];
    let raw_read = client
        .read(raw, 0, &mut raw_data)
        .map_err(|error| format!("jail raw read: {}", error.description()))?;
    let _ = client.close(raw);
    if &raw_data[..raw_read] != b"inside" {
        return Err("jail raw read bytes".to_string());
    }
    if client.open("file:/outside", READ_ONLY) != Err(Errno::ENOENT) {
        return Err("jail raw absolute escape was not ENOENT".to_string());
    }
    if client.open("file:/../outside", READ_ONLY) != Err(Errno::ENOENT) {
        return Err("jail raw dotdot escape was not ENOENT".to_string());
    }

    // The pinned metadata form is provider-checked.
    call_status(Call::Chmod {
        mode: 0o600,
        path: b"/in/file",
    })?;
    call_status(Call::Chown {
        uid: 0,
        gid: 0,
        path: b"/in/file",
    })?;
    call_status(Call::Utimens {
        path: b"/in/file",
        atime: SetTime::Set(123),
        mtime: SetTime::Set(456),
        follow: true,
    })?;
    let stat = fs::stat("file:/in/file")
        .map_err(|error| format!("jail metadata stat: {}", error.description()))?;
    if stat.mode & 0o777 != 0o600 || (stat.atime, stat.mtime) != (123, 456) {
        return Err(format!(
            "jail metadata mode={:o} atime={} mtime={}",
            stat.mode & 0o777,
            stat.atime,
            stat.mtime
        ));
    }
    // The pinned forms of mkdir/symlink/readlink/access are provider-checked.
    call_status(Call::Mkdir {
        mode: 0o755,
        path: b"/new",
    })?;
    call_status(Call::Rename {
        from: b"/new",
        to: b"/renamed",
    })?;
    call_status(Call::Link {
        path: b"/hard",
        target: b"/in/file",
    })?;
    let hard = fs::stat("file:/hard")
        .map_err(|error| format!("jail hard stat: {}", error.description()))?;
    if hard.nlink != 2 {
        return Err(format!("jail hard nlink {}", hard.nlink));
    }
    call_status(Call::Symlink {
        path: b"/link",
        target: b"in/file",
    })?;
    let target = call_readlink(Call::Readlink { path: b"/link" })?;
    if target != b"in/file" {
        return Err(format!("jail readlink {target:?}"));
    }
    call_status(Call::Access {
        mode: 4,
        path: b"/renamed",
    })?;
    let access = call_status_code(Call::Access {
        mode: 1,
        path: b"/in/file",
    })?;
    if access != -i32::from(Errno::EACCES.0) {
        return Err(format!("jail access status {access}"));
    }
    let new_dir = client
        .open_at(Handle::NONE, READ_ONLY, 0, b"file:/renamed")
        .map_err(|error| format!("jail new open: {}", error.description()))?;
    let stat = client
        .fstat(new_dir)
        .map_err(|error| format!("jail new stat: {}", error.description()))?;
    let _ = client.close(new_dir);
    if stat.mode & S_IFMT != S_IFDIR {
        return Err("jail new is not a directory".to_string());
    }
    println!("posix-fs: restricted-root ok");
    Ok(())
}

/// R05 GET_CWD: the cwd path is reverse-walked from the pinned directory, so a rename of an
/// ancestor is reflected and an unlinked cwd is ENOENT.
fn get_cwd_round_trip() -> Result<(), String> {
    for path in ["/tmp/cwd-a", "/tmp/cwd-a/b"] {
        match fs::mkdir(path, 0o755) {
            Ok(()) | Err(Errno::EEXIST) => {}
            Err(error) => return Err(format!("getcwd mkdir {path}: {}", error.description())),
        }
    }
    let client = Client::new();
    let dir = client
        .open("file:/tmp/cwd-a/b", READ_ONLY)
        .map_err(|error| format!("getcwd open: {}", error.description()))?;
    client
        .set_cwd(dir)
        .map_err(|error| format!("getcwd set: {}", error.description()))?;
    let mut buffer = [0u8; 256];
    let length = client
        .get_cwd(&mut buffer)
        .map_err(|error| format!("getcwd: {}", error.description()))?;
    if &buffer[..length] != b"/tmp/cwd-a/b" {
        return Err(format!("getcwd path {:?}", &buffer[..length]));
    }
    fs::rename("/tmp/cwd-a", "/tmp/cwd-b")
        .map_err(|error| format!("getcwd rename: {}", error.description()))?;
    let length = client
        .get_cwd(&mut buffer)
        .map_err(|error| format!("getcwd renamed: {}", error.description()))?;
    if &buffer[..length] != b"/tmp/cwd-b/b" {
        return Err(format!("getcwd renamed {:?}", &buffer[..length]));
    }
    if client.get_cwd(&mut [0u8; 2]) != Err(Errno::ERANGE) {
        return Err("getcwd small buffer was not ERANGE".to_string());
    }
    let root = client
        .open("file:/", READ_ONLY)
        .map_err(|error| format!("getcwd root open: {}", error.description()))?;
    client
        .set_cwd(root)
        .map_err(|error| format!("getcwd root set: {}", error.description()))?;
    let length = client
        .get_cwd(&mut buffer)
        .map_err(|error| format!("getcwd root: {}", error.description()))?;
    if &buffer[..length] != b"/" {
        return Err(format!("getcwd root {:?}", &buffer[..length]));
    }
    fs::mkdir("/tmp/cwd-gone", 0o755)
        .map_err(|error| format!("getcwd gone mkdir: {}", error.description()))?;
    let gone = client
        .open("file:/tmp/cwd-gone", READ_ONLY)
        .map_err(|error| format!("getcwd gone open: {}", error.description()))?;
    client
        .set_cwd(gone)
        .map_err(|error| format!("getcwd gone set: {}", error.description()))?;
    fs::rmdir("/tmp/cwd-gone")
        .map_err(|error| format!("getcwd gone rmdir: {}", error.description()))?;
    if client.get_cwd(&mut buffer) != Err(Errno::ENOENT) {
        return Err("getcwd unlinked directory was not ENOENT".to_string());
    }
    let root = client
        .open("file:/", READ_ONLY)
        .map_err(|error| format!("getcwd reset open: {}", error.description()))?;
    client
        .set_cwd(root)
        .map_err(|error| format!("getcwd reset: {}", error.description()))?;
    println!("posix-fs: get-cwd ok");
    Ok(())
}

/// R05 byte-path OPEN_AT: the path suffix travels as a captured buffer, not the 256-byte inline
/// field. The relative/dirfd walk is still staged and must be refused.
fn open_at_byte_path() -> Result<(), String> {
    const BYTE_PATH: &[u8] = b"file:/tmp/fs/byte";
    write_file("/tmp/fs/byte", b"byte-path")?;
    let client = Client::new();
    let handle = client
        .open_at(Handle::NONE, READ_ONLY, 0, BYTE_PATH)
        .map_err(|error| format!("open-at: {}", error.description()))?;
    let mut buffer = [0u8; 16];
    let length = client
        .read(handle, 0, &mut buffer)
        .map_err(|error| format!("open-at read: {}", error.description()))?;
    if &buffer[..length] != b"byte-path" {
        return Err("open-at read bytes".to_string());
    }
    let _ = client.close(handle);
    if client.open_at(Handle(1), READ_ONLY, 0, b"byte") != Err(Errno::EBADF) {
        return Err("relative open-at with a non-file base accepted".to_string());
    }
    if client.open_at(Handle::NONE, READ_ONLY, 0, b"file:/tmp/fs/a\0b") != Err(Errno::EINVAL) {
        return Err("open-at NUL accepted".to_string());
    }
    if client.open_at(Handle::NONE, READ_ONLY, 0, b"file:/tmp//fs/byte") != Err(Errno::EINVAL) {
        return Err("open-at empty component accepted".to_string());
    }
    let long = alloc::vec![b'a'; 4096];
    if client.open_at(Handle::NONE, READ_ONLY, 0, &long) != Err(Errno::EINVAL) {
        return Err("open-at overlong accepted".to_string());
    }
    println!("posix-fs: open-at ok");
    Ok(())
}

/// R05 `OPEN_FINAL`: walk Root -> Child -> final under pinned refs, bind the attached provider
/// OFD, and read `/sbin/initfsd` directly from the provider.
fn open_final() -> Result<(), String> {
    let client = Client::new();
    let handle = client
        .open("fsnode:/openfinal", READ_ONLY)
        .map_err(|error| format!("open-final: {}", error.description()))?;
    let mut magic = [0u8; 4];
    let length = client
        .read(handle, 0, &mut magic)
        .map_err(|error| format!("open-final read: {}", error.description()))?;
    if &magic[..length] != b"\x7fELF" {
        return Err("open-final is not the provider ELF".to_string());
    }
    let _ = client.close(handle);
    println!("posix-fs: open-final ok");
    Ok(())
}

/// Fixture-side scheme server: forwards a live request's `FsNode` record to initfsd.
///
/// This is a real broker hop: the request handle is the kernel-installed server-side request,
/// the kernel validates it and copies its authenticated stamp into the child admission.
struct NodeForwarder {
    client: Client,
    target: Option<Handle>,
    mount: Option<(Handle, u64)>,
    forward_call_checked: bool,
}

impl Handler for NodeForwarder {
    fn open_with(
        &mut self,
        path: &str,
        flags: raven_proto_fs::OpenFlags,
        _mode: u32,
        ctx: &Ctx,
    ) -> HandlerResult<Opened> {
        if flags.writable() {
            return Err(Errno::EROFS.into());
        }
        if path != "/openfinal" {
            return Ok(Opened::File(0));
        }
        if self.client.open_node(0, 1) != Err(Errno::EINVAL) {
            return Err(Errno::EPROTO.into());
        }
        if self.client.open_node(1, 4) != Err(Errno::EINVAL) {
            return Err(Errno::EPROTO.into());
        }
        if self.target.is_none() {
            self.target = Some(self.client.open("initfs:/", READ_ONLY)?);
        }
        let target = self.target.expect("target opened above");
        let (mount, _) = match self.mount {
            Some(control) => control,
            None => {
                let control = self.client.mount_ctl_create(target)?;
                self.mount = Some(control);
                control
            }
        };
        self.client.bind_ofd(ctx.request, mount, target, 0)?;
        let root = node_reply(
            &self.client,
            ctx.request,
            target,
            &FsNode::Root { flags: 0 },
        )?;
        let dir = node_reply(
            &self.client,
            ctx.request,
            target,
            &FsNode::Child {
                dir_ref: root.reference,
                need_link: false,
                name: b"sbin",
            },
        )?;
        let open = FsNode::OpenFinal {
            parent: dir.reference,
            expected: EXPECT_MISSING,
            wire_flags: 1,
            mode: 0,
            requires_dir: false,
            name: b"initfsd",
        };
        let mut request = [0u8; 64];
        let length = open.encode(&mut request).map_err(|_| Errno::EINVAL)?;
        let mut response = [0u8; 64];
        let (_, attach) =
            self.client
                .fsnode_out(ctx.request, target, &request[..length], &mut response)?;
        let attach = attach.ok_or(Errno::EPROTO)?;
        self.client
            .bind_ofd(ctx.request, mount, attach, u32::from(DT_REG))?;
        Ok(Opened::Attach(attach))
    }

    fn call_with(
        &mut self,
        _file: u64,
        request: &[u8],
        response: &mut [u8],
        ctx: &Ctx,
    ) -> HandlerResult<CallReply> {
        if request == b"close" {
            if let Some((mount, _)) = self.mount.take()
                && self.client.mount_ctl_close(mount).is_err()
            {
                return Err(Errno::EPROTO.into());
            }
            response[0] = 0;
            return Ok(CallReply::new(1));
        }
        if self.target.is_none() {
            self.target = Some(self.client.open("initfs:/", READ_ONLY)?);
        }
        let target = self.target.expect("target opened above");
        let (mount, _) = match self.mount {
            Some(control) => control,
            None => {
                // Negative check: a request handle is not a provider OFD.
                if self.client.mount_ctl_create(ctx.request) != Err(Errno::EINVAL) {
                    raven_rt::println!("fsnode: negative mount-target");
                    return Err(Errno::EPROTO.into());
                }
                let control = self.client.mount_ctl_create(target)?;
                self.mount = Some(control);
                control
            }
        };
        // Negative check: a provider file handle is not a live parent request.
        let mut probe = [0u8; 64];
        if self.client.fsnode(target, target, request, &mut probe) != Err(Errno::EINVAL) {
            raven_rt::println!("fsnode: negative parent-object");
            return Err(Errno::EPROTO.into());
        }
        // Negative check: an unbound live request may not forward to a provider OFD.
        if self.client.fsnode(ctx.request, target, request, response) != Err(Errno::EPERM) {
            raven_rt::println!("fsnode: negative unbound");
            return Err(Errno::EPROTO.into());
        }
        // Negative check: a non-request handle cannot be bound.
        if self.client.bind_ofd(target, mount, target, 0) != Err(Errno::EINVAL) {
            raven_rt::println!("fsnode: negative bind-parent");
            return Err(Errno::EPROTO.into());
        }
        self.client.bind_ofd(ctx.request, mount, target, 0)?;
        let written = self.client.fsnode(ctx.request, target, request, response)?;
        if !self.forward_call_checked {
            self.forward_call_checked = true;
            let statfs = CallRequest::new(Call::Statfs);
            let mut encoded = [0u8; 64];
            let length = statfs.encode(&mut encoded).map_err(|_| Errno::EPROTO)?;
            let mut reply = [0u8; 64];
            let reply_len =
                self.client
                    .forward_call(ctx.request, target, &encoded[..length], &mut reply)?;
            match CallResponse::decode(statfs.op(), &reply[..reply_len]) {
                Ok(CallResponse::StatFs { status: 0, .. }) => {}
                _ => return Err(Errno::EPROTO.into()),
            }
            println!("posix-fs: forward-call ok");
        }
        // Negative check: the live binding keeps close-if-idle busy.
        if self.client.mount_ctl_close(mount) != Err(Errno::EBUSY) {
            raven_rt::println!("fsnode: negative close-busy");
            return Err(Errno::EPROTO.into());
        }
        Ok(CallReply::new(written))
    }
}

fn node_reply(
    client: &Client,
    parent: Handle,
    target: Handle,
    node: &FsNode<'_>,
) -> HandlerResult<FsNodeReply> {
    let mut request = [0u8; 64];
    let length = node.encode(&mut request).map_err(|_| Errno::EINVAL)?;
    let mut response = [0u8; 64];
    let (written, _) = client.fsnode_out(parent, target, &request[..length], &mut response)?;
    FsNodeReply::decode(&response[..written]).map_err(|_| Errno::EPROTO.into())
}

fn node_server(_arg: usize) {
    let mut handler = NodeForwarder {
        client: Client::new(),
        target: None,
        mount: None,
        forward_call_checked: false,
    };
    let Ok(mut server) = Server::register("fsnode") else {
        return;
    };
    server.run(&mut handler);
}

fn send_node(client: &Client, node: Handle, value: &FsNode<'_>) -> Result<FsNodeReply, String> {
    let mut request = [0u8; 256];
    let length = value
        .encode(&mut request)
        .map_err(|_| "fsnode encode".to_string())?;
    let mut response = [0u8; 64];
    let written = client
        .call(node, &request[..length], &mut response)
        .map_err(|error| format!("fsnode call: {}", error.description()))?;
    FsNodeReply::decode(&response[..written]).map_err(|_| {
        format!(
            "fsnode reply written={written} bytes={:?}",
            &response[..written.min(response.len())]
        )
    })
}

/// R03: a live parent request forwards `ROOT`/`CHILD`/`PARENT`/`DIR_READ` to initfsd.
fn fsnode_forward() -> Result<(), String> {
    raven_rt::thread::spawn(node_server, 0, 64 * 1024)
        .map_err(|error| format!("fsnode thread: {}", error.description()))?;
    wait_scheme("fsnode:")?;
    let client = Client::new();
    let node = client
        .open("fsnode:/", READ_ONLY)
        .map_err(|error| format!("fsnode open: {}", error.description()))?;

    // Negative check: only an `FsNode` child operation is admitted.
    let mut probe = [0u8; 8];
    let bogus = PathCtl::Forward {
        parent_request: node.0,
        target: node.0,
        operation: 99,
        flags: 0,
        len: 1,
        input: probe.as_ptr() as u64,
        out_len: 8,
        output: probe.as_mut_ptr() as u64,
    };
    let mut record = [0u8; 64];
    let length = bogus
        .encode(&mut record)
        .map_err(|_| "fsnode opcode encode".to_string())?;
    let result = unsafe {
        raven_rt::sys::syscall3(
            VFS_PATH_CTL,
            OP_FORWARD as usize,
            record.as_ptr() as usize,
            length,
        )
    };
    if result != -(Errno::ENOSYS.0 as isize) {
        return Err(format!("fsnode opcode accepted: {result}"));
    }

    let root = send_node(&client, node, &FsNode::Root { flags: 0 })?;
    if root.kind != u16::from(DT_DIR) {
        return Err(format!("fsnode root kind {}", root.kind));
    }
    let child = send_node(
        &client,
        node,
        &FsNode::Child {
            dir_ref: root.reference,
            need_link: false,
            name: b"sbin",
        },
    )?;
    if child.kind != u16::from(DT_DIR) {
        return Err(format!("fsnode child kind {}", child.kind));
    }
    let parent = send_node(
        &client,
        node,
        &FsNode::Parent {
            dir_ref: child.reference,
        },
    )?;
    if parent.reference != root.reference {
        return Err(format!(
            "fsnode parent {} expected {}",
            parent.reference, root.reference
        ));
    }

    let mut request = [0u8; 64];
    let record = FsNode::DirRead {
        dir_ref: root.reference,
        cookie: 0,
        cap: 256,
    };
    let length = record
        .encode(&mut request)
        .map_err(|_| "fsnode dir-read encode".to_string())?;
    let mut response = [0u8; 512];
    let written = client
        .call(node, &request[..length], &mut response)
        .map_err(|error| format!("fsnode dir-read: {}", error.description()))?;
    let reply =
        FsNodeReply::decode(&response[..36]).map_err(|_| "fsnode dir-read reply".to_string())?;
    if reply.length == 0 || reply.cookie == 0 || written != 36 + reply.length as usize {
        return Err(format!(
            "fsnode dir-read length={} cookie={} written={written}",
            reply.length, reply.cookie
        ));
    }

    let mut status = [0u8; 4];
    let written = client
        .call(node, b"close", &mut status)
        .map_err(|error| format!("fsnode mount close: {}", error.description()))?;
    if written != 1 || status[0] != 0 {
        return Err("fsnode mount close status".to_string());
    }
    println!("posix-fs: fsnode-mount ok");
    let _ = client.close(node);
    println!("posix-fs: fsnode ok");
    Ok(())
}

fn start_services() -> Result<(), String> {
    let image = raven_rt::map_initfs().map_err(|_| "initfs map".to_string())?;
    let initfs = Initfs::parse(image).map_err(|_| "initfs parse".to_string())?;
    for path in ["/sbin/initfsd", "/sbin/ramfsd", "/sbin/vfsd"] {
        spawn(
            &initfs,
            path,
            &SpawnOptions {
                args: &[],
                env: &[],
            },
        )
        .map_err(|_| format!("spawn {path}"))?;
        let scheme = match path {
            "/sbin/initfsd" => "initfs:",
            "/sbin/ramfsd" => "ramfs:",
            _ => "file:",
        };
        wait_scheme(scheme)?;
    }
    println!("posix-fs: services ok");
    Ok(())
}

fn wait_scheme(scheme: &str) -> Result<(), String> {
    for _ in 0..3000 {
        if fs::open(scheme, O_RDONLY).is_ok() {
            return Ok(());
        }
        let _ = raven_rt::nanosleep(10_000_000);
    }
    Err(format!("scheme {scheme} timeout"))
}

fn setup() -> Result<(), String> {
    match fs::mkdir(START, 0o755) {
        Ok(()) | Err(Errno::EEXIST) => {}
        Err(error) => return Err(format!("mkdir start {}", error.description())),
    }
    mount_layout()?;
    Ok(())
}

fn mount_layout() -> Result<(), String> {
    let root = file_stat("/").map_err(|error| format!("stat root: {}", error.description()))?;
    let tmp = file_stat("/tmp").map_err(|error| format!("stat tmp: {}", error.description()))?;
    if root.mode & S_IFMT != S_IFDIR || tmp.mode & S_IFMT != S_IFDIR {
        return Err("root or /tmp is not a directory".to_string());
    }
    let mount = format!("{START}/mnt");
    match fs::mkdir(&mount, 0o755) {
        Ok(()) | Err(Errno::EEXIST) => {}
        Err(error) => return Err(format!("mkdir mount: {}", error.description())),
    }
    fs::mount(&mount, "ramfs:").map_err(|error| format!("mount: {}", error.description()))?;
    write_file(&format!("{mount}/nested"), b"nested")?;
    if file_read(&format!("{mount}/nested")).as_deref() != Ok(b"nested") {
        return Err("nested mount read".to_string());
    }
    fs::umount(&mount).map_err(|error| format!("umount: {}", error.description()))?;
    if file_stat(&format!("{mount}/nested")) != Err(Errno::ENOENT) {
        return Err("nested mount survived umount".to_string());
    }
    println!("posix-fs: mount ok");
    Ok(())
}

fn mkdir_rmdir() -> Result<(), String> {
    let dir = format!("{START}/dir");
    fs::mkdir(&dir, 0o755).map_err(|error| format!("mkdir dir: {}", error.description()))?;
    if fs::mkdir(&dir, 0o755) != Err(Errno::EEXIST) {
        return Err("duplicate mkdir".to_string());
    }
    fs::rmdir(&dir).map_err(|error| format!("rmdir dir: {}", error.description()))?;
    match file_stat(&dir) {
        Err(Errno::ENOENT) => {}
        other => return Err(format!("rmdir left {other:?}")),
    }
    fs::mkdir(&dir, 0o755).map_err(|error| format!("mkdir nonempty: {}", error.description()))?;
    write_file(&format!("{dir}/child"), b"x")?;
    if fs::rmdir(&dir) != Err(Errno::ENOTEMPTY) {
        return Err("rmdir accepted a non-empty directory".to_string());
    }
    fs::unlink(&format!("{dir}/child"))
        .map_err(|error| format!("unlink child: {}", error.description()))?;
    fs::rmdir(&dir).map_err(|error| format!("rmdir again: {}", error.description()))?;
    println!("posix-fs: mkdir-rmdir ok");
    Ok(())
}

fn directory() -> Result<(), String> {
    fs::mkdir(&format!("{START}/list"), 0o755)
        .map_err(|error| format!("mkdir list: {}", error.description()))?;
    write_file(&format!("{START}/list/a"), b"a")?;
    write_file(&format!("{START}/list/b"), b"b")?;
    let entries = file_read_dir(&format!("{START}/list"))
        .map_err(|error| format!("readdir: {}", error.description()))?;
    let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
    if !names.contains(&"a") || !names.contains(&"b") || names.len() != 2 {
        return Err(format!("readdir returned {names:?}"));
    }
    let stat = file_stat(&format!("{START}/list"))
        .map_err(|error| format!("stat dir: {}", error.description()))?;
    if stat.mode & S_IFMT != S_IFDIR {
        return Err(format!("directory mode is {:o}", stat.mode));
    }
    println!("posix-fs: directory ok");
    Ok(())
}

fn path_resolution() -> Result<(), String> {
    write_file(&format!("{START}/path"), b"p")?;
    for path in [
        format!("{START}/./path"),
        format!("{START}//path"),
        format!("{START}/../fs/path"),
    ] {
        if file_stat(&path).is_err() {
            return Err(format!("stat {path}"));
        }
    }
    if file_stat(&format!("{START}/path/")) != Err(Errno::ENOTDIR) {
        return Err("trailing slash on a file".to_string());
    }
    if file_stat(&format!("{START}/../fs/missing")) != Err(Errno::ENOENT) {
        return Err("dotdot missing".to_string());
    }
    println!("posix-fs: path-resolution ok");
    Ok(())
}

fn stat_family() -> Result<(), String> {
    write_file(&format!("{START}/stat"), b"12345")?;
    let stat = file_stat(&format!("{START}/stat"))
        .map_err(|error| format!("stat file: {}", error.description()))?;
    if stat.mode & S_IFMT != S_IFREG || stat.size != 5 || stat.nlink != 1 {
        return Err(format!(
            "stat mode={:o} size={} nlink={}",
            stat.mode, stat.size, stat.nlink
        ));
    }
    let file = file_open(&format!("{START}/stat"), O_RDONLY)
        .map_err(|error| format!("open stat: {}", error.description()))?;
    let fstat = file
        .fstat()
        .map_err(|error| format!("fstat: {}", error.description()))?;
    let _ = file.close();
    if fstat.ino != stat.ino || fstat.size != stat.size {
        return Err("fstat disagrees with stat".to_string());
    }
    fs::symlink(&format!("{START}/statlink"), "stat")
        .map_err(|error| format!("stat symlink: {}", error.description()))?;
    let (op, bytes) = call(Call::Lstat {
        path: format!("{START}/statlink").as_bytes(),
    })?;
    match CallResponse::decode(op, &bytes).map_err(|_| "lstat decode".to_string())? {
        CallResponse::Stat { status: 0, stat } if stat.mode & S_IFMT == S_IFLNK => {}
        other => return Err(format!("lstat response {other:?}")),
    }
    println!("posix-fs: stat-family ok");
    Ok(())
}

fn symlink() -> Result<(), String> {
    write_file(&format!("{START}/target"), b"linked")?;
    fs::symlink(&format!("{START}/link"), "target")
        .map_err(|error| format!("symlink: {}", error.description()))?;
    let target = fs::readlink(&format!("{START}/link"))
        .map_err(|error| format!("readlink: {}", error.description()))?;
    if target != "target" {
        return Err(format!("readlink returned {target}"));
    }
    if file_read(&format!("{START}/link")).as_deref() != Ok(b"linked") {
        return Err("read through symlink".to_string());
    }
    fs::symlink(&format!("{START}/dangling"), "missing")
        .map_err(|error| format!("dangling: {}", error.description()))?;
    if file_stat(&format!("{START}/dangling")) != Err(Errno::ENOENT) {
        return Err("dangling link".to_string());
    }
    fs::symlink(&format!("{START}/loop"), "loop")
        .map_err(|error| format!("loop: {}", error.description()))?;
    if file_stat(&format!("{START}/loop")) != Err(Errno::ELOOP) {
        return Err("symlink loop".to_string());
    }
    println!("posix-fs: symlink ok");
    Ok(())
}

fn truncate() -> Result<(), String> {
    write_file(&format!("{START}/trunc"), b"0123456789")?;
    truncate_handle(&format!("{START}/trunc"), 4)?;
    if file_read(&format!("{START}/trunc")).as_deref() != Ok(b"0123") {
        return Err("truncate shrink".to_string());
    }
    truncate_handle(&format!("{START}/trunc"), 8)?;
    if file_read(&format!("{START}/trunc")).as_deref() != Ok(b"0123\0\0\0\0") {
        return Err("truncate extension".to_string());
    }
    println!("posix-fs: truncate ok");
    Ok(())
}

fn rename() -> Result<(), String> {
    write_file(&format!("{START}/from"), b"from")?;
    fs::rename(&format!("{START}/from"), &format!("{START}/to"))
        .map_err(|error| format!("rename: {}", error.description()))?;
    if file_read(&format!("{START}/to")).as_deref() != Ok(b"from") {
        return Err("rename lost data".to_string());
    }
    write_file(&format!("{START}/replace"), b"replace")?;
    fs::rename(&format!("{START}/replace"), &format!("{START}/to"))
        .map_err(|error| format!("replace rename: {}", error.description()))?;
    if file_read(&format!("{START}/to")).as_deref() != Ok(b"replace") {
        return Err("rename did not replace".to_string());
    }
    fs::mkdir(&format!("{START}/renamedir"), 0o755)
        .map_err(|error| format!("rename mkdir: {}", error.description()))?;
    fs::rename(
        &format!("{START}/renamedir"),
        &format!("{START}/renamedir2"),
    )
    .map_err(|error| format!("rename directory: {}", error.description()))?;
    if file_stat(&format!("{START}/renamedir")) != Err(Errno::ENOENT) {
        return Err("rename left the source".to_string());
    }
    println!("posix-fs: rename ok");
    Ok(())
}

fn hard_link() -> Result<(), String> {
    write_file(&format!("{START}/h1"), b"shared")?;
    call_status(Call::Link {
        path: format!("{START}/h2").as_bytes(),
        target: format!("{START}/h1").as_bytes(),
    })?;
    let stat = file_stat(&format!("{START}/h1"))
        .map_err(|error| format!("stat h1: {}", error.description()))?;
    if stat.nlink != 2 {
        return Err(format!("link count {}", stat.nlink));
    }
    if file_read(&format!("{START}/h2")).as_deref() != Ok(b"shared") {
        return Err("read through hard link".to_string());
    }
    fs::unlink(&format!("{START}/h1"))
        .map_err(|error| format!("unlink h1: {}", error.description()))?;
    let stat = file_stat(&format!("{START}/h2"))
        .map_err(|error| format!("stat h2: {}", error.description()))?;
    if stat.nlink != 1 || file_read(&format!("{START}/h2")).as_deref() != Ok(b"shared") {
        return Err("hard link after unlink".to_string());
    }
    call_status(Call::Link {
        path: format!("{START}/bad").as_bytes(),
        target: format!("{START}").as_bytes(),
    })
    .err()
    .ok_or_else(|| "hard link to a directory was accepted".to_string())?;
    println!("posix-fs: hard-link ok");
    Ok(())
}

fn ownership() -> Result<(), String> {
    write_file(&format!("{START}/own"), b"owner")?;
    fs::chmod(&format!("{START}/own"), 0o6755)
        .map_err(|error| format!("chmod own: {}", error.description()))?;
    call_status(Call::Chown {
        uid: 1000,
        gid: 100,
        path: format!("{START}/own").as_bytes(),
    })?;
    let stat = file_stat(&format!("{START}/own"))
        .map_err(|error| format!("stat own: {}", error.description()))?;
    if stat.uid != 1000 || stat.gid != 100 || stat.mode & 0o7777 != 0o755 {
        return Err(format!(
            "chown uid={} gid={} mode={:o}",
            stat.uid,
            stat.gid,
            stat.mode & 0o7777
        ));
    }
    fs::symlink(&format!("{START}/ownlink"), "own")
        .map_err(|error| format!("ownership symlink: {}", error.description()))?;
    call_status(Call::Lchown {
        uid: 2000,
        gid: u32::MAX,
        path: format!("{START}/ownlink").as_bytes(),
    })?;
    let target = file_stat(&format!("{START}/own"))
        .map_err(|error| format!("stat chown target: {}", error.description()))?;
    if target.uid != 1000 {
        return Err("lchown changed the target".to_string());
    }
    let client = Client::new();
    let handle = client
        .open(&format!("file:{START}/own"), READ_WRITE)
        .map_err(|error| format!("open own: {}", error.description()))?;
    let request = CallRequest::new(Call::Fchown {
        uid: u32::MAX,
        gid: 200,
    });
    let mut response = [0u8; 64];
    let result = client.call_typed(handle, &request, &mut response);
    let stat = client.fstat(handle);
    let _ = client.close(handle);
    let length = result.map_err(|error| format!("fchown call: {}", error.description()))?;
    status_response(request.op(), &response[..length])?;
    let stat = stat.map_err(|error| format!("fstat own: {}", error.description()))?;
    if stat.gid != 200 {
        return Err(format!("fchown gid={}", stat.gid));
    }
    println!("posix-fs: ownership ok");
    Ok(())
}

fn timestamp() -> Result<(), String> {
    write_file(&format!("{START}/time"), b"time")?;
    call_status(Call::Utimens {
        path: format!("{START}/time").as_bytes(),
        atime: SetTime::Set(111),
        mtime: SetTime::Set(222),
        follow: true,
    })?;
    let stat = file_stat(&format!("{START}/time"))
        .map_err(|error| format!("stat time: {}", error.description()))?;
    if (stat.atime, stat.mtime) != (111, 222) {
        return Err(format!("utimens atime={} mtime={}", stat.atime, stat.mtime));
    }
    call_status(Call::Utimens {
        path: format!("{START}/time").as_bytes(),
        atime: SetTime::Now,
        mtime: SetTime::Omit,
        follow: true,
    })?;
    let stat = file_stat(&format!("{START}/time"))
        .map_err(|error| format!("stat time now: {}", error.description()))?;
    if stat.atime == 111 || stat.mtime != 222 {
        return Err(format!(
            "utimens now atime={} mtime={}",
            stat.atime, stat.mtime
        ));
    }
    println!("posix-fs: timestamp ok");
    Ok(())
}

fn special_file() -> Result<(), String> {
    call_status(Call::Mkfifo {
        mode: 0o640,
        path: format!("{START}/fifo").as_bytes(),
    })?;
    let fifo = file_stat(&format!("{START}/fifo"))
        .map_err(|error| format!("stat fifo: {}", error.description()))?;
    if fifo.mode & S_IFMT != S_IFIFO {
        return Err(format!("fifo mode {:o}", fifo.mode));
    }
    call_status(Call::Mknod {
        mode: 0o020600,
        dev: 0x1234,
        path: format!("{START}/null").as_bytes(),
    })?;
    let node = file_stat(&format!("{START}/null"))
        .map_err(|error| format!("stat node: {}", error.description()))?;
    if node.mode & S_IFMT != S_IFCHR {
        return Err(format!("node mode {:o}", node.mode));
    }
    let entries = file_read_dir(START)
        .map_err(|error| format!("readdir special: {}", error.description()))?;
    let fifo_kind = entries
        .iter()
        .find(|entry| entry.name == "fifo")
        .map(|entry| entry.kind);
    let node_kind = entries
        .iter()
        .find(|entry| entry.name == "null")
        .map(|entry| entry.kind);
    if fifo_kind != Some(DT_FIFO) || node_kind != Some(DT_CHR) {
        return Err(format!(
            "readdir kinds fifo={fifo_kind:?} node={node_kind:?}"
        ));
    }
    println!("posix-fs: special-file ok");
    Ok(())
}

fn statvfs() -> Result<(), String> {
    let client = Client::new();
    let handle = client
        .open(&format!("file:{START}"), READ_ONLY)
        .map_err(|error| format!("statvfs open: {}", error.description()))?;
    let request = CallRequest::new(Call::Statvfs);
    let mut response = [0u8; 128];
    let result = client.call_typed(handle, &request, &mut response);
    let _ = client.close(handle);
    let length = result.map_err(|error| format!("statvfs call: {}", error.description()))?;
    let op = request.op();
    let bytes = &response[..length];
    match CallResponse::decode(op, bytes).map_err(|_| "statvfs decode".to_string())? {
        CallResponse::StatVfs { status: 0, statvfs } => check_statvfs(&statvfs)?,
        CallResponse::StatVfs { status, .. } | CallResponse::Status(status) => {
            return Err(format!("statvfs status {status}"));
        }
        other => return Err(format!("statvfs response {other:?}")),
    }
    println!("posix-fs: statvfs ok");
    Ok(())
}

fn mmap_file() -> Result<(), String> {
    let path = format!("{START}/mmap");
    let data = [0x41u8; 2 * PAGE];
    write_file(&path, &data)?;
    let shared = attach_mmap(&path, 0, 2 * PAGE as u64, true)
        .map_err(|error| format!("shared mmap: {}", error.description()))?;
    let address = raven_rt::sys::map_object(
        shared,
        0,
        2 * PAGE,
        (prot::READ | prot::WRITE) as usize,
        true,
    )
    .map_err(|error| format!("shared map: {}", error.description()))?;
    raven_rt::sys::copy_to_mapping(address, b"MMAP");
    raven_rt::sys::msync(Handle::SELF_PROC, address, 2 * PAGE, MS_SYNC)
        .map_err(|error| format!("msync: {}", error.description()))?;
    let contents =
        file_read(&path).map_err(|error| format!("read shared: {}", error.description()))?;
    if contents.get(..4) != Some(b"MMAP") {
        return Err("shared write-back".to_string());
    }
    raven_rt::sys::unmap(Handle::SELF_PROC, address, 2 * PAGE)
        .map_err(|error| format!("shared unmap: {}", error.description()))?;

    let private = attach_mmap(&path, 0, PAGE as u64, false)
        .map_err(|error| format!("private mmap: {}", error.description()))?;
    let address =
        raven_rt::sys::map_object(private, 0, PAGE, (prot::READ | prot::WRITE) as usize, false)
            .map_err(|error| format!("private map: {}", error.description()))?;
    raven_rt::sys::copy_to_mapping(address, b"PRIV");
    raven_rt::sys::unmap(Handle::SELF_PROC, address, PAGE)
        .map_err(|error| format!("private unmap: {}", error.description()))?;
    let contents =
        file_read(&path).map_err(|error| format!("read private: {}", error.description()))?;
    if contents.get(..4) != Some(b"MMAP") {
        return Err("private mapping changed the file".to_string());
    }

    write_file(&path, &[0x42; 3 * PAGE])?;
    let grown = attach_mmap(&path, 2 * PAGE as u64, PAGE as u64, false)
        .map_err(|error| format!("grown mmap grant: {}", error.description()))?;
    let address = raven_rt::sys::map_object(grown, 2 * PAGE, PAGE, prot::READ, false)
        .map_err(|error| format!("grown mmap: {}", error.description()))?;
    let mut byte = [0u8; 1];
    raven_rt::sys::copy_from_mapping(address, &mut byte);
    if byte != [0x42] {
        return Err("grown mapping did not read the new file bytes".to_string());
    }
    raven_rt::sys::unmap(Handle::SELF_PROC, address, PAGE)
        .map_err(|error| format!("grown unmap: {}", error.description()))?;
    let _ = raven_rt::handle_close(grown);

    // POSIX mmap reserves possible object offsets. Access to a whole page at EOF
    // must signal SIGBUS; rejecting the grant does not exercise that contract.
    let image = raven_rt::map_initfs().map_err(|_| "mmap child initfs map".to_string())?;
    let initfs = Initfs::parse(image).map_err(|_| "mmap child initfs parse".to_string())?;
    let child = spawn(
        &initfs,
        "/init",
        &SpawnOptions {
            args: &["posix-fs", "--mmap-eof-child"],
            env: &[],
        },
    )
    .map_err(|error| format!("mmap child spawn: {error:?}"))?;
    let code = raven_rt::sys::proc_wait(child)
        .map_err(|error| format!("mmap child wait: {}", error.description()))?;
    let _ = raven_rt::handle_close(child);
    if code != 0 {
        return Err(format!("mmap EOF child exited {code}"));
    }
    println!("posix-fs: mmap-file ok");
    Ok(())
}

fn mmap_eof_child() -> Result<(), String> {
    let action = raven_abi::signal::SigAction {
        handler: mmap_eof_signal as *const () as usize,
        mask: [0; 2],
        flags: 0,
        restorer: 0,
    };
    raven_rt::sys::sigaction(raven_abi::signal::SIGBUS, &action)
        .map_err(|error| format!("mmap EOF sigaction: {}", error.description()))?;
    let object = attach_mmap(
        &format!("{START}/mmap"),
        3 * PAGE as u64,
        PAGE as u64,
        false,
    )
    .map_err(|error| format!("mmap EOF grant: {}", error.description()))?;
    let address = raven_rt::sys::map_object(object, 3 * PAGE, PAGE, prot::READ, false)
        .map_err(|error| format!("mmap EOF map: {}", error.description()))?;
    let mut byte = [0u8; 1];
    raven_rt::sys::copy_from_mapping(address, &mut byte);
    Err("mmap EOF read returned without SIGBUS".to_string())
}

extern "C" fn mmap_eof_signal(signo: i32, info: *const u8, _context: *const u8) {
    let code = raven_rt::sys::siginfo_code(info as usize);
    println!("posix-fs: mmap-eof-sigbus signo={signo} code={code}");
    raven_rt::sys::exit(if signo == raven_abi::signal::SIGBUS as i32 && code == 2 {
        0
    } else {
        99
    });
}

fn attach_mmap(path: &str, offset: u64, len: u64, shared: bool) -> Result<Handle, Errno> {
    let client = Client::new();
    let handle = client.open(&format!("file:{path}"), READ_WRITE)?;
    let request = FileMapRequest::new(offset, len, shared, PROT_READ | PROT_WRITE);
    let mut encoded = [0u8; FILE_MAP_LEN];
    request
        .encode(&mut encoded)
        .map_err(|error| error.errno())?;
    let encoded_len = FILE_MAP_LEN;
    let mut response = [0u8; 8];
    let result = client.call(handle, &encoded[..encoded_len], &mut response);
    let count = result?;
    if count == 4 {
        let status = i32::from_le_bytes(response[..4].try_into().map_err(|_| Errno::EPROTO)?);
        return Err(errno_from_status(status));
    }
    if count < 8 {
        return Err(Errno::EPROTO);
    }
    Ok(Handle(u32::from_le_bytes(
        response[..4].try_into().map_err(|_| Errno::EPROTO)?,
    )))
}

fn errno_from_status(status: i32) -> Errno {
    if (-4095..0).contains(&status) {
        Errno(u16::try_from(-status).unwrap_or(Errno::EIO.0))
    } else {
        Errno::EIO
    }
}

fn check_statvfs(statvfs: &StatVfs) -> Result<(), String> {
    if statvfs.block_size == 0
        || statvfs.fragment_size == 0
        || statvfs.blocks == 0
        || statvfs.free_blocks > statvfs.blocks
        || statvfs.name_max == 0
    {
        return Err(format!("statvfs {statvfs:?}"));
    }
    Ok(())
}

fn file_open(path: &str, flags: u32) -> Result<fs::File, Errno> {
    fs::open(&format!("file:{path}"), flags)
}

fn file_stat(path: &str) -> Result<Stat, Errno> {
    fs::stat(&format!("file:{path}"))
}

fn file_read(path: &str) -> Result<Vec<u8>, Errno> {
    fs::read_to_vec(&format!("file:{path}"))
}

fn file_read_dir(path: &str) -> Result<Vec<fs::DirEntry>, Errno> {
    fs::read_dir(&format!("file:{path}"))
}

fn write_file(path: &str, data: &[u8]) -> Result<(), String> {
    let mut file = file_open(path, O_WRONLY | O_CREAT)
        .map_err(|error| format!("open {path}: {}", error.description()))?;
    let written = file
        .write(data)
        .map_err(|error| format!("write {path}: {}", error.description()))?;
    if written != data.len() {
        return Err(format!("short write {path}"));
    }
    file.close()
        .map_err(|error| format!("close {path}: {}", error.description()))
}

fn truncate_handle(path: &str, size: u64) -> Result<(), String> {
    let client = Client::new();
    let handle = client
        .open(&format!("file:{path}"), READ_WRITE)
        .map_err(|error| format!("truncate open: {}", error.description()))?;
    let request = CallRequest::new(Call::Truncate { size });
    let mut response = [0u8; 64];
    let result = client.call_typed(handle, &request, &mut response);
    let _ = client.close(handle);
    let length = result.map_err(|error| format!("truncate call: {}", error.description()))?;
    status_response(request.op(), &response[..length])
}

fn call(call: Call<'_>) -> Result<(u16, Vec<u8>), String> {
    let client = Client::new();
    let root = client
        .open("file:/", READ_ONLY)
        .map_err(|error| format!("root open: {}", error.description()))?;
    let request = CallRequest::new(call);
    let mut response = [0u8; 512];
    let result = client.call_typed(root, &request, &mut response);
    let _ = client.close(root);
    let length =
        result.map_err(|error| format!("call {:?}: {}", request.op(), error.description()))?;
    Ok((request.op(), response[..length].to_vec()))
}

fn call_status(request: Call<'_>) -> Result<(), String> {
    let (op, bytes) = call(request)?;
    status_response(op, &bytes)
}

fn call_status_code(request: Call<'_>) -> Result<i32, String> {
    let (op, bytes) = call(request)?;
    match CallResponse::decode(op, &bytes).map_err(|_| "response decode".to_string())? {
        CallResponse::Status(status) => Ok(status),
        _ => Err("unexpected response".to_string()),
    }
}

fn handle_status_code(
    client: &Client,
    handle: raven_abi::types::Handle,
    request: Call<'_>,
) -> Result<i32, String> {
    let request = CallRequest::new(request);
    let mut response = [0u8; 512];
    let length = client
        .call_typed(handle, &request, &mut response)
        .map_err(|error| format!("handle call: {}", error.description()))?;
    match CallResponse::decode(request.op(), &response[..length])
        .map_err(|_| "handle response decode".to_string())?
    {
        CallResponse::Status(status) => Ok(status),
        other => Err(format!("unexpected handle response {other:?}")),
    }
}

fn handle_lstat(
    client: &Client,
    handle: raven_abi::types::Handle,
    path: &[u8],
) -> Result<Stat, String> {
    let request = CallRequest::new(Call::Lstat { path });
    let mut response = [0u8; 512];
    let length = client
        .call_typed(handle, &request, &mut response)
        .map_err(|error| format!("lstat call: {}", error.description()))?;
    match CallResponse::decode(request.op(), &response[..length])
        .map_err(|_| "lstat response decode".to_string())?
    {
        CallResponse::Stat { status: 0, stat } => Ok(stat),
        other => Err(format!("unexpected lstat response {other:?}")),
    }
}

fn call_readlink(request: Call<'_>) -> Result<Vec<u8>, String> {
    let (op, bytes) = call(request)?;
    match CallResponse::decode(op, &bytes).map_err(|_| "response decode".to_string())? {
        CallResponse::Readlink { status: 0, target } => Ok(target.to_vec()),
        CallResponse::Readlink { status, .. } => Err(format!("readlink status {status}")),
        other => Err(format!("unexpected readlink response {other:?} op={op}")),
    }
}

fn status_response(op: u16, bytes: &[u8]) -> Result<(), String> {
    match CallResponse::decode(op, bytes).map_err(|_| "response decode".to_string())? {
        CallResponse::Status(0) => Ok(()),
        CallResponse::Status(status)
        | CallResponse::Readlink { status, .. }
        | CallResponse::StatFs { status, .. }
        | CallResponse::StatVfs { status, .. }
        | CallResponse::Stat { status, .. } => Err(format!("status {status}")),
    }
}
