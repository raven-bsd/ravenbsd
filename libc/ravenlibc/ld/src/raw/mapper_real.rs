// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The real `Mapper` over the Raven syscalls.
//!
//! Files are opened through the `file` scheme; a mapped segment is an anonymous fixed mapping
//! filled with `PREAD` (the copy-load path), because a scheme-file handle is not a mappable
//! memory object. The reservation probe and the final fixed mappings are the same
//! `MAP`/`UNMAP`/`PROTECT` sequence spawn uses for a child.

use crate::mapper::{
    FileId, LoaderFile, MapErrKind, MapSource, Mapper, Platform, Prot, request_len,
};
use crate::raw::sys;
use crate::table::RtldTable;

/// `Handle::SELF_PROC` is zero in the Raven ABI.
const SELF: usize = 0;
/// `Handle::NONE` is the anonymous-object marker in `MAP`.
const NONE: usize = u32::MAX as usize;
/// Preferred library region, above the main PIE and interpreter bases so the link-time vaddr
/// subtracted in `map_object` never produces a negative bias.
const LIB_HINT: usize = 0x0000_4000_0000_0000;
/// Protection bits in the `MAP`/`PROTECT` argument.
const PROT_READ: usize = 1;
const PROT_WRITE: usize = 2;
const PROT_EXEC: usize = 4;
/// `map::FIXED` shifted into the map-flags position.
const MAP_FIXED: usize = 1 << 8;
/// `WIRE_OPEN_READ`.
const OPEN_READ: usize = 1;
/// The scheme prefix the kernel routes to the file server.
const FILE_SCHEME: &[u8] = b"file:";
/// Longest path the loader hands to `OPEN`.
const PATH_MAX: usize = 256;
/// `CALL`, mirrored from `raven-abi::syscall::CALL`.
const CALL: usize = 0x67;
/// `HANDLE_CLOSE`, mirrored from `raven-abi::syscall::HANDLE_CLOSE`.
const HANDLE_CLOSE: usize = 0x50;
/// The file protocol version (`raven-proto-fs::VERSION`).
const FILE_PROTO_VERSION: u16 = 1;
/// `OP_FILE_MAP`: ask the file server for a managed pager-backed memory object.
const FILE_OP_FILE_MAP: u16 = 25;
/// Exact 32-byte request: version, op, reserved, offset, length, flags, protection.
const FILE_MAP_REQUEST_LEN: usize = 32;
/// The loader's file mappings are private writable copy-on-write views.
const FILE_MAP_PROT: u32 = 0x3;
/// Page size used by the mapping protocol.
const PAGE: usize = 4096;

/// The real platform.
pub struct RealPlatform;

/// Round a byte count up to a page boundary.
fn page_round_up(value: usize) -> Result<usize, MapErrKind> {
    value
        .checked_add(PAGE - 1)
        .map(|rounded| rounded & !(PAGE - 1))
        .ok_or(MapErrKind::Inval)
}

/// The file-backed pages, the zero tail inside the last file page and the anonymous BSS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FilePieces {
    file_len: usize,
    tail: usize,
    bss: usize,
}

/// Split a segment into pager-backed pages, the `p_filesz` tail and the BSS pages.
fn file_pieces(len: usize, copy: u64) -> Result<FilePieces, MapErrKind> {
    if !len.is_multiple_of(PAGE) {
        return Err(MapErrKind::Inval);
    }
    let copy = usize::try_from(copy).map_err(|_| MapErrKind::Inval)?;
    if copy > len {
        return Err(MapErrKind::Inval);
    }
    let file_len = page_round_up(copy)?.min(len);
    let tail = file_len.checked_sub(copy).ok_or(MapErrKind::Inval)?;
    let bss = len.checked_sub(file_len).ok_or(MapErrKind::Inval)?;
    Ok(FilePieces {
        file_len,
        tail,
        bss,
    })
}

/// Close the transient grant handle on every return path; a successful mapping owns its lease.
struct ObjectGuard(u32);

impl Drop for ObjectGuard {
    fn drop(&mut self) {
        close_handle(self.0);
    }
}

/// Roll back partially installed segment pieces unless the caller commits them.
struct MappingGuard {
    addr: usize,
    len: usize,
    armed: bool,
}

impl MappingGuard {
    fn new(addr: usize, len: usize) -> Self {
        Self {
            addr,
            len,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for MappingGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = unmap_self(self.addr, self.len);
        }
    }
}

fn map_err(errno: isize) -> MapErrKind {
    match -errno {
        2 => MapErrKind::NoEnt,
        13 => MapErrKind::Access,
        17 => MapErrKind::Exists,
        12 => MapErrKind::NoMem,
        22 => MapErrKind::Inval,
        38 => MapErrKind::NoSys,
        _ => MapErrKind::Io,
    }
}

fn prot_bits(prot: Prot) -> usize {
    let mut bits = 0usize;
    if prot.0 & 1 != 0 {
        bits |= PROT_READ;
    }
    if prot.0 & 2 != 0 {
        bits |= PROT_WRITE;
    }
    if prot.0 & 4 != 0 {
        bits |= PROT_EXEC;
    }
    bits
}

fn close_handle(handle: u32) {
    // SAFETY: HANDLE_CLOSE takes the handle value; the result is intentionally ignored.
    let _ = unsafe { sys::syscall1(HANDLE_CLOSE, handle as usize) };
}

/// Encode the exact `OP_FILE_MAP` request (version 1, private writable window).
fn encode_mmap_request(offset: u64, len: usize) -> Result<[u8; FILE_MAP_REQUEST_LEN], MapErrKind> {
    let mut request = [0u8; FILE_MAP_REQUEST_LEN];
    request
        .get_mut(..2)
        .ok_or(MapErrKind::Inval)?
        .copy_from_slice(&FILE_PROTO_VERSION.to_le_bytes());
    request
        .get_mut(2..4)
        .ok_or(MapErrKind::Inval)?
        .copy_from_slice(&FILE_OP_FILE_MAP.to_le_bytes());
    request
        .get_mut(4..8)
        .ok_or(MapErrKind::Inval)?
        .copy_from_slice(&0u32.to_le_bytes());
    request
        .get_mut(8..16)
        .ok_or(MapErrKind::Inval)?
        .copy_from_slice(&offset.to_le_bytes());
    let length = u64::try_from(len).map_err(|_| MapErrKind::Inval)?;
    request
        .get_mut(16..24)
        .ok_or(MapErrKind::Inval)?
        .copy_from_slice(&length.to_le_bytes());
    request
        .get_mut(24..28)
        .ok_or(MapErrKind::Inval)?
        .copy_from_slice(&0u32.to_le_bytes());
    request
        .get_mut(28..32)
        .ok_or(MapErrKind::Inval)?
        .copy_from_slice(&FILE_MAP_PROT.to_le_bytes());
    Ok(request)
}

/// Ask the file server for a pager-backed object covering `len` bytes at `offset`.
///
/// This is the `OP_FILE_MAP` call from `raven-proto-fs`; the reply attaches the memory object as
/// a handle in the first four response bytes (the same wire shape the libc `mmap` glue uses).
fn file_object(file: u32, offset: u64, len: usize) -> Result<u32, MapErrKind> {
    let request = encode_mmap_request(offset, len)?;
    let mut response = [0u8; 8];
    // SAFETY: CALL reads the request buffer and writes at most the response length; the kernel
    // validates the handle and both user ranges.
    let result = unsafe {
        sys::syscall6(
            CALL,
            file as usize,
            request.as_ptr() as usize,
            FILE_MAP_REQUEST_LEN,
            response.as_mut_ptr() as usize,
            response.len(),
            0,
        )
    };
    if result < 0 {
        return Err(map_err(result));
    }
    let count = usize::try_from(result).map_err(|_| MapErrKind::Inval)?;
    if count < 8 {
        return Err(MapErrKind::Inval);
    }
    let bytes: [u8; 4] = response
        .get(..4)
        .ok_or(MapErrKind::Inval)?
        .try_into()
        .map_err(|_| MapErrKind::Inval)?;
    Ok(u32::from_le_bytes(bytes))
}

fn map_self(memobj: usize, offset: usize, addr: usize, len: usize, flags: usize) -> isize {
    // SAFETY: MAP takes scalar arguments; the kernel validates the handles and the range.
    unsafe { sys::syscall6(sys::MAP, SELF, memobj, offset, addr, len, flags) }
}

fn unmap_self(addr: usize, len: usize) -> isize {
    // SAFETY: UNMAP takes the process handle, the range and the length.
    unsafe { sys::syscall3(sys::UNMAP, SELF, addr, len) }
}

fn protect_self(addr: usize, len: usize, prot: usize) -> isize {
    // SAFETY: PROTECT takes the process handle, the range and the protection word.
    unsafe { sys::syscall4(sys::PROTECT, SELF, addr, len, prot) }
}

/// Read exactly `len` bytes at `offset` into `destination`; a short file is not an error.
fn read_into(handle: u32, offset: u64, destination: usize, len: usize) -> Result<(), MapErrKind> {
    let offset = usize::try_from(offset).map_err(|_| MapErrKind::Inval)?;
    let mut done = 0usize;
    while done < len {
        let address = destination.checked_add(done).ok_or(MapErrKind::Inval)?;
        let remaining = len.saturating_sub(done);
        let request = request_len(remaining);
        // SAFETY: PREAD writes `request` bytes into the caller's writable mapping.
        let result =
            unsafe { sys::syscall4(sys::PREAD, handle as usize, address, request, offset + done) };
        if result < 0 {
            return Err(map_err(result));
        }
        let count = usize::try_from(result).map_err(|_| MapErrKind::Inval)?;
        if count == 0 {
            break;
        }
        done = done.saturating_add(count);
    }
    Ok(())
}

impl Mapper for RealPlatform {
    fn open(&mut self, path: &[u8]) -> Result<LoaderFile, MapErrKind> {
        if path.len() > PATH_MAX {
            return Err(MapErrKind::Inval);
        }
        let mut buffer = [0u8; PATH_MAX + FILE_SCHEME.len()];
        let prefix = path.starts_with(FILE_SCHEME);
        let start = if prefix { 0 } else { FILE_SCHEME.len() };
        if !prefix {
            if let Some(slot) = buffer.get_mut(..FILE_SCHEME.len()) {
                slot.copy_from_slice(FILE_SCHEME);
            }
        }
        let end = start.checked_add(path.len()).ok_or(MapErrKind::Inval)?;
        if let (Some(destination), Some(source)) = (buffer.get_mut(start..end), Some(path)) {
            destination.copy_from_slice(source);
        } else {
            return Err(MapErrKind::Inval);
        }
        // `OPEN` takes `(path, len, flags, mode)`; the loader only opens existing read-only
        // files, so the creation mode is zero. The fourth argument is part of the wire
        // contract (S731) and must be passed even when it is unused: a caller that leaves the
        // register undefined is rejected with `EINVAL` on aarch64.
        // SAFETY: OPEN reads the path bytes and takes the flag and mode words.
        let result =
            unsafe { sys::syscall4(sys::OPEN, buffer.as_ptr() as usize, end, OPEN_READ, 0) };
        if result < 0 {
            return Err(map_err(result));
        }
        let handle = u32::try_from(result).map_err(|_| MapErrKind::Inval)?;
        Ok(LoaderFile {
            handle,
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
        // SAFETY: PREAD writes at most `buf.len()` bytes into the valid destination slice.
        let result = unsafe {
            sys::syscall4(
                sys::PREAD,
                file.handle as usize,
                buf.as_mut_ptr() as usize,
                buf.len(),
                offset,
            )
        };
        if result < 0 {
            return Err(map_err(result));
        }
        usize::try_from(result).map_err(|_| MapErrKind::Inval)
    }

    fn close(&mut self, file: LoaderFile) {
        // SAFETY: CLOSE takes the handle; the result is intentionally ignored.
        let _ = unsafe { sys::syscall1(sys::CLOSE, file.handle as usize) };
    }

    fn reserve(&mut self, len: u64) -> Result<u64, MapErrKind> {
        let len = usize::try_from(len).map_err(|_| MapErrKind::Inval)?;
        if len == 0 {
            return Err(MapErrKind::Inval);
        }
        let result = map_self(NONE, 0, LIB_HINT, len, PROT_READ);
        if result < 0 {
            return Err(map_err(result));
        }
        u64::try_from(result).map_err(|_| MapErrKind::Inval)
    }

    fn release(&mut self, base: u64, len: u64) -> Result<(), MapErrKind> {
        let base = usize::try_from(base).map_err(|_| MapErrKind::Inval)?;
        let len = usize::try_from(len).map_err(|_| MapErrKind::Inval)?;
        let result = unmap_self(base, len);
        if result < 0 {
            Err(map_err(result))
        } else {
            Ok(())
        }
    }

    fn map_fixed(
        &mut self,
        addr: u64,
        len: u64,
        prot: Prot,
        src: MapSource,
    ) -> Result<(), MapErrKind> {
        if prot.is_wx() {
            return Err(MapErrKind::Inval);
        }
        let addr = usize::try_from(addr).map_err(|_| MapErrKind::Inval)?;
        let len = usize::try_from(len).map_err(|_| MapErrKind::Inval)?;
        match src {
            MapSource::Anonymous => {
                let result = map_self(NONE, 0, addr, len, prot_bits(prot) | MAP_FIXED);
                if result < 0 {
                    return Err(map_err(result));
                }
                Ok(())
            }
            MapSource::File { file, offset } => {
                if prot_bits(prot) & PROT_EXEC != 0 {
                    self.map_copy(file, offset, addr, len, len as u64, prot)
                } else {
                    match self.map_file(file, offset, addr, len, len as u64, prot) {
                        Ok(()) => Ok(()),
                        Err(MapErrKind::NoSys) => {
                            sys::debug_write(b"ld-map: copy-fallback\n");
                            self.map_copy(file, offset, addr, len, len as u64, prot)
                        }
                        Err(error) => Err(error),
                    }
                }
            }
            MapSource::CopyOfFile {
                file,
                offset,
                len: copy,
            } => {
                // The file server attaches a pager object with READ|WRITE|MAP; executable
                // content needs the separate EXEC right and stays on the copy-load path.
                if prot_bits(prot) & PROT_EXEC != 0 || copy == 0 {
                    self.map_copy(file, offset, addr, len, copy, prot)
                } else {
                    match self.map_file(file, offset, addr, len, copy, prot) {
                        Ok(()) => Ok(()),
                        Err(MapErrKind::NoSys) => {
                            sys::debug_write(b"ld-map: copy-fallback\n");
                            self.map_copy(file, offset, addr, len, copy, prot)
                        }
                        Err(error) => Err(error),
                    }
                }
            }
        }
    }

    fn protect(&mut self, addr: u64, len: u64, prot: Prot) -> Result<(), MapErrKind> {
        let addr = usize::try_from(addr).map_err(|_| MapErrKind::Inval)?;
        let len = usize::try_from(len).map_err(|_| MapErrKind::Inval)?;
        let result = protect_self(addr, len, prot_bits(prot));
        if result < 0 {
            Err(map_err(result))
        } else {
            Ok(())
        }
    }
}

impl RealPlatform {
    /// Map `copy` file bytes privately through the file server's pager object.
    ///
    /// This is FreeBSD `map_object.c`'s `mmap(MAP_PRIVATE)` segment overlay: the file page is
    /// shared until a write needs a private copy. The file server's attached object carries no
    /// `EXEC` right, so executable segments never take this path. Only `round_up(copy)` bytes are
    /// file-backed; the tail past the exact `p_filesz` is cleared through the private
    /// copy-on-write page, and the remaining BSS is anonymous. The mapping is demand-only; the
    /// kernel grant lease owns the backing after the source descriptor closes.
    fn map_file(
        &mut self,
        file: u32,
        offset: u64,
        addr: usize,
        len: usize,
        copy: u64,
        prot: Prot,
    ) -> Result<(), MapErrKind> {
        let pieces = file_pieces(len, copy)?;
        addr.checked_add(len).ok_or(MapErrKind::Inval)?;
        let writable = (prot_bits(prot) & !PROT_EXEC) | PROT_WRITE;
        let object_offset = usize::try_from(offset).map_err(|_| MapErrKind::Inval)?;
        if pieces.file_len == 0 {
            let result = map_self(NONE, 0, addr, len, prot_bits(prot) | MAP_FIXED);
            return if result < 0 {
                Err(map_err(result))
            } else {
                Ok(())
            };
        }
        let object = ObjectGuard(file_object(file, offset, pieces.file_len)?);
        let result = map_self(
            object.0 as usize,
            object_offset,
            addr,
            pieces.file_len,
            writable | MAP_FIXED,
        );
        if result < 0 {
            return Err(map_err(result));
        }
        let mut mapping = MappingGuard::new(addr, pieces.file_len);
        if pieces.tail != 0 {
            let start = addr
                .checked_add(pieces.file_len - pieces.tail)
                .ok_or(MapErrKind::Inval)?;
            // SAFETY: the range is the writable part of the just-mapped private object; the
            // kernel gives this process a private copy of the pager page on the first write.
            unsafe {
                core::ptr::write_bytes(start as *mut u8, 0, pieces.tail);
            }
        }
        if pieces.bss != 0 {
            let start = addr.checked_add(pieces.file_len).ok_or(MapErrKind::Inval)?;
            let result = map_self(NONE, 0, start, pieces.bss, prot_bits(prot) | MAP_FIXED);
            if result < 0 {
                return Err(map_err(result));
            }
            mapping.len = len;
        }
        if prot_bits(prot) != writable {
            let result = protect_self(addr, len, prot_bits(prot));
            if result < 0 {
                return Err(map_err(result));
            }
        }
        mapping.disarm();
        Ok(())
    }

    fn map_copy(
        &mut self,
        file: u32,
        offset: u64,
        addr: usize,
        len: usize,
        copy: u64,
        prot: Prot,
    ) -> Result<(), MapErrKind> {
        // The copy needs a writable mapping even for RX text; the kernel rejects W|X, so drop
        // EXEC for the copy and apply the final `PROTECT` afterwards.
        let writable = (prot_bits(prot) & !PROT_EXEC) | PROT_WRITE;
        let result = map_self(NONE, 0, addr, len, writable | MAP_FIXED);
        if result < 0 {
            return Err(map_err(result));
        }
        let copy = usize::try_from(copy).map_err(|_| MapErrKind::Inval)?;
        if let Err(error) = read_into(file, offset, addr, copy.min(len)) {
            let _ = unmap_self(addr, len);
            return Err(error);
        }
        if prot_bits(prot) != writable {
            let result = protect_self(addr, len, prot_bits(prot));
            if result < 0 {
                let _ = unmap_self(addr, len);
                return Err(map_err(result));
            }
        }
        Ok(())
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
        // SAFETY: the symbol lookup returned the ABI of `__raven_tls_set_get_addr`, which
        // takes the loader's resolver address and stores it for the process lifetime.
        let install: extern "C" fn(usize) = unsafe { core::mem::transmute(address) };
        install(resolver);
        true
    }

    fn call_function(&mut self, address: usize) -> bool {
        if address == 0 {
            return false;
        }
        // SAFETY: the caller passes a relocated destructor or constructor from a validated
        // object; the C ABI entry takes no arguments.
        let function: extern "C" fn() = unsafe { core::mem::transmute(address) };
        function();
        true
    }
}

/// The file identity is not available until PG-36; keep the type used.
#[must_use]
pub fn empty_file_id() -> FileId {
    FileId::default()
}

#[cfg(test)]
#[path = "mapper_real_ut.rs"]
mod tests;
