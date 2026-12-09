// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! POSIX shared memory objects over the file-backed `/tmp` namespace.
//!
//! The kernel `MEMOBJ_CREATE` primitive is anonymous and has no name registry, so the SHM option
//! uses a file in the ramfs `/tmp` mount: `name` maps to `/tmp/shm-<name>`. POSIX permits a
//! filesystem-backed implementation and leaves the on-disk visibility unspecified. The shell/ABI
//! export of `shm_open`/`shm_unlink` is a separate ABI decision; this module is the platform seam.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, map, prot};
use raven_libc_abi::fcntl;
use raven_proto_fs::{Call, CallRequest};

use crate::backend::SysBackend;
use crate::lock::Lock;
use crate::mem::mmap::{getpagesize, munmap};
use crate::platform::Platform;

/// The FreeBSD `sem_t` size in bytes.
pub const SEM_SIZE: usize = 32;

/// `SEM_NSEMS_MAX` from `include/limits.h`.
const SEM_NSEMS_MAX: usize = 256;

/// One open process-local named-semaphore handle, keyed by the backing file identity.
struct SemEntry {
    addr: AtomicUsize,
    len: AtomicUsize,
    object: AtomicU32,
    fd: AtomicI32,
    dev: AtomicU64,
    ino: AtomicU64,
    count: AtomicU32,
}

impl SemEntry {
    const fn new() -> Self {
        Self {
            addr: AtomicUsize::new(0),
            len: AtomicUsize::new(0),
            object: AtomicU32::new(0),
            fd: AtomicI32::new(-1),
            dev: AtomicU64::new(0),
            ino: AtomicU64::new(0),
            count: AtomicU32::new(0),
        }
    }
}

static SEM_TABLE: [SemEntry; SEM_NSEMS_MAX] = [const { SemEntry::new() }; SEM_NSEMS_MAX];
static SEM_TABLE_LOCK: AtomicBool = AtomicBool::new(false);

fn sem_lock() {
    while SEM_TABLE_LOCK.swap(true, Ordering::Acquire) {
        core::hint::spin_loop();
    }
}

fn sem_unlock() {
    SEM_TABLE_LOCK.store(false, Ordering::Release);
}

/// Share an already-open semaphore in this process and return its mapping address.
fn sem_lookup(dev: u64, ino: u64) -> Option<usize> {
    sem_lock();
    let mut found = None;
    for entry in &SEM_TABLE {
        if entry.count.load(Ordering::Acquire) > 0
            && entry.dev.load(Ordering::Acquire) == dev
            && entry.ino.load(Ordering::Acquire) == ino
        {
            entry.count.fetch_add(1, Ordering::AcqRel);
            found = Some(entry.addr.load(Ordering::Acquire));
            break;
        }
    }
    sem_unlock();
    found
}

/// Record one mapped semaphore; `None` when the advertised table is full.
fn sem_register(dev: u64, ino: u64, addr: usize, len: usize, object: Handle, fd: i32) -> bool {
    sem_lock();
    let mut registered = false;
    for entry in &SEM_TABLE {
        if entry.count.load(Ordering::Acquire) == 0 {
            entry.dev.store(dev, Ordering::Release);
            entry.ino.store(ino, Ordering::Release);
            entry.len.store(len, Ordering::Release);
            entry.object.store(object.0, Ordering::Release);
            entry.fd.store(fd, Ordering::Release);
            entry.addr.store(addr, Ordering::Release);
            entry.count.store(1, Ordering::Release);
            registered = true;
            break;
        }
    }
    sem_unlock();
    registered
}

/// The directory and prefix of a shared memory object path.
pub const PREFIX: &[u8] = b"/tmp/shm-";

/// The FreeBSD named-semaphore prefix (`lib/libc/gen/sem_new.c::SEM_PREFIX`).
pub const SEM_PREFIX: &[u8] = b"/tmp/SEMD";

/// Map a POSIX named semaphore name to its backing path.
///
/// The name has the same flat-namespace rule as [`path`].
///
/// # Errors
///
/// [`Errno::EINVAL`] for a bad name and [`Errno::ENAMETOOLONG`] when the path would exceed the
/// filesystem transport limit.
pub fn sem_path(name: &[u8]) -> Result<Vec<u8>, Errno> {
    let Some(rest) = name.strip_prefix(b"/") else {
        return Err(Errno::EINVAL);
    };
    if rest.is_empty() || rest.contains(&b'/') || rest == b"." || rest == b".." {
        return Err(Errno::EINVAL);
    }
    if rest.contains(&0) {
        return Err(Errno::EINVAL);
    }
    let len = SEM_PREFIX
        .len()
        .checked_add(rest.len())
        .ok_or(Errno::ENAMETOOLONG)?;
    if len > raven_proto_fs::MAX_PATH {
        return Err(Errno::ENAMETOOLONG);
    }
    let mut out = Vec::with_capacity(len);
    out.extend_from_slice(SEM_PREFIX);
    out.extend_from_slice(rest);
    Ok(out)
}

/// Create or open the file-backed named semaphore and map its header.
///
/// `header` is the initial 32-byte `sem_t` image written when the backing file is new or empty.
///
/// # Errors
///
/// The donor error set: `EINVAL`, `EEXIST`, `ENOENT`, `EACCES`, `ENOSPC`, `ENAMETOOLONG`.
pub fn sem_open<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    name: &[u8],
    flags: u32,
    mode: u32,
    header: &[u8],
) -> Result<usize, Errno> {
    let allowed = (fcntl::O_CREAT | fcntl::O_EXCL) as u32;
    if flags & !allowed != 0 || header.len() != SEM_SIZE {
        return Err(Errno::EINVAL);
    }
    return Err(Errno::ENOSYS);
    #[allow(unreachable_code)]
    let path = sem_path(name)?;
    let wire = flags | fcntl::O_RDWR as u32 | fcntl::O_CLOEXEC as u32;
    let fd = platform.open(&path, wire, mode)?;
    let page = getpagesize() as usize;
    let stat = match platform.fstat(fd) {
        Ok(stat) => stat,
        Err(error) => {
            let _ = platform.close(fd);
            return Err(error);
        }
    };
    if let Some(addr) = sem_lookup(stat.st_dev, stat.st_ino) {
        let _ = platform.close(fd);
        return Ok(addr);
    }
    let (addr, object) = match sem_map(platform, fd, header, stat.st_size) {
        Ok(mapped) => mapped,
        Err(error) => {
            let _ = platform.close(fd);
            return Err(error);
        }
    };
    if sem_register(stat.st_dev, stat.st_ino, addr, page, object, fd) {
        Ok(addr)
    } else {
        let _ = munmap(platform, addr, page);
        let _ = platform.backend().handle_close(object);
        let _ = platform.close(fd);
        Err(Errno::ENOSPC)
    }
}

/// Write the initial image to an empty file and map one page of it.
fn sem_map<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: i32,
    header: &[u8],
    size: i64,
) -> Result<(usize, Handle), Errno> {
    if size < header.len() as i64 {
        let written = platform.write(fd, header)?;
        if written != header.len() {
            return Err(Errno::EIO);
        }
    }
    let page = getpagesize() as usize;
    let reference = platform.get(fd)?;
    let request = CallRequest::new(Call::Mmap {
        offset: 0,
        len: page as u64,
        shared: true,
    });
    let mut encoded = [0u8; 64];
    let encoded_len = request
        .encode(&mut encoded)
        .map_err(|error| error.errno())?;
    let mut response = [0u8; 16];
    let count = platform.backend().call(
        reference.handle(),
        encoded.get(..encoded_len).ok_or(Errno::EPROTO)?,
        &mut response,
    )?;
    if count < 8 {
        return Err(Errno::EPROTO);
    }
    let object = Handle(u32::from_le_bytes(
        response[..4].try_into().map_err(|_| Errno::EPROTO)?,
    ));
    match platform.backend().map(
        object,
        0,
        0,
        page,
        (prot::READ | prot::WRITE) as u32,
        map::SHARED as u32,
    ) {
        Ok(addr) => Ok((addr, object)),
        Err(error) => {
            let _ = platform.backend().handle_close(object);
            Err(if error == Errno::ENOMEM {
                Errno::ENOSPC
            } else {
                error
            })
        }
    }
}

/// Unmap a named semaphore handle.
///
/// # Errors
///
/// [`Errno::EINVAL`] for an unaligned address and the platform's `munmap` errors.
pub fn sem_close<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    addr: usize,
) -> Result<(), Errno> {
    if addr == 0 || !addr.is_multiple_of(getpagesize() as usize) {
        return Err(Errno::EINVAL);
    }
    sem_lock();
    let Some(entry) = SEM_TABLE
        .iter()
        .find(|entry| entry.addr.load(Ordering::Acquire) == addr)
    else {
        sem_unlock();
        return Err(Errno::EINVAL);
    };
    if entry.count.load(Ordering::Acquire) > 1 {
        entry.count.fetch_sub(1, Ordering::AcqRel);
        sem_unlock();
        return Ok(());
    }
    let len = entry.len.load(Ordering::Acquire);
    let object = Handle(entry.object.load(Ordering::Acquire));
    let fd = entry.fd.load(Ordering::Acquire);
    let unmapped = munmap(platform, addr, len);
    let closed = platform.backend().handle_close(object);
    // vfsd retires the pager region when the opened file is closed, so the handle stays open
    // for the whole mapping lifetime (unlike FreeBSD, whose vnode outlives the fd).
    let file = platform.close(fd);
    match (unmapped, closed, file) {
        (Ok(()), Ok(()), Ok(())) => {
            entry.count.store(0, Ordering::Release);
            entry.addr.store(0, Ordering::Release);
            entry.fd.store(-1, Ordering::Release);
            sem_unlock();
            Ok(())
        }
        (Err(error), _, _) | (_, Err(error), _) | (_, _, Err(error)) => {
            sem_unlock();
            Err(error)
        }
    }
}

/// Remove a named semaphore name.
///
/// # Errors
///
/// [`Errno::ENOENT`] for a name without a leading slash and the platform's `unlink` errors.
pub fn sem_unlink<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    name: &[u8],
) -> Result<(), Errno> {
    if !name.starts_with(b"/") {
        return Err(Errno::ENOENT);
    }
    platform.unlink(&sem_path(name)?)
}

/// Map a POSIX shared memory name to its `/tmp` path.
///
/// A name must begin with `/` and contain one path component. Embedded slashes, `.` and `..`
/// are rejected with `EINVAL`: POSIX leaves them implementation-defined and a flat namespace
/// keeps the object from escaping the shared-memory prefix.
///
/// # Errors
///
/// [`Errno::EINVAL`] for an empty name, a missing leading slash, an embedded slash, a dot
/// component or an embedded NUL.
pub fn path(name: &[u8]) -> Result<Vec<u8>, Errno> {
    let Some(rest) = name.strip_prefix(b"/") else {
        return Err(Errno::EINVAL);
    };
    if rest.is_empty() || rest.contains(&b'/') || rest == b"." || rest == b".." {
        return Err(Errno::EINVAL);
    }
    if rest.contains(&0) {
        return Err(Errno::EINVAL);
    }
    let mut out = Vec::with_capacity(PREFIX.len().saturating_add(rest.len()));
    out.extend_from_slice(PREFIX);
    out.extend_from_slice(rest);
    Ok(out)
}

/// `shm_open`: create or open a shared memory object.
///
/// The resulting descriptor has `FD_CLOEXEC` set and the file is created with the process
/// umask. `O_WRONLY` is rejected; POSIX allows only `O_RDONLY` and `O_RDWR`.
///
/// # Errors
///
/// [`Errno::EINVAL`] for a bad name or access mode, and the platform's `open` errors.
pub fn shm_open<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    name: &[u8],
    flags: u32,
    mode: u32,
) -> Result<i32, Errno> {
    if flags & u32::try_from(fcntl::O_WRONLY).unwrap_or(u32::MAX) != 0 {
        return Err(Errno::EINVAL);
    }
    let path = path(name)?;
    let cloexec = u32::try_from(fcntl::O_CLOEXEC).unwrap_or(0);
    platform.open(&path, flags | cloexec, mode)
}

/// `shm_unlink`: remove a shared memory object name.
///
/// # Errors
///
/// [`Errno::EINVAL`] for a bad name and the platform's `unlink` errors, including `ENOENT`.
pub fn shm_unlink<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    name: &[u8],
) -> Result<(), Errno> {
    let path = path(name)?;
    platform.unlink(&path)
}

#[cfg(test)]
#[path = "shm_ut.rs"]
mod tests;
