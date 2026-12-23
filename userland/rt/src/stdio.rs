// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Process standard output and error over inherited descriptors.
//!
//! The spawner transfers the caller's descriptors into the child and publishes the
//! `fd -> handle` mapping in the `RFDM` auxiliary-vector block. Normal `print!` and `eprint!`
//! write to descriptors 1 and 2; they never bypass the caller's shell session.
//!
//! Early boot programs launched without an `RFDM` block keep their traditional diagnostic
//! console output. A malformed block or an explicitly closed descriptor fails closed instead
//! of falling back to the console. Services that intentionally log to the debug console use the
//! `console_print!` family declared in [`crate::print`].

use raven_abi::errno::Errno;
use raven_abi::types::Handle;

use crate::args;
use crate::event::{EventQueue, EvqEvent, READABLE, SIGNALED, WRITABLE};
use crate::spawn_attrs::{AT_RAVEN_FDMAP, AT_RAVEN_FDMAP_N};

/// Standard input descriptor number.
pub const STDIN_FD: i32 = 0;
/// Standard output descriptor number.
pub const STDOUT_FD: i32 = 1;
/// Standard error descriptor number.
pub const STDERR_FD: i32 = 2;

/// Environment variable that mirrors standard output/error to the debug console.
pub const CONSOLE_MIRROR_ENV: &str = "RAVEN_CONSOLE_MIRROR";

/// Wire kind byte for a terminal descriptor in the inherited `RFDM` table.
const KIND_TTY: u8 = 2;

/// `RFDM` magic.
const FDMAP_MAGIC: [u8; 4] = *b"RFDM";
/// Fixed `RFDM` header length.
const FDMAP_HEADER_LEN: usize = 8;
/// Upper bound consistent with the libc decoder's startup validation.
const MAX_FDMAP_ENTRIES: usize = 1024;
/// Version-1 entry length.
const ENTRY_LEN_V1: usize = 18;
/// Version-2 entry length.
const ENTRY_LEN_V2: usize = 26;
/// Version-3 entry length.
const ENTRY_LEN_V3: usize = 39;
/// Version-4 entry length.
const ENTRY_LEN_V4: usize = 52;
/// Version-5 entry length.
const ENTRY_LEN_V5: usize = 53;
/// Current `RFDM` version.
const FDMAP_VERSION: u16 = 5;
/// Pipe kind byte from the libc `FdMap` encoding.
const KIND_PIPE: u8 = 4;
/// `O_NONBLOCK` status bit carried in `RFDM`.
const O_NONBLOCK: u32 = 0x4;

/// One inherited descriptor reconstructed from the `RFDM` block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InheritedFd {
    /// Descriptor number in this process.
    pub fd: i32,
    /// Scheme handle valid in this process.
    pub handle: Handle,
    /// Open-file-description kind byte (`4` is a pipe).
    pub kind: u8,
    /// Access mode and status flags.
    pub status: u32,
    /// Scheme notification event handle, when present.
    pub event: Option<Handle>,
}

impl InheritedFd {
    const fn new(fd: i32, handle: Handle, kind: u8, status: u32, event: Option<Handle>) -> Self {
        Self {
            fd,
            handle,
            kind,
            status,
            event,
        }
    }
}

/// Where a standard descriptor resolves in this process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FdBinding {
    /// The spawner transferred this descriptor.
    Inherited(InheritedFd),
    /// An `RFDM` block exists but does not contain this descriptor.
    Missing,
    /// The process has no `RFDM` block (kernel/early-boot program).
    NoTable,
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let value = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_le_bytes([value[0], value[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let value = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes([value[0], value[1], value[2], value[3]]))
}

fn read_i32(bytes: &[u8], offset: usize) -> Option<i32> {
    read_u32(bytes, offset).map(|value| value as i32)
}

fn entry_len(version: u16) -> Option<usize> {
    match version {
        1 => Some(ENTRY_LEN_V1),
        2 => Some(ENTRY_LEN_V2),
        3 => Some(ENTRY_LEN_V3),
        4 => Some(ENTRY_LEN_V4),
        FDMAP_VERSION => Some(ENTRY_LEN_V5),
        _ => None,
    }
}

/// Find `wanted` in one decoded `RFDM` block.
///
/// The block's entry count must match `count_hint`, the value published alongside the pointer in
/// `AT_RAVEN_FDMAP_N`. Truncated or unknown-version blocks are protocol errors, never a console
/// fallback.
pub fn find_inherited_fd(
    block: &[u8],
    count_hint: usize,
    wanted: i32,
) -> Result<Option<InheritedFd>, Errno> {
    if block.len() < FDMAP_HEADER_LEN || block.get(..4) != Some(FDMAP_MAGIC.as_slice()) {
        return Err(Errno::EPROTO);
    }
    let version = read_u16(block, 4).ok_or(Errno::EPROTO)?;
    let entry_len = entry_len(version).ok_or(Errno::EPROTO)?;
    let count = usize::from(read_u16(block, 6).ok_or(Errno::EPROTO)?);
    if count != count_hint || count > MAX_FDMAP_ENTRIES {
        return Err(Errno::EPROTO);
    }
    let entries_len = entry_len.checked_mul(count).ok_or(Errno::EPROTO)?;
    let total = FDMAP_HEADER_LEN
        .checked_add(entries_len)
        .ok_or(Errno::EPROTO)?;
    if block.len() < total {
        return Err(Errno::EPROTO);
    }
    let mut index = 0usize;
    while index < count {
        let base = index
            .checked_mul(entry_len)
            .and_then(|entries| FDMAP_HEADER_LEN.checked_add(entries))
            .ok_or(Errno::EPROTO)?;
        let record = block.get(base..base + entry_len).ok_or(Errno::EPROTO)?;
        let fd = read_i32(record, 0).ok_or(Errno::EPROTO)?;
        let handle = read_u32(record, 4).ok_or(Errno::EPROTO)?;
        let kind = *record.get(8).ok_or(Errno::EPROTO)?;
        let status = read_u32(record, 10).ok_or(Errno::EPROTO)?;
        let event = if version >= 2 {
            read_u32(record, 18).ok_or(Errno::EPROTO)?
        } else {
            0
        };
        if fd == wanted {
            let event = (event != 0 && event != Handle::NONE.0).then_some(Handle(event));
            return Ok(Some(InheritedFd::new(
                fd,
                Handle(handle),
                kind,
                status,
                event,
            )));
        }
        index = index.saturating_add(1);
    }
    Ok(None)
}

/// Resolve one descriptor inherited from this process's spawner.
///
/// Child spawners use this to pass the caller's standard streams (including a session PTY)
/// through to a shell instead of falling back to the debug console.
pub fn inherited_fd(fd: i32) -> Result<Option<InheritedFd>, Errno> {
    match inherited_binding(fd)? {
        FdBinding::Inherited(entry) => Ok(Some(entry)),
        FdBinding::Missing | FdBinding::NoTable => Ok(None),
    }
}

/// Resolve a descriptor while distinguishing kernel/boot processes from session children.
/// A malformed published table is an error; it never becomes [`FdBinding::NoTable`].
pub fn inherited_binding(fd: i32) -> Result<FdBinding, Errno> {
    let args = args::current();
    let Some(pointer) = args.auxv(AT_RAVEN_FDMAP) else {
        return Ok(FdBinding::NoTable);
    };
    if pointer == 0 {
        return Err(Errno::EPROTO);
    }
    let count = args.auxv(AT_RAVEN_FDMAP_N).unwrap_or(0);
    if count == 0 || count > MAX_FDMAP_ENTRIES {
        return Err(Errno::EPROTO);
    }
    let header = {
        // SAFETY: the spawner maps the RFDM header at `AT_RAVEN_FDMAP` for the process lifetime.
        unsafe { core::slice::from_raw_parts(pointer as *const u8, FDMAP_HEADER_LEN) }
    };
    if header.get(..4) != Some(FDMAP_MAGIC.as_slice()) {
        return Err(Errno::EPROTO);
    }
    let version = read_u16(header, 4).ok_or(Errno::EPROTO)?;
    let entry_len = entry_len(version).ok_or(Errno::EPROTO)?;
    let len = entry_len
        .checked_mul(count)
        .and_then(|entries| entries.checked_add(FDMAP_HEADER_LEN))
        .ok_or(Errno::EPROTO)?;
    // SAFETY: the spawner maps the complete header and entry table published by the auxiliary
    // vector; every byte in `len` is within that mapped attribute page.
    let block = unsafe { core::slice::from_raw_parts(pointer as *const u8, len) };
    match find_inherited_fd(block, count, fd)? {
        Some(entry) => Ok(FdBinding::Inherited(entry)),
        None => Ok(FdBinding::Missing),
    }
}

type WriteFn<'a> = dyn FnMut(Handle, &[u8]) -> Result<usize, Errno> + 'a;
type WaitFn<'a> = dyn FnMut(InheritedFd) -> Result<(), Errno> + 'a;
type ReadFn<'a> = dyn FnMut(Handle, &mut [u8]) -> Result<usize, Errno> + 'a;

fn read_with(
    entry: InheritedFd,
    buffer: &mut [u8],
    read: &mut ReadFn<'_>,
    wait: &mut WaitFn<'_>,
) -> Result<usize, Errno> {
    loop {
        match read(entry.handle, buffer) {
            Ok(count) if count <= buffer.len() => return Ok(count),
            Ok(_) => return Err(Errno::EIO),
            Err(Errno::EAGAIN) if entry.status & O_NONBLOCK == 0 => wait(entry)?,
            Err(error) => return Err(error),
        }
    }
}

/// Read from an inherited descriptor. Missing or malformed tables never select the console.
/// EOF is returned as zero; interruptions and nonblocking `EAGAIN` remain visible to the caller.
pub fn read_fd(fd: i32, buffer: &mut [u8]) -> Result<usize, Errno> {
    let entry = inherited_fd(fd)?.ok_or(Errno::EBADF)?;
    if buffer.is_empty() {
        return Ok(0);
    }
    read_with(entry, buffer, &mut crate::sys::read, &mut |entry| {
        if let Some(event) = entry.event {
            wait_source(event, SIGNALED)
        } else if entry.kind == KIND_PIPE {
            wait_source(entry.handle, READABLE)
        } else {
            // Legacy schemes without a readiness event return EAGAIN rather than blocking
            // their dispatcher. Yield between reads, without opening any other input source.
            crate::nanosleep(10_000_000)
        }
    })
}

/// Read from standard input.
pub fn read_stdin(buffer: &mut [u8]) -> Result<usize, Errno> {
    read_fd(STDIN_FD, buffer)
}

fn write_all_with(
    entry: InheritedFd,
    bytes: &[u8],
    write: &mut WriteFn<'_>,
    wait: &mut WaitFn<'_>,
) -> Result<(), Errno> {
    let mut offset = 0usize;
    while offset < bytes.len() {
        let remaining = bytes.get(offset..).ok_or(Errno::EIO)?;
        match write(entry.handle, remaining) {
            Ok(0) => return Err(Errno::EIO),
            Ok(written) if written <= remaining.len() => {
                offset = offset.checked_add(written).ok_or(Errno::EIO)?;
            }
            Ok(_) => return Err(Errno::EIO),
            // Only a successful write advances offset. Recheck the remaining
            // bytes after a signal interrupts either the write or its wait.
            Err(Errno::EINTR) => continue,
            Err(Errno::EAGAIN) if entry.status & O_NONBLOCK == 0 => match wait(entry) {
                Ok(()) | Err(Errno::EINTR) => continue,
                Err(error) => return Err(error),
            },
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn wait_source(handle: Handle, events: u32) -> Result<(), Errno> {
    let queue = EventQueue::create()?;
    let result = (|| {
        queue.add(handle, events, 0)?;
        let mut ready = [EvqEvent::default(); 1];
        loop {
            let count = queue.wait(&mut ready, 0)?;
            if count != 0 {
                return Ok(());
            }
        }
    })();
    let _ = crate::sys::handle_close(queue.handle());
    result
}

fn wait_entry(entry: InheritedFd) -> Result<(), Errno> {
    if let Some(event) = entry.event {
        return wait_source(event, SIGNALED);
    }
    if entry.kind == KIND_PIPE {
        return wait_source(entry.handle, WRITABLE);
    }
    Err(Errno::EAGAIN)
}

pub(crate) fn write_inherited(entry: InheritedFd, bytes: &[u8]) -> Result<(), Errno> {
    write_all_with(
        entry,
        bytes,
        &mut |handle, chunk| crate::sys::write(handle, chunk),
        &mut wait_entry,
    )
}

/// Write every byte to the debug console, retrying partial writes.
///
/// This is the explicit boot/service diagnostic sink. Normal commands use [`write_stdout`] and
/// [`write_stderr`] instead.
pub fn console_write(bytes: &[u8]) -> Result<(), Errno> {
    let mut offset = 0usize;
    while offset < bytes.len() {
        let remaining = bytes.get(offset..).ok_or(Errno::EIO)?;
        match crate::sys::debug_write(remaining) {
            Ok(0) => return Err(Errno::EIO),
            Ok(written) if written <= remaining.len() => {
                offset = offset.checked_add(written).ok_or(Errno::EIO)?;
            }
            Ok(_) => return Err(Errno::EIO),
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Whether this process asked for standard streams to be mirrored to the debug console.
#[must_use]
pub fn mirror_enabled() -> bool {
    args::current().env_get(CONSOLE_MIRROR_ENV) == Some("1")
}

fn mirror_to_console(bytes: &[u8]) {
    if mirror_enabled() {
        // Mirroring is an opt-in debugging aid; a console failure must not alter the command's
        // real standard-stream result.
        let _ = console_write(bytes);
    }
}

/// Write every byte to one inherited descriptor.
///
/// Descriptor 1/2 fallback to the debug console only for early processes with no descriptor
/// table. If the spawner published a table and the descriptor is absent, this returns `EBADF`.
pub fn write_fd(fd: i32, bytes: &[u8]) -> Result<(), Errno> {
    if bytes.is_empty() {
        return Ok(());
    }
    match inherited_binding(fd)? {
        FdBinding::Inherited(entry) => {
            write_inherited(entry, bytes)?;
            mirror_to_console(bytes);
            Ok(())
        }
        FdBinding::Missing => Err(Errno::EBADF),
        FdBinding::NoTable if fd == STDOUT_FD || fd == STDERR_FD => console_write(bytes),
        FdBinding::NoTable => Err(Errno::EBADF),
    }
}

/// Whether an inherited standard descriptor is attached to a terminal.
///
/// Static first-party tools have no libc `isatty`; the spawner's `RFDM` table records the
/// open-file kind, where `2` is `OfdKind::Tty` (console or session PTY). Pipes and files are not
/// terminals, so automatic help color stays plain when output is redirected.
#[must_use]
pub fn is_tty(fd: i32) -> bool {
    matches!(inherited_fd(fd), Ok(Some(entry)) if entry.kind == KIND_TTY)
}

/// Write every byte to standard output (fd 1).
pub fn write_stdout(bytes: &[u8]) -> Result<(), Errno> {
    write_fd(STDOUT_FD, bytes)
}

/// Write every byte to standard error (fd 2).
pub fn write_stderr(bytes: &[u8]) -> Result<(), Errno> {
    write_fd(STDERR_FD, bytes)
}

#[cfg(test)]
#[path = "stdio_ut.rs"]
mod tests;
