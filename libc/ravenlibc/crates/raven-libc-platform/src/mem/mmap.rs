// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `mmap` glue over `MAP`, `UNMAP`, `PROTECT`, `MEMOBJ_CREATE` and the file `OP_MMAP`.
//!
//! Anonymous private mappings pass `Handle::NONE`; anonymous shared mappings create a memory
//! object first; a file mapping asks the owning VFS server for a pager-backed `MemObject` and
//! maps the attached handle. The backing is admitted before `MAP_FIXED` touches the target
//! range, and the temporary handle is closed after the mapping commits. Public lengths are
//! rounded to whole pages. The kernel's `REPLACE` flag is the anonymous `PROT_NONE` reservation
//! contract (CR-24), so a general fixed replacement is the validated unmap followed by the one
//! `FIXED` map commit rather than a second atomic flag. `mlock*` has no page-wiring backend and
//! reports `ENOTSUP` instead of a false success.

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, map, prot};
/// Page size from `raven-abi` (4096 on all three architectures).
pub const PAGE_SIZE: usize = raven_abi::PAGE_SIZE;
use raven_libc_abi::fcntl;
use raven_libc_abi::mman;

use crate::backend::{PendingCall, SysBackend};
use crate::lock::Lock;
use crate::platform::Platform;

/// `getpagesize`.
pub const fn getpagesize() -> i32 {
    PAGE_SIZE as i32
}

fn validate(len: usize, offset: i64, protection: i32, flags: i32) -> Result<(), Errno> {
    if len == 0 {
        return Err(Errno::EINVAL);
    }
    if len >= isize::MAX as usize {
        return Err(Errno::ENOMEM);
    }
    if offset < 0 || !(offset as u64).is_multiple_of(PAGE_SIZE as u64) {
        return Err(Errno::EINVAL);
    }
    if protection & !(prot::READ | prot::WRITE | prot::EXEC) as i32 != 0 {
        return Err(Errno::EINVAL);
    }
    if protection & prot::WRITE as i32 != 0 && protection & prot::EXEC as i32 != 0 {
        // W^X: the kernel rejects the combination (A-sys-19).
        return Err(Errno::EACCES);
    }
    // NetBSD `uvm_mmap.c`: only `MAP_SHARED|MAP_PRIVATE` together is EINVAL; a mapping
    // without either type is private.
    if flags & mman::MAP_SHARED != 0 && flags & mman::MAP_PRIVATE != 0 {
        return Err(Errno::EINVAL);
    }
    Ok(())
}

/// Round a public byte length up to the page range the kernel commits.
fn page_len(len: usize) -> Result<usize, Errno> {
    len.checked_add(PAGE_SIZE - 1)
        .map(|value| value & !(PAGE_SIZE - 1))
        .ok_or(Errno::ENOMEM)
}

/// `mmap`.
pub fn mmap<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    addr: usize,
    len: usize,
    protection: i32,
    flags: i32,
    fd: i32,
    offset: i64,
) -> Result<usize, Errno> {
    validate(len, offset, protection, flags)?;
    if flags & mman::MAP_FIXED != 0 && addr != 0 && !addr.is_multiple_of(PAGE_SIZE) {
        return Err(Errno::EINVAL);
    }
    let anonymous = flags & mman::MAP_ANONYMOUS != 0;
    // NetBSD uvm_mmap.c:414: an anonymous mapping always has fd == -1.
    if anonymous && fd != -1 {
        return Err(Errno::EINVAL);
    }
    if !anonymous && fd < 0 {
        return Err(Errno::EBADF);
    }
    let prot_bits = protection as u32;
    let shared = flags & mman::MAP_SHARED != 0;
    let map_bits = if shared { map::SHARED as u32 } else { 0 };
    let len = page_len(len)?;
    let fixed = if flags & mman::MAP_FIXED != 0 {
        map::FIXED as u32
    } else {
        0
    };

    // Admit the backing before a fixed replacement touches the old range. A bad descriptor,
    // a refused pager request or an exhausted memory object must leave the previous mapping
    // readable; only `None` means the kernel's `Handle::NONE` anonymous backing.
    let temporary = if anonymous {
        if shared {
            Some(platform.backend().memobj_create(len, 0)?)
        } else {
            None
        }
    } else {
        let reference = platform.get(fd)?;
        // FreeBSD `sys/kern/vfs_vnops.c::vn_mmap`: a shared writable mapping is dictated by the
        // backing open's `FWRITE`; a private writable view is copy-on-write and needs no write
        // access on the descriptor. Admit the shared case here, before the pager request.
        if shared
            && protection & prot::WRITE as i32 != 0
            && reference.status() & fcntl::O_ACCMODE as u32 == fcntl::O_RDONLY as u32
        {
            return Err(Errno::EACCES);
        }
        // The managed lane uses the exact 32-byte OP_FILE_MAP request with the requested
        // initial protection, so the provider can reject executable and over-ceiling maps
        // before it creates a backing or lease.
        let request =
            raven_proto_fs::FileMapRequest::new(offset as u64, len as u64, shared, prot_bits);
        let mut encoded = [0u8; raven_proto_fs::FILE_MAP_LEN];
        request
            .encode(&mut encoded)
            .map_err(|error| error.errno())?;
        let mut response = [0u8; 16];
        let count = platform
            .backend()
            .call(reference.handle(), &encoded, &mut response)?;
        if count < 8 {
            return Err(Errno::EPROTO);
        }
        Some(Handle(u32::from_le_bytes(
            response[..4].try_into().map_err(|_| Errno::EPROTO)?,
        )))
    };
    let object = temporary.unwrap_or(Handle::NONE);

    if fixed != 0 && addr != 0 && (anonymous || shared) {
        // CR-24 keeps `map::REPLACE` for anonymous PROT_NONE reservations. A general fixed
        // replacement of a file mapping is one `FILE_REPLACE` map (VF-16); only the remaining
        // anchored shapes use the legacy unmap-then-map sequence.
        let _ = platform.backend().unmap(addr, len);
    }
    let file_replace = fixed != 0 && addr != 0 && !anonymous && !shared;
    let commit = map_bits
        | fixed
        | if file_replace {
            map::FILE_REPLACE as u32
        } else {
            0
        };
    // The pager object is indexed by absolute file page: a nonzero file offset maps the same
    // object page that another window of the same file faults.
    let object_offset = usize::try_from(offset).map_err(|_| Errno::EINVAL)?;
    let mapped = platform
        .backend()
        .map(object, object_offset, addr, len, prot_bits, commit);
    if let Some(handle) = temporary {
        let _ = platform.backend().handle_close(handle);
    }
    mapped
}

/// `munmap`.
pub fn munmap<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    addr: usize,
    len: usize,
) -> Result<(), Errno> {
    if len == 0 {
        return Err(Errno::EINVAL);
    }
    platform.backend().unmap(addr, page_len(len)?)
}

/// `mprotect`.
pub fn mprotect<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    addr: usize,
    len: usize,
    protection: i32,
) -> Result<(), Errno> {
    if len == 0 || !addr.is_multiple_of(PAGE_SIZE) {
        return Err(Errno::EINVAL);
    }
    if protection & !(prot::READ | prot::WRITE | prot::EXEC) as i32 != 0 {
        return Err(Errno::EINVAL);
    }
    if protection & prot::WRITE as i32 != 0 && protection & prot::EXEC as i32 != 0 {
        return Err(Errno::EACCES);
    }
    platform
        .backend()
        .protect(addr, page_len(len)?, protection as u32)
}

/// `msync`.
pub fn msync<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    addr: usize,
    len: usize,
    flags: i32,
) -> Result<(), Errno> {
    if len == 0 || !addr.is_multiple_of(PAGE_SIZE) {
        return Err(Errno::EINVAL);
    }
    // FreeBSD MS_SYNC is zero; the explicit bits are ASYNC and INVALIDATE.
    let allowed = mman::MS_ASYNC | mman::MS_INVALIDATE;
    if flags & !allowed != 0 {
        return Err(Errno::EINVAL);
    }
    let len = len.checked_add(PAGE_SIZE - 1).ok_or(Errno::ENOMEM)? & !(PAGE_SIZE - 1);
    platform.backend().msync(addr, len, flags as u32)
}

/// `madvise`: documented advice is a success; `DONTNEED`/`FREE` need PG-15.
pub fn madvise<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    addr: usize,
    len: usize,
    advice: i32,
) -> Result<(), Errno> {
    if len == 0 || !addr.is_multiple_of(PAGE_SIZE) {
        return Err(Errno::EINVAL);
    }
    match advice {
        mman::MADV_DONTNEED | mman::MADV_FREE => {
            let _ = platform.backend().pending(PendingCall::Madvise)?;
            Ok(())
        }
        mman::MADV_NORMAL
        | mman::MADV_RANDOM
        | mman::MADV_SEQUENTIAL
        | mman::MADV_WILLNEED
        | mman::MADV_DONTFORK
        | mman::MADV_DOFORK
        | mman::MADV_MERGEABLE
        | mman::MADV_UNMERGEABLE
        | mman::MADV_HUGEPAGE
        | mman::MADV_NOHUGEPAGE
        | mman::MADV_DONTDUMP
        | mman::MADV_DODUMP
        | mman::MADV_WIPEONFORK
        | mman::MADV_KEEPONFORK
        | mman::MADV_COLD
        | mman::MADV_PAGEOUT => Ok(()),
        _ => Err(Errno::EINVAL),
    }
}

/// `mlock`: the kernel has no page-wiring backend, so the request fails rather than claiming
/// residency it cannot provide.
pub fn mlock<B: SysBackend, L: Lock>(
    _platform: &Platform<B, L>,
    addr: usize,
    len: usize,
) -> Result<(), Errno> {
    if len == 0 || !addr.is_multiple_of(PAGE_SIZE) {
        return Err(Errno::EINVAL);
    }
    Err(Errno::ENOTSUP)
}

/// `munlock`: nothing can be wired, so unlocking is unsupported as well.
pub fn munlock<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    addr: usize,
    len: usize,
) -> Result<(), Errno> {
    mlock(platform, addr, len)
}

/// `mlockall`: `MCL_CURRENT`/`MCL_FUTURE` cannot be honoured without page wiring.
pub fn mlockall<B: SysBackend, L: Lock>(
    _platform: &Platform<B, L>,
    _flags: i32,
) -> Result<(), Errno> {
    Err(Errno::ENOTSUP)
}

/// `munlockall`: unsupported because no lock was ever established.
pub fn munlockall<B: SysBackend, L: Lock>(_platform: &Platform<B, L>) -> Result<(), Errno> {
    Err(Errno::ENOTSUP)
}

/// `brk`/`sbrk`: class B, `ENOSYS`; malloc uses `MAP`.
pub fn brk<B: SysBackend, L: Lock>(
    _platform: &Platform<B, L>,
    _addr: usize,
) -> Result<usize, Errno> {
    Err(Errno::ENOSYS)
}

/// `mremap`: the safe shrink/unchanged cases of NetBSD `uvm_mremap`.
///
/// An unchanged range is returned as-is. A shrunken range is returned after the
/// tail is unmapped. Growth and move need the VMA's memory object, which this
/// interface does not expose; they return the contract-permitted `ENOMEM` and
/// never replace the mapping with a private copy.
pub fn mremap<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    old_address: usize,
    old_size: usize,
    new_size: usize,
    flags: i32,
) -> Result<usize, Errno> {
    let known = mman::MREMAP_MAYMOVE | mman::MREMAP_FIXED | mman::MREMAP_DONTUNMAP;
    if flags & !known != 0 {
        return Err(Errno::EINVAL);
    }
    if flags & mman::MREMAP_DONTUNMAP != 0 {
        return Err(Errno::EINVAL);
    }
    let fixed = flags & mman::MREMAP_FIXED != 0;
    let maymove = flags & mman::MREMAP_MAYMOVE != 0;
    if fixed && !maymove {
        return Err(Errno::EINVAL);
    }
    if old_address == 0 || !old_address.is_multiple_of(PAGE_SIZE) {
        return Err(Errno::EINVAL);
    }
    if old_size == 0 || new_size == 0 {
        return Err(Errno::EINVAL);
    }
    if new_size >= isize::MAX as usize {
        return Err(Errno::ENOMEM);
    }
    let old_len = old_size
        .checked_add(PAGE_SIZE - 1)
        .map(|value| value & !(PAGE_SIZE - 1))
        .ok_or(Errno::ENOMEM)?;
    let new_len = new_size
        .checked_add(PAGE_SIZE - 1)
        .map(|value| value & !(PAGE_SIZE - 1))
        .ok_or(Errno::ENOMEM)?;
    if !fixed && new_size <= old_size {
        if new_len < old_len {
            let tail = old_address.checked_add(new_len).ok_or(Errno::ENOMEM)?;
            let removed = old_len.checked_sub(new_len).ok_or(Errno::EINVAL)?;
            platform.backend().unmap(tail, removed)?;
        }
        return Ok(old_address);
    }
    Err(Errno::ENOMEM)
}

#[cfg(test)]
#[path = "mmap_ut.rs"]
mod tests;
