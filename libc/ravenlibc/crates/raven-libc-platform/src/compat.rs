// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Compatibility aliases and the thin `*at`/`*64`/BSD spellings.
//!
//! The C shell exports these names; the bodies are one call to the canonical operation. A name
//! whose primitive is missing stays a registered stub in [`crate::stubs`] and is not repeated
//! here as a fake success.

use alloc::vec::Vec;

use raven_abi::errno::Errno;
use raven_libc_abi::fcntl;
use raven_libc_abi::generated::resource::RLIMIT_NOFILE;

use crate::backend::SysBackend;
use crate::fd::ofd::OfdKind;
use crate::lock::Lock;
use crate::platform::{AccessCredentials, Platform};

/// `posix_close`.
pub fn posix_close<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
) -> Result<(), Errno> {
    platform.close(fd)
}

/// `closefrom`.
pub fn closefrom<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    first: u32,
) -> Result<(), Errno> {
    platform.close_from(first)
}

/// `close_range`.
pub fn close_range<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    first: u32,
    last: u32,
) -> Result<(), Errno> {
    platform.close_range(first, last)
}

/// `open64`.
pub fn open64<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    path: &[u8],
    flags: u32,
    mode: u32,
) -> Result<i32, Errno> {
    platform.open(path, flags, mode)
}

/// `openat64`.
pub fn openat64<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    dirfd: i32,
    path: &[u8],
    flags: u32,
    mode: u32,
) -> Result<i32, Errno> {
    platform.openat(dirfd, path, flags, mode)
}

/// `creat64`.
pub fn creat64<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    path: &[u8],
    mode: u32,
) -> Result<i32, Errno> {
    platform.creat(path, mode)
}

/// `dup3`.
pub fn dup3<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    old: i32,
    new: i32,
    flags: i32,
) -> Result<i32, Errno> {
    if flags & !fcntl::O_CLOEXEC != 0 {
        return Err(Errno::EINVAL);
    }
    if old == new {
        return Err(Errno::EINVAL);
    }
    platform.dup2(old, new, flags & fcntl::O_CLOEXEC != 0)
}

/// `fcntl(F_DUPFD, F_DUPFD_CLOEXEC)` is a method; this alias helps the 64-bit spelling table.
pub fn lseek64<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
    offset: i64,
    whence: i32,
) -> Result<i64, Errno> {
    platform.lseek(fd, offset, whence)
}

/// `ftruncate64`.
pub fn ftruncate64<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
    size: i64,
) -> Result<(), Errno> {
    platform.ftruncate(fd, size)
}

/// `truncate64`.
pub fn truncate64<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    path: &[u8],
    size: i64,
) -> Result<(), Errno> {
    platform.truncate(path, size)
}

/// `pread64`: the 64-bit `off_t` spelling of [`crate::platform::Platform::pread`].
pub fn pread64<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
    buf: &mut [u8],
    offset: i64,
) -> Result<usize, Errno> {
    platform.pread(fd, buf, offset)
}

/// `pwrite64`: the 64-bit `off_t` spelling of [`crate::platform::Platform::pwrite`].
pub fn pwrite64<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
    buf: &[u8],
    offset: i64,
) -> Result<usize, Errno> {
    platform.pwrite(fd, buf, offset)
}

/// `preadv`: one positioned read per vector chunk at an advancing offset.
///
/// The shared file cursor is untouched; a short read, EOF or an error after some bytes
/// returns the bytes already read (FreeBSD `kern_preadv`).
pub fn preadv<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
    bufs: &mut [&mut [u8]],
    offset: i64,
) -> Result<usize, Errno> {
    let total = bufs
        .iter()
        .try_fold(0usize, |sum, buf| sum.checked_add(buf.len()))
        .ok_or(Errno::EOVERFLOW)?;
    // POSIX finishes a zero-length vector with 0 and no other result.
    if total == 0 {
        return Ok(0);
    }
    let mut done = 0usize;
    let mut at = offset;
    while done < total {
        let want = (total - done).min(crate::io::BOUNCE_LIMIT);
        let mut bounce = alloc::vec![0u8; want];
        let count = match platform.pread(fd, &mut bounce, at) {
            Ok(count) => count.min(want),
            Err(_) if done != 0 => break,
            Err(error) => return Err(error),
        };
        if count == 0 {
            break;
        }
        let end = done.saturating_add(count);
        let mut base = 0usize;
        for buf in bufs.iter_mut() {
            let limit = base.saturating_add(buf.len());
            let from = done.max(base);
            let to = end.min(limit);
            if from < to {
                let source = from.saturating_sub(done);
                let target = from.saturating_sub(base);
                let length = to.saturating_sub(from);
                if let (Some(src), Some(dst)) = (
                    bounce.get(source..source.saturating_add(length)),
                    buf.get_mut(target..target.saturating_add(length)),
                ) {
                    dst.copy_from_slice(src);
                }
            }
            base = limit;
        }
        at = at
            .checked_add(i64::try_from(count).map_err(|_| Errno::EOVERFLOW)?)
            .ok_or(Errno::EOVERFLOW)?;
        done = end;
        if count < want {
            break;
        }
    }
    Ok(done)
}

/// `pwritev`: one positioned write per vector chunk at an advancing offset.
///
/// The shared file cursor is untouched; a short write or an error after some bytes returns
/// the bytes already written (FreeBSD `kern_pwritev`).
pub fn pwritev<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
    bufs: &[&[u8]],
    offset: i64,
) -> Result<usize, Errno> {
    let total = bufs
        .iter()
        .try_fold(0usize, |sum, buf| sum.checked_add(buf.len()))
        .ok_or(Errno::EOVERFLOW)?;
    // POSIX finishes a zero-length vector with 0 and no other result.
    if total == 0 {
        return Ok(0);
    }
    let mut done = 0usize;
    let mut at = offset;
    while done < total {
        let want = (total - done).min(crate::io::BOUNCE_LIMIT);
        let mut bounce = alloc::vec![0u8; want];
        let end = done.saturating_add(want);
        let mut base = 0usize;
        for buf in bufs {
            let limit = base.saturating_add(buf.len());
            let from = done.max(base);
            let to = end.min(limit);
            if from < to {
                let source = from.saturating_sub(base);
                let target = from.saturating_sub(done);
                let length = to.saturating_sub(from);
                if let (Some(src), Some(dst)) = (
                    buf.get(source..source.saturating_add(length)),
                    bounce.get_mut(target..target.saturating_add(length)),
                ) {
                    dst.copy_from_slice(src);
                }
            }
            base = limit;
        }
        let count = match platform.pwrite(fd, &bounce, at) {
            Ok(count) => count.min(want),
            Err(_) if done != 0 => break,
            Err(error) => return Err(error),
        };
        if count == 0 {
            break;
        }
        at = at
            .checked_add(i64::try_from(count).map_err(|_| Errno::EOVERFLOW)?)
            .ok_or(Errno::EOVERFLOW)?;
        done = done.saturating_add(count);
        if count < want {
            break;
        }
    }
    Ok(done)
}

/// `preadv2`: the positioned vectored read with the supported flag set.
pub fn preadv2<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
    bufs: &mut [&mut [u8]],
    offset: i64,
    _flags: i32,
) -> Result<usize, Errno> {
    preadv(platform, fd, bufs, offset)
}

/// `pwritev2`: the positioned vectored write with the supported flag set.
pub fn pwritev2<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
    bufs: &[&[u8]],
    offset: i64,
    _flags: i32,
) -> Result<usize, Errno> {
    pwritev(platform, fd, bufs, offset)
}

/// `fdatasync` is `fsync` with a data-only flag until PG-21.
pub fn fdatasync<B: SysBackend, L: Lock>(platform: &Platform<B, L>, fd: i32) -> Result<(), Errno> {
    platform.fsync(fd)
}

/// `syncfs`.
pub fn syncfs<B: SysBackend, L: Lock>(platform: &Platform<B, L>, _fd: i32) -> Result<(), Errno> {
    platform.sync()
}

/// `posix_fadvise64`.
pub fn posix_fadvise64<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
    offset: i64,
    len: i64,
    advice: i32,
) -> Result<(), Errno> {
    platform.posix_fadvise(fd, offset, len, advice)
}

/// `stat64`.
pub fn stat64<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    path: &[u8],
) -> Result<raven_libc_abi::structs::Stat, Errno> {
    platform.stat(path)
}

/// `lstat64`.
pub fn lstat64<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    path: &[u8],
) -> Result<raven_libc_abi::structs::Stat, Errno> {
    platform.lstat(path)
}

/// `fstat64`.
pub fn fstat64<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
) -> Result<raven_libc_abi::structs::Stat, Errno> {
    platform.fstat(fd)
}

/// `fstatat`.
pub fn fstatat<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    dirfd: i32,
    path: &[u8],
    flags: i32,
) -> Result<raven_libc_abi::structs::Stat, Errno> {
    platform.stat_at(dirfd, path, flags)
}

/// `newfstatat` (Linux spelling).
pub fn newfstatat<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    dirfd: i32,
    path: &[u8],
    flags: i32,
) -> Result<raven_libc_abi::structs::Stat, Errno> {
    platform.stat_at(dirfd, path, flags)
}

/// `fstatat64`.
pub fn fstatat64<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    dirfd: i32,
    path: &[u8],
    flags: i32,
) -> Result<raven_libc_abi::structs::Stat, Errno> {
    platform.stat_at(dirfd, path, flags)
}

/// `faccessat`: `AT_EACCESS` selects the effective ids and `AT_SYMLINK_NOFOLLOW` the link.
pub fn faccessat<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    dirfd: i32,
    path: &[u8],
    mode: i32,
    flags: i32,
    real: AccessCredentials,
    effective: AccessCredentials,
) -> Result<(), Errno> {
    if flags & !(fcntl::AT_EACCESS | fcntl::AT_SYMLINK_NOFOLLOW) != 0 {
        return Err(Errno::EINVAL);
    }
    let absolute = platform.absolute_at(dirfd, path)?;
    let credentials = if flags & fcntl::AT_EACCESS != 0 {
        effective
    } else {
        real
    };
    platform.access_with_credentials(
        &absolute,
        mode,
        credentials,
        flags & fcntl::AT_SYMLINK_NOFOLLOW != 0,
    )
}

/// `eaccess`: the effective-credential alias.
///
/// The shell supplies the effective snapshot only for `faccessat(AT_EACCESS)`; this alias
/// keeps the device-root identity until its own export passes the backend snapshot.
pub fn eaccess<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    path: &[u8],
    mode: i32,
) -> Result<(), Errno> {
    platform.access(path, mode)
}

/// `euidaccess`: the effective-credential alias, same snapshot rule as `eaccess`.
pub fn euidaccess<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    path: &[u8],
    mode: i32,
) -> Result<(), Errno> {
    platform.access(path, mode)
}

/// `fchmodat`: `AT_SYMLINK_NOFOLLOW` is `EOPNOTSUPP`; the descriptor-relative form works.
pub fn fchmodat<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    dirfd: i32,
    path: &[u8],
    mode: u32,
    flags: i32,
) -> Result<(), Errno> {
    platform.fchmodat(dirfd, path, mode, flags)
}

/// `fchownat`: the descriptor-relative ownership change; `AT_SYMLINK_NOFOLLOW` selects
/// `OP_LCHOWN`.
pub fn fchownat<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    dirfd: i32,
    path: &[u8],
    uid: u32,
    gid: u32,
    flags: i32,
) -> Result<(), Errno> {
    platform.fchownat(dirfd, path, uid, gid, flags)
}

/// `lchmod`: `EOPNOTSUPP` (Linux behaviour).
pub fn lchmod<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    path: &[u8],
    _mode: u32,
) -> Result<(), Errno> {
    let _ = platform.lstat(path)?;
    Err(Errno::EOPNOTSUPP)
}

/// `symlinkat`.
pub fn symlinkat<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    target: &[u8],
    dirfd: i32,
    link: &[u8],
) -> Result<(), Errno> {
    platform.symlinkat(target, dirfd, link)
}

/// `readlinkat`.
pub fn readlinkat<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    dirfd: i32,
    path: &[u8],
    buf: &mut [u8],
) -> Result<usize, Errno> {
    let absolute = platform.absolute_at(dirfd, path)?;
    platform.readlink(&absolute, buf)
}

/// `linkat`: each path resolves against its own directory descriptor.
pub fn linkat<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    olddirfd: i32,
    oldpath: &[u8],
    newdirfd: i32,
    newpath: &[u8],
    flags: i32,
) -> Result<(), Errno> {
    platform.linkat(olddirfd, oldpath, newdirfd, newpath, flags)
}

/// `renameat`.
pub fn renameat<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    olddir: i32,
    from: &[u8],
    newdir: i32,
    to: &[u8],
) -> Result<(), Errno> {
    platform.renameat(olddir, from, newdir, to)
}

/// `mkdirat`.
pub fn mkdirat<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    dirfd: i32,
    path: &[u8],
    mode: u32,
) -> Result<(), Errno> {
    platform.mkdirat(dirfd, path, mode)
}

/// `umask`.
pub fn umask<B: SysBackend, L: Lock>(platform: &Platform<B, L>, mask: u32) -> u32 {
    platform.set_umask(mask)
}

/// `fstatfs`.
pub fn fstatfs<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
) -> Result<raven_proto_fs::StatFs, Errno> {
    platform.fstatfs(fd)
}

/// `statfs`.
pub fn statfs<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    path: &[u8],
) -> Result<raven_proto_fs::StatFs, Errno> {
    platform.statfs(path)
}

/// `statfs64`.
pub fn statfs64<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    path: &[u8],
) -> Result<raven_proto_fs::StatFs, Errno> {
    platform.statfs(path)
}

/// `fstatfs64`.
pub fn fstatfs64<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
) -> Result<raven_proto_fs::StatFs, Errno> {
    platform.fstatfs(fd)
}

/// `fstatvfs64`.
pub fn fstatvfs64<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
) -> Result<raven_libc_abi::structs::Statvfs, Errno> {
    platform.fstatvfs(fd)
}

/// `statvfs64`.
pub fn statvfs64<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    path: &[u8],
) -> Result<raven_libc_abi::structs::Statvfs, Errno> {
    platform.statvfs(path)
}

/// `mmap64`.
pub fn mmap64<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    addr: usize,
    len: usize,
    protection: i32,
    flags: i32,
    fd: i32,
    offset: i64,
) -> Result<usize, Errno> {
    crate::mem::mmap(platform, addr, len, protection, flags, fd, offset)
}

/// `epoll_create` (the size argument is ignored since Linux 2.6.8).
pub fn epoll_create<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    _size: i32,
) -> Result<i32, Errno> {
    crate::poll::epoll_create1(platform, 0)
}

/// The live pty pair behind `fd`, and whether it is the master endpoint.
///
/// A descriptor inherited across exec has no `ofd.path` (the kernel keeps no name for it). The
/// pty service still knows the live pair: FreeBSD `ttyname_r` names the device from the file
/// identity (`fdevname_r` -> `fstat` + `devname`), and Raven's wire `Stat` has no `st_rdev`, so
/// ptyd reports the endpoint in `st_ino` (slave `2N+2`, master `2N+1`; `docs/pty.md`,
/// `pairs.rs`). A console answers `GET_TERMIOS` with `ENOSYS`, so it is never named as a pty.
pub fn pty_pair<B: SysBackend, L: Lock>(platform: &Platform<B, L>, fd: i32) -> Option<(u64, bool)> {
    let (kind, handle) = {
        let reference = platform.get(fd).ok()?;
        (reference.kind(), reference.handle())
    };
    // A v1 spawn entry has no kind; the endpoint itself still answers the termios request. A
    // regular file, pipe or console fails it, so this cannot name a non-pty descriptor.
    if kind == OfdKind::Unknown {
        let mut request = [0u8; raven_proto_tty::TERMIOS_LEN];
        raven_proto_tty::encode_get_termios_request(&mut request);
        let mut response = [0u8; raven_proto_tty::TERMIOS_LEN];
        if platform
            .backend()
            .call(handle, &request, &mut response)
            .is_err()
        {
            return None;
        }
    } else if kind != OfdKind::Tty || !crate::ioctl::tty::is_pty_endpoint(platform, fd) {
        return None;
    }
    let stat = platform.fstat(fd).ok()?;
    if u32::from(stat.st_mode) & raven_libc_abi::stat::S_IFMT != raven_libc_abi::stat::S_IFCHR {
        return None;
    }
    let ino = stat.st_ino;
    if ino >= 2 && ino % 2 == 0 {
        Some(((ino - 2) / 2, false))
    } else if ino >= 1 {
        Some(((ino - 1) / 2, true))
    } else {
        None
    }
}

/// `ttyname`; the shell copies the returned bytes into its per-thread buffer.
pub fn ttyname<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
) -> Result<Vec<u8>, Errno> {
    let reference = platform.get(fd)?;
    let kind = reference.kind();
    if kind != OfdKind::Tty && kind != OfdKind::Unknown {
        return Err(Errno::ENOTTY);
    }
    if let Some(path) = reference.path() {
        return Ok(path.to_vec());
    }
    drop(reference);
    match pty_pair(platform, fd) {
        Some((pair, false)) => Ok(alloc::format!("/dev/pts/{pair}").into_bytes()),
        _ => Err(Errno::ENOTTY),
    }
}

/// `ttyname_r`.
pub fn ttyname_r<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
    buf: &mut [u8],
) -> Result<usize, Errno> {
    let name = ttyname(platform, fd)?;
    let needed = name.len().saturating_add(1);
    if buf.len() < needed {
        return Err(Errno::ERANGE);
    }
    buf.get_mut(..name.len())
        .ok_or(Errno::ERANGE)?
        .copy_from_slice(&name);
    if let Some(slot) = buf.get_mut(name.len()) {
        *slot = 0;
    }
    Ok(needed)
}

/// `lockf64`.
pub fn lockf64<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
    function: i32,
    size: i64,
) -> Result<(), Errno> {
    platform.lockf(fd, function, size)
}

/// `mlock2`.
pub fn mlock2<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    addr: usize,
    len: usize,
    _flags: i32,
) -> Result<(), Errno> {
    crate::mem::mlock(platform, addr, len)
}

/// `posix_madvise`.
pub fn posix_madvise<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    addr: usize,
    len: usize,
    advice: i32,
) -> Result<(), Errno> {
    crate::mem::madvise(platform, addr, len, advice)
}

/// `get_current_dir_name`.
pub fn get_current_dir_name<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
) -> Result<Vec<u8>, Errno> {
    let mut cwd = platform.cwd();
    cwd.push(0);
    Ok(cwd)
}

/// `getrlimit`.
pub fn getrlimit<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    resource: i32,
) -> Result<(u64, u64), Errno> {
    if resource != RLIMIT_NOFILE {
        return Err(Errno::EINVAL);
    }
    let limits = platform.rlimits();
    Ok((u64::from(limits.nofile_soft), u64::from(limits.nofile_hard)))
}

/// `setrlimit`.
pub fn setrlimit<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    resource: i32,
    soft: u64,
    hard: u64,
) -> Result<(), Errno> {
    if resource != RLIMIT_NOFILE || soft > hard || hard > u64::from(u32::MAX) {
        return Err(Errno::EINVAL);
    }
    platform.set_nofile_limits(soft as u32, hard as u32);
    Ok(())
}

/// `setrlimit64`: the native 64-bit alias.
pub fn setrlimit64<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    resource: i32,
    soft: u64,
    hard: u64,
) -> Result<(), Errno> {
    setrlimit(platform, resource, soft, hard)
}

/// `prlimit`.
pub fn prlimit<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    _pid: i32,
    resource: i32,
    new: Option<(u64, u64)>,
) -> Result<(u64, u64), Errno> {
    if let Some((soft, hard)) = new {
        setrlimit(platform, resource, soft, hard)?;
    }
    getrlimit(platform, resource)
}

/// `getrlimit64`.
pub fn getrlimit64<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    resource: i32,
) -> Result<(u64, u64), Errno> {
    getrlimit(platform, resource)
}

/// `getpriority`: `ENOSYS` until PG-28.
pub fn getpriority<B: SysBackend, L: Lock>(
    _platform: &Platform<B, L>,
    _which: i32,
    _who: i32,
) -> Result<i32, Errno> {
    Err(Errno::ENOSYS)
}

/// `setpriority`: `ENOSYS` until PG-28.
pub fn setpriority<B: SysBackend, L: Lock>(
    _platform: &Platform<B, L>,
    _which: i32,
    _who: i32,
    _priority: i32,
) -> Result<(), Errno> {
    Err(Errno::ENOSYS)
}

/// `nice` with the O-6 default: non-negative is a no-op success, negative is `EPERM`.
pub fn nice<B: SysBackend, L: Lock>(
    _platform: &Platform<B, L>,
    increment: i32,
) -> Result<i32, Errno> {
    crate::sched::nice(increment, None, |_| Ok(()))
}

/// `time`.
pub fn time<B: SysBackend, L: Lock>(platform: &Platform<B, L>) -> Result<i64, Errno> {
    Ok(crate::time::clock_gettime(platform, 0)?.tv_sec)
}

/// `getdents`: a raw `READ` on a directory handle.
pub fn getdents<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
    buf: &mut [u8],
) -> Result<usize, Errno> {
    // The file servers return the packed K60 entry format; `getdents` returns the public FreeBSD
    // `struct dirent` records of `include/dirent.h`. A K60 record (16+name, 8-aligned) expands to
    // the donor 24-byte header plus name and NUL, at most 5/3 (272 -> 280), so reading 3/5 of the
    // caller buffer keeps every encoded record inside it and never advances the server cursor
    // past an entry that was not returned.
    if buf.len() < crate::dir::DIRENT_MIN_BUFFER {
        return Err(Errno::EINVAL);
    }
    let raw_len = (buf.len().saturating_mul(3) / 5).min(4096);
    let mut raw = [0u8; 4096];
    let length = platform.read(fd, &mut raw[..raw_len])?;
    crate::dir::encode_dirents(&raw[..length], buf)
}

/// `getdirentries` (BSD spelling of `getdents`).
pub fn getdirentries<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
    buf: &mut [u8],
) -> Result<usize, Errno> {
    platform.read(fd, buf)
}

/// `umount2`.
pub fn umount2<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    target: &[u8],
    _flags: i32,
) -> Result<(), Errno> {
    platform.umount(target)
}

/// `unmount` (BSD spelling).
pub fn unmount<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    target: &[u8],
    flags: i32,
) -> Result<(), Errno> {
    umount2(platform, target, flags)
}

#[cfg(test)]
#[path = "compat_ut.rs"]
mod tests;
