// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `PWD`-relative file access through the `file:` scheme.
//!
//! Paths without a scheme are resolved against `PWD` and opened on `file:`. A path containing a
//! `:` before its first `/` is a scheme path (`tty:console`, `file:/tmp/a`) and is passed through
//! unchanged. The client side uses the K60 control records for directory and path operations.

use alloc_crate::string::{String, ToString};
use alloc_crate::vec::Vec;

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, Rights};
use raven_proto_fs::{
    Call, CallRequest, CallResponse, DirEntry as ProtoDirEntry, DirEntryIter, MAX_PATH,
    O_DIRECTORY, O_RDONLY, O_WRONLY, OP_READLINK, OpenFlags, S_IFLNK, S_IFMT, Stat, StatFs,
    normalize_absolute,
};

/// One owned directory entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    /// Inode number.
    pub ino: u64,
    /// `DT_*` type.
    pub kind: u8,
    /// Entry name.
    pub name: String,
}

/// An open `file:` handle.
///
/// The filesystem contract is sequential: the server owns the open-file
/// description cursor and advances it on each `READ`/`WRITE`.  The client does
/// not keep a second offset; a duplicate made with [`File::try_clone`] shares the
/// server-side cursor because `DUP` shares the open-file description.
pub struct File {
    handle: Option<Handle>,
}

impl File {
    /// Request optional input notifications before reading a console file.
    pub fn input_wait(&self) -> Result<crate::input::InputWait, Errno> {
        Ok(crate::input::InputWait::subscribe(
            self.handle.ok_or(Errno::EBADF)?,
        ))
    }

    /// Duplicate the handle.  The new handle shares the open-file description
    /// and therefore the cursor; each handle closes independently.
    pub fn try_clone(&self) -> Result<Self, Errno> {
        let handle = self.handle.ok_or(Errno::EBADF)?;
        let duplicate = raven_scheme::Client::new().dup(handle, Rights::ALL.bits())?;
        Ok(Self {
            handle: Some(duplicate),
        })
    }

    /// Read up to `buffer.len()` bytes from the current cursor.
    pub fn read(&mut self, buffer: &mut [u8]) -> Result<usize, Errno> {
        let handle = self.handle.ok_or(Errno::EBADF)?;
        raven_scheme::Client::new().read(handle, 0, buffer)
    }

    /// Write `buffer` at the current cursor.
    pub fn write(&mut self, buffer: &[u8]) -> Result<usize, Errno> {
        let handle = self.handle.ok_or(Errno::EBADF)?;
        raven_scheme::Client::new().write(handle, 0, buffer)
    }

    /// Read the `FSTAT` record.
    pub fn fstat(&self) -> Result<Stat, Errno> {
        let handle = self.handle.ok_or(Errno::EBADF)?;
        raven_scheme::Client::new().fstat(handle)
    }

    /// Read the rest of the file into a vector.
    pub fn read_to_vec(&mut self) -> Result<Vec<u8>, Errno> {
        let mut data = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let read = self.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            data.extend_from_slice(&buffer[..read]);
        }
        Ok(data)
    }

    /// Close the handle explicitly.
    pub fn close(mut self) -> Result<(), Errno> {
        let handle = self.handle.take().ok_or(Errno::EBADF)?;
        raven_scheme::Client::new().close(handle)
    }

    fn raw_handle(&self) -> Result<Handle, Errno> {
        self.handle.ok_or(Errno::EBADF)
    }
}

impl Drop for File {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = raven_scheme::Client::new().close(handle);
        }
    }
}

/// Return the loader-provided `AT_RAVEN_CWD`, else `PWD`, else `/`.
///
/// The spawner publishes the parent's working directory as `AT_RAVEN_CWD`; a child that reads
/// only `PWD` inherits the wrong directory when the shell exports a stale value.
pub fn cwd() -> String {
    let args = crate::args::current();
    if let Some(path) = args.aux_string(crate::spawn_attrs::AT_RAVEN_CWD)
        && path.starts_with('/')
    {
        return path.to_string();
    }
    match args.env_get("PWD") {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => "/".to_string(),
    }
}

/// True when `path` starts with a scheme name before any `/`.
pub fn has_scheme(path: &str) -> bool {
    match path.find(':') {
        Some(index) => !path[..index].contains('/'),
        None => false,
    }
}

/// Resolve `path` against `pwd`, returning a normalised absolute path or a scheme path.
pub fn resolve_with_pwd(path: &str, pwd: &str) -> String {
    if has_scheme(path) {
        return path.to_string();
    }
    let joined = if path.starts_with('/') {
        path.to_string()
    } else if pwd == "/" {
        alloc_crate::format!("/{path}")
    } else {
        alloc_crate::format!("{pwd}/{path}")
    };
    normalize(&joined).unwrap_or(joined)
}

/// Resolve `path` against [`cwd`].
pub fn resolve(path: &str) -> String {
    resolve_with_pwd(path, &cwd())
}

/// The scheme path for a resolved local path.
///
/// The kernel `OPEN` splits `scheme:suffix`; a bare absolute path has no scheme and would be
/// rejected with `EINVAL`. Local file operations use the `file:` scheme, exactly as libc does.
fn file_scheme_path(resolved: String) -> String {
    if has_scheme(&resolved) {
        resolved
    } else {
        alloc_crate::format!("file:{resolved}")
    }
}

#[cfg(test)]
#[path = "fs_ut.rs"]
mod fs_scheme_ut;

/// Normalise an absolute path.
pub fn normalize(path: &str) -> Result<String, Errno> {
    let mut buffer = [0u8; MAX_PATH];
    normalize_absolute(path, &mut buffer)
        .map(|text| text.to_string())
        .map_err(|error| error.errno())
}

/// Open a path with Linux-valued open flags.
///
/// [`OpenFlags::from_linux`] validates the flags and translates them to the K66
/// wire encoding.  The kernel must carry that encoding before S37 lands; until
/// then a flag outside the legacy READ/WRITE/CREATE bits is rejected with
/// `EINVAL` by the kernel.
pub fn open(path: &str, flags: u32) -> Result<File, Errno> {
    let resolved = file_scheme_path(resolve(path));
    let wire = OpenFlags::from_linux(flags).map_err(|error| error.errno())?;
    let handle = raven_scheme::Client::new().open(&resolved, u32::from(wire.to_wire()))?;
    Ok(File {
        handle: Some(handle),
    })
}

/// Translate Linux open flags to the raw wire bits.
pub fn s11_flags(flags: u32) -> Result<u32, Errno> {
    OpenFlags::from_linux(flags)
        .map(|wire| u32::from(wire.to_wire()))
        .map_err(|error| error.errno())
}

/// Read the entries of a directory path.
///
/// Directory reads are sequential per open-file description.  The server
/// invalidates the description's cursor with `EINVAL` if the directory changes
/// between pages; reopen the path to restart from the beginning.
pub fn read_dir(path: &str) -> Result<Vec<DirEntry>, Errno> {
    let mut file = open(path, O_RDONLY | O_DIRECTORY)?;
    let mut entries = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        entries.extend(decode_dir_entries(&buffer[..read])?);
    }
    Ok(entries)
}

/// A directory entry with its exact byte name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntryBytes {
    /// Inode number.
    pub ino: u64,
    /// `DT_*` type.
    pub kind: u8,
    /// Entry name bytes.
    pub name: Vec<u8>,
}

/// Read the entries of a directory path without requiring UTF-8 names.
pub fn read_dir_bytes(path: &str) -> Result<Vec<DirEntryBytes>, Errno> {
    let mut file = open(path, O_RDONLY | O_DIRECTORY)?;
    let mut entries = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        entries.extend(decode_dir_entries_bytes(&buffer[..read])?);
    }
    Ok(entries)
}

/// Decode one packed K60 directory buffer into byte-named entries.
pub fn decode_dir_entries_bytes(buffer: &[u8]) -> Result<Vec<DirEntryBytes>, Errno> {
    let mut entries = Vec::new();
    for entry in DirEntryIter::new(buffer) {
        let entry: ProtoDirEntry<'_> = entry.map_err(|_| Errno::EPROTO)?;
        entries.push(DirEntryBytes {
            ino: entry.header.ino,
            kind: entry.header.kind,
            name: entry.name.to_vec(),
        });
    }
    Ok(entries)
}

/// Decode one packed K60 directory buffer into owned entries.
pub fn decode_dir_entries(buffer: &[u8]) -> Result<Vec<DirEntry>, Errno> {
    let mut entries = Vec::new();
    for entry in DirEntryIter::new(buffer) {
        let entry: ProtoDirEntry<'_> = entry.map_err(|_| Errno::EPROTO)?;
        let name = String::from_utf8(entry.name.to_vec()).map_err(|_| Errno::EINVAL)?;
        entries.push(DirEntry {
            ino: entry.header.ino,
            kind: entry.header.kind,
            name,
        });
    }
    Ok(entries)
}

/// Stat a path.
fn stat_opens_path(path: &str) -> bool {
    let suffix = path.strip_prefix("file:").unwrap_or(path);
    suffix == "/" || !suffix.starts_with('/') || suffix.ends_with('/')
}

/// Stat a path without opening a FIFO or device; symlinks are followed.
pub fn stat(path: &str) -> Result<Stat, Errno> {
    // A path stat must not open the target: opening a FIFO attaches a pipe endpoint whose
    // `fstat` is not the filesystem metadata. The root OFD itself has no name for `Lstat`, so
    // it keeps the fstat path; every other path uses `Lstat`, and only a real symlink is
    // followed with open/fstat to preserve dangling-link ENOENT and loop ELOOP.
    let suffix = path.strip_prefix("file:").unwrap_or(path);
    if stat_opens_path(path) {
        // The root OFD has no name for `Lstat`, a relative path keeps its PWD semantics, and a
        // trailing slash must be checked as a directory open (a file gives ENOTDIR).
        return open(path, O_RDONLY)?.fstat();
    }
    let stat = match root_stat(Call::Lstat {
        path: suffix.as_bytes(),
    }) {
        Ok(stat) => stat,
        // A mount root is a covered directory, not a provider name; the open/fstat view is the
        // only one the root proxy can serve for that entry.
        Err(Errno::EINVAL) => return open(path, O_RDONLY)?.fstat(),
        Err(error) => return Err(error),
    };
    if stat.mode & S_IFMT == S_IFLNK {
        return open(path, O_RDONLY)?.fstat();
    }
    Ok(stat)
}

fn root_stat(call: Call<'_>) -> Result<Stat, Errno> {
    let root = open("file:/", O_RDONLY)?;
    let request = CallRequest::new(call);
    let mut response = [0u8; 128];
    let length =
        raven_scheme::Client::new().call_typed(root.raw_handle()?, &request, &mut response)?;
    match CallResponse::decode(request.op(), &response[..length]).map_err(|_| Errno::EPROTO)? {
        CallResponse::Stat { status: 0, stat } => Ok(stat),
        CallResponse::Stat { status, .. } => Err(errno_from_status(status)),
        _ => Err(Errno::EPROTO),
    }
}

/// Read a whole file into a vector.
pub fn read_to_vec(path: &str) -> Result<Vec<u8>, Errno> {
    open(path, O_RDONLY)?.read_to_vec()
}

/// Create a directory.
pub fn mkdir(path: &str, mode: u32) -> Result<(), Errno> {
    root_call(Call::Mkdir {
        mode,
        path: path.as_bytes(),
    })
}

/// Remove a file.
pub fn unlink(path: &str) -> Result<(), Errno> {
    root_call(Call::Unlink {
        path: path.as_bytes(),
    })
}

/// Remove an empty directory.
pub fn rmdir(path: &str) -> Result<(), Errno> {
    root_call(Call::Rmdir {
        path: path.as_bytes(),
    })
}

/// Rename `from` to `to`.
pub fn rename(from: &str, to: &str) -> Result<(), Errno> {
    root_call(Call::Rename {
        from: from.as_bytes(),
        to: to.as_bytes(),
    })
}

/// Truncate an open file.
pub fn truncate(path: &str, size: u64) -> Result<(), Errno> {
    let file = open(path, O_WRONLY)?;
    let request = CallRequest::new(Call::Truncate { size });
    let mut response = [0u8; 64];
    let length =
        raven_scheme::Client::new().call_typed(file.raw_handle()?, &request, &mut response)?;
    check_response(request.op(), &response[..length])
}

/// Create a symbolic link.
pub fn symlink(path: &str, target: &str) -> Result<(), Errno> {
    root_call(Call::Symlink {
        path: path.as_bytes(),
        target: target.as_bytes(),
    })
}

/// Read a symbolic link target.
pub fn readlink(path: &str) -> Result<String, Errno> {
    let root = open("file:/", O_RDONLY)?;
    let request = CallRequest::new(Call::Readlink {
        path: path.as_bytes(),
    });
    let mut response = [0u8; 256];
    let length =
        raven_scheme::Client::new().call_typed(root.raw_handle()?, &request, &mut response)?;
    match CallResponse::decode(OP_READLINK, &response[..length]).map_err(|_| Errno::EPROTO)? {
        CallResponse::Readlink { status: 0, target } => {
            String::from_utf8(target.to_vec()).map_err(|_| Errno::EINVAL)
        }
        CallResponse::Readlink { status, .. }
        | CallResponse::Status(status)
        | CallResponse::StatFs { status, .. }
        | CallResponse::StatVfs { status, .. }
        | CallResponse::Stat { status, .. } => Err(errno_from_status(status)),
    }
}

/// Change permission bits.
pub fn chmod(path: &str, mode: u32) -> Result<(), Errno> {
    root_call(Call::Chmod {
        mode,
        path: path.as_bytes(),
    })
}

/// Check `mode` (`4` read, `2` write, `1` execute) at `path` for the caller.
pub fn access(path: &str, mode: u32) -> Result<(), Errno> {
    root_call(Call::Access {
        mode,
        path: path.as_bytes(),
    })
}

/// Flush filesystem state.
pub fn sync() -> Result<(), Errno> {
    root_call(Call::Sync)
}

/// Mount `scheme` at an absolute path.
pub fn mount(path: &str, scheme: &str) -> Result<(), Errno> {
    mount_with_policy(path, scheme, 0)
}

/// Mount with `raven_abi::exec` policy flags.
pub fn mount_with_policy(path: &str, scheme: &str, policy: u32) -> Result<(), Errno> {
    root_call(Call::Mount {
        path: path.as_bytes(),
        scheme: scheme.as_bytes(),
        policy,
    })
}

/// Unmount an absolute path.
pub fn umount(path: &str) -> Result<(), Errno> {
    root_call(Call::Umount {
        path: path.as_bytes(),
    })
}

/// Read filesystem statistics.
pub fn statfs(path: &str) -> Result<StatFs, Errno> {
    let _ = path;
    let root = open("file:/", O_RDONLY)?;
    let request = CallRequest::new(Call::Statfs);
    let mut response = [0u8; 64];
    let length =
        raven_scheme::Client::new().call_typed(root.raw_handle()?, &request, &mut response)?;
    match CallResponse::decode(request.op(), &response[..length]).map_err(|_| Errno::EPROTO)? {
        CallResponse::StatFs { status: 0, statfs } => Ok(statfs),
        CallResponse::StatFs { status, .. }
        | CallResponse::StatVfs { status, .. }
        | CallResponse::Stat { status, .. }
        | CallResponse::Status(status) => Err(errno_from_status(status)),
        CallResponse::Readlink { status, .. } => Err(errno_from_status(status)),
    }
}

fn root_call(call: Call<'_>) -> Result<(), Errno> {
    let root = open("file:/", O_RDONLY)?;
    let request = CallRequest::new(call);
    let mut response = [0u8; 64];
    let length =
        raven_scheme::Client::new().call_typed(root.raw_handle()?, &request, &mut response)?;
    check_response(request.op(), &response[..length])
}

fn check_response(op: u16, response: &[u8]) -> Result<(), Errno> {
    match CallResponse::decode(op, response).map_err(|_| Errno::EPROTO)? {
        CallResponse::Status(status) => status_result(status),
        CallResponse::Readlink { status, .. }
        | CallResponse::StatFs { status, .. }
        | CallResponse::StatVfs { status, .. }
        | CallResponse::Stat { status, .. } => status_result(status),
    }
}

fn status_result(status: i32) -> Result<(), Errno> {
    if status == 0 {
        Ok(())
    } else {
        Err(errno_from_status(status))
    }
}

fn errno_from_status(status: i32) -> Errno {
    if (-4095..0).contains(&status) {
        Errno(u16::try_from(-status).unwrap_or(Errno::EIO.0))
    } else {
        Errno::EIO
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use raven_proto_fs::{
        DIRENT_HEADER_LEN, DT_DIR, DT_REG, O_APPEND, O_CREAT, O_EXCL, O_RDWR, O_TRUNC, S_IFDIR,
        S_IFREG,
    };

    #[test]
    fn resolve_absolute_path() {
        assert_eq!(resolve_with_pwd("/tmp/a", "/home/me"), "/tmp/a");
        assert_eq!(resolve_with_pwd("/tmp/../a", "/home/me"), "/a");
    }

    #[test]
    fn resolve_relative_path() {
        assert_eq!(resolve_with_pwd("a", "/tmp"), "/tmp/a");
        assert_eq!(resolve_with_pwd("a/../b", "/tmp"), "/tmp/b");
        assert_eq!(resolve_with_pwd("a", "/"), "/a");
    }

    #[test]
    fn resolve_keeps_scheme_paths() {
        assert_eq!(resolve_with_pwd("file:/tmp", "/home"), "file:/tmp");
        assert_eq!(resolve_with_pwd("tty:console", "/home"), "tty:console");
        assert!(!has_scheme("/tmp/a:b"));
        assert!(has_scheme("echo:hello"));
    }

    #[test]
    fn resolve_rejects_escape_fallback_keeps_input() {
        assert_eq!(resolve_with_pwd("../../x", "/tmp"), "/tmp/../../x");
    }

    #[test]
    fn normalize_uses_the_k60_helper() {
        assert_eq!(normalize("/a/./b/../c").unwrap(), "/a/c");
        assert_eq!(normalize("relative"), Err(Errno::EINVAL));
    }

    #[test]
    fn s11_flags_map_access_and_create() {
        assert_eq!(s11_flags(O_RDONLY).unwrap(), 1);
        assert_eq!(s11_flags(O_WRONLY).unwrap(), 2);
        assert_eq!(s11_flags(O_RDWR).unwrap(), 3);
        assert_eq!(s11_flags(O_RDWR | O_CREAT).unwrap(), 7);
        assert_eq!(
            s11_flags(O_RDWR | O_CREAT | O_EXCL | O_TRUNC | O_APPEND).unwrap(),
            0x3f
        );
        assert_eq!(s11_flags(3), Err(Errno::EINVAL));
        assert_eq!(s11_flags(O_RDONLY | 0o2000000), Err(Errno::EINVAL));
    }

    #[test]
    fn decode_two_directory_entries() {
        let mut buffer = [0u8; 48];
        let first = ProtoDirEntry {
            header: raven_proto_fs::DirEntryHeader {
                ino: 1,
                kind: DT_REG,
                name_len: 1,
                pad: [0; 6],
            },
            name: b"a",
        };
        let second = ProtoDirEntry {
            header: raven_proto_fs::DirEntryHeader {
                ino: 2,
                kind: DT_DIR,
                name_len: 1,
                pad: [0; 6],
            },
            name: b"b",
        };
        let first_len = first.encode(&mut buffer).unwrap();
        second.encode(&mut buffer[first_len..]).unwrap();
        let entries = decode_dir_entries(&buffer).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "a");
        assert_eq!(entries[1].name, "b");
        assert_eq!(entries[1].kind, DT_DIR);
    }

    #[test]
    fn decode_bad_directory_entry_is_eproto() {
        assert!(decode_dir_entries(&[0u8; 8]).is_err());
    }

    #[test]
    fn dir_entry_kind_maps_from_mode() {
        assert_eq!(raven_proto_fs::dirent_kind(S_IFREG | 0o644), DT_REG);
        assert_eq!(raven_proto_fs::dirent_kind(S_IFDIR | 0o755), DT_DIR);
    }

    #[test]
    fn header_size_matches_k60() {
        assert_eq!(DIRENT_HEADER_LEN, 16);
    }
}
