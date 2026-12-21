// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Private, reservation-backed ELF overlays. MAP obtains the exact grant
//! through the kernel's typed OP_FILE_MAP path; no grant handles escape to ld.

use crate::mapper::{FileId, LoaderFile, MapErrKind, MapSource, Mapper, Platform, Prot};
use crate::raw::sys;
use crate::table::RtldTable;

const SELF: usize = 0;
const NONE: usize = u32::MAX as usize;
// Mirrors raven_abi::types::map::{FIXED, REPLACE, ELF_WINDOW} << SHIFT.
const OVERLAY: usize = (1 | 4) << 8;
const ELF_WINDOW: usize = 64 << 8;
const OPEN_READ: usize = 1;
const FILE_SCHEME: &[u8] = b"file:";
const PATH_MAX: usize = 256;
const PAGE: usize = 4096;

/// The real platform.
pub struct RealPlatform;

fn checked(result: isize) -> Result<usize, MapErrKind> {
    match result {
        -2 => Err(MapErrKind::NoEnt),
        -1 | -13 => Err(MapErrKind::Access),
        -17 => Err(MapErrKind::Exists),
        -12 => Err(MapErrKind::NoMem),
        -22 => Err(MapErrKind::Inval),
        -38 => Err(MapErrKind::NoSys),
        n => usize::try_from(n).map_err(|_| MapErrKind::Io),
    }
}

fn map_self(
    file: usize,
    offset: usize,
    addr: usize,
    len: usize,
    flags: usize,
) -> Result<usize, MapErrKind> {
    // SAFETY: MAP takes scalar arguments and validates the handle and range.
    checked(unsafe { sys::syscall6(sys::MAP, SELF, file, offset, addr, len, flags) })
}

fn overlay(
    file: usize,
    offset: usize,
    addr: usize,
    len: usize,
    flags: usize,
) -> Result<(), MapErrKind> {
    if map_self(file, offset, addr, len, OVERLAY | flags)? != addr {
        return Err(MapErrKind::Io);
    }
    Ok(())
}

impl Mapper for RealPlatform {
    fn with_text_hold<T, E: From<MapErrKind>>(
        file: &LoaderFile,
        work: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        let hold = map_self(
            file.handle as usize,
            0,
            0,
            PAGE,
            ELF_WINDOW | usize::from(Prot::READ.0),
        )?;
        let result = work();
        // The mapped object has already been published on success. Never
        // report a second failure after publication, just as for CLOSE.
        let _ = Self.release(hold as u64, PAGE as u64);
        result
    }

    fn open(&mut self, path: &[u8]) -> Result<LoaderFile, MapErrKind> {
        if path.len() > PATH_MAX {
            return Err(MapErrKind::Inval);
        }
        let mut buffer = [0u8; PATH_MAX + FILE_SCHEME.len()];
        let start = if path.starts_with(FILE_SCHEME) {
            0
        } else {
            FILE_SCHEME.len()
        };
        let end = start + path.len();
        buffer[..FILE_SCHEME.len()].copy_from_slice(FILE_SCHEME);
        buffer[start..end].copy_from_slice(path);
        // SAFETY: OPEN reads `end` live bytes with read-only flags and mode zero.
        let handle = checked(unsafe {
            sys::syscall4(sys::OPEN, buffer.as_ptr() as usize, end, OPEN_READ, 0)
        })?;
        Ok(LoaderFile {
            handle: u32::try_from(handle).map_err(|_| MapErrKind::Inval)?,
            id: FileId::default(),
        })
    }

    fn read(
        &mut self,
        file: &LoaderFile,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, MapErrKind> {
        let offset = usize::try_from(offset).map_err(|_| MapErrKind::Inval)?;
        // SAFETY: PREAD writes at most `buf.len()` bytes into the destination.
        let count = checked(unsafe {
            sys::syscall4(
                sys::PREAD,
                file.handle as usize,
                buf.as_mut_ptr() as usize,
                buf.len(),
                offset,
            )
        })?;
        if count > buf.len() {
            return Err(MapErrKind::Io);
        }
        Ok(count)
    }

    fn close(&mut self, file: LoaderFile) {
        // SAFETY: CLOSE takes a scalar file handle.
        let _ = unsafe { sys::syscall1(sys::CLOSE, file.handle as usize) };
    }

    fn reserve(&mut self, len: u64) -> Result<u64, MapErrKind> {
        let len = usize::try_from(len).map_err(|_| MapErrKind::Inval)?;
        if len == 0 || !len.is_multiple_of(PAGE) {
            return Err(MapErrKind::Inval);
        }
        map_self(NONE, 0, 0, len, 0).map(|base| base as u64)
    }

    fn release(&mut self, base: u64, len: u64) -> Result<(), MapErrKind> {
        let base = usize::try_from(base).map_err(|_| MapErrKind::Inval)?;
        let len = usize::try_from(len).map_err(|_| MapErrKind::Inval)?;
        // SAFETY: UNMAP validates the range against the caller's address space.
        checked(unsafe { sys::syscall3(sys::UNMAP, SELF, base, len) }).map(|_| ())
    }

    fn map_fixed(
        &mut self,
        addr: u64,
        len: u64,
        prot: Prot,
        src: MapSource,
    ) -> Result<(), MapErrKind> {
        if prot.is_wx()
            || prot.0 & !7 != 0
            || len == 0
            || !(addr | len).is_multiple_of(PAGE as u64)
            || addr.checked_add(len).is_none()
        {
            return Err(MapErrKind::Inval);
        }
        let bits = usize::from(prot.0);
        let addr = usize::try_from(addr).map_err(|_| MapErrKind::Inval)?;
        let (file, offset, copy) = match src {
            MapSource::Anonymous => return overlay(NONE, 0, addr, len as usize, bits),
            MapSource::File { file, offset } => (file, offset, len),
            MapSource::CopyOfFile { file, offset, len } => (file, offset, len),
        };
        if copy > len || !offset.is_multiple_of(PAGE as u64) || offset.checked_add(copy).is_none() {
            return Err(MapErrKind::Inval);
        }
        let offset = usize::try_from(offset).map_err(|_| MapErrKind::Inval)?;
        let copy = usize::try_from(copy).map_err(|_| MapErrKind::Inval)?;
        let full = copy & !(PAGE - 1);
        let end = copy
            .checked_next_multiple_of(PAGE)
            .ok_or(MapErrKind::Inval)?;
        offset.checked_add(end).ok_or(MapErrKind::Inval)?;
        // map_object owns the entire reservation, including all partially
        // installed pieces. Its one rollback also releases untouched gaps.
        if full != 0 {
            overlay(file as usize, offset, addr, full, bits | ELF_WINDOW)?;
        }
        if end != full {
            // The low twelve offset bits specify the exact prefix. The kernel
            // builds a zero-padded page before publishing the final protection.
            overlay(
                file as usize,
                offset + copy,
                addr + full,
                PAGE,
                bits | ELF_WINDOW,
            )?;
        }
        if end < len as usize {
            overlay(NONE, 0, addr + end, len as usize - end, bits)?;
        }
        Ok(())
    }

    fn protect(&mut self, addr: u64, len: u64, prot: Prot) -> Result<(), MapErrKind> {
        let addr = usize::try_from(addr).map_err(|_| MapErrKind::Inval)?;
        let len = usize::try_from(len).map_err(|_| MapErrKind::Inval)?;
        // SAFETY: PROTECT validates the range and the object's protection ceiling.
        checked(unsafe { sys::syscall4(sys::PROTECT, SELF, addr, len, usize::from(prot.0)) })
            .map(|_| ())
    }
}

impl Platform for RealPlatform {
    fn debug_write(&mut self, bytes: &[u8]) {
        sys::debug_write(bytes);
    }

    fn exit(&mut self, code: i32) -> ! {
        sys::exit(code)
    }

    fn install_rtld_table(&mut self, address: usize, table: *const RtldTable) -> bool {
        if address == 0 || table.is_null() {
            return false;
        }
        // SAFETY: the symbol lookup returned the ABI of `__rl_dl_install`, which takes one
        // pointer to the loader-owned table and stores it for the process lifetime.
        let install: extern "C" fn(*const RtldTable) = unsafe { core::mem::transmute(address) };
        install(table);
        true
    }

    fn install_tls_resolver(&mut self, address: usize, resolver: usize) -> bool {
        if address == 0 {
            return false;
        }
        // SAFETY: the symbol lookup returned the resolver installer with this C ABI.
        let install: extern "C" fn(usize) = unsafe { core::mem::transmute(address) };
        install(resolver);
        true
    }

    fn call_function(&mut self, address: usize) -> bool {
        if address == 0 {
            return false;
        }
        // SAFETY: the caller passes a relocated constructor or destructor from a validated object.
        let function: extern "C" fn() = unsafe { core::mem::transmute(address) };
        function();
        true
    }
}

#[cfg(test)]
#[path = "mapper_real_ut.rs"]
mod tests;
