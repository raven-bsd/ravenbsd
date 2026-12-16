// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! P9a: the native `file:` image spawner and the pid -> process-handle table.
//!
//! `posix_spawn` takes a `file:` image path, not the initfs. The spawner reads the image, runs the
//! shared `raven-spawn` loader extracted from `raven-rt`, turns the returned process handle into a
//! pid with `PROC_HANDLE_INFO` (P9b), and records the pair so `waitpid` can call `PROC_WAIT` and
//! encode the Linux wait status.
//!
//! The kernel primitives are behind [`Loader`] and [`HandleInfo`] so host tests exercise the
//! policy without executing a syscall. On the target [`NATIVE_SPAWNER`] wires the real loader.

#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use core::sync::atomic::{AtomicU64, Ordering};

use crate::backend::{EarlySpawn, WaitResult};
use crate::consts::{
    POSIX_SPAWN_SETPGROUP, POSIX_SPAWN_SETSCHEDPARAM, POSIX_SPAWN_SETSCHEDULER, POSIX_SPAWN_SETSID,
};
#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
use crate::errors::{E2BIG, ENOENT, ENOEXEC};
use crate::errors::{EAGAIN, EINVAL, ENAMETOOLONG, EOPNOTSUPP, Errno};
use crate::request::SpawnRequest;
use crate::wait_status::{WaitStatus, decode, kernel_wait_options};

#[cfg(any(target_os = "none", target_os = "ravenbsd", test))]
use raven_abi::errno::Errno as AbiErrno;
#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
use raven_abi::types::{Handle, map, prot};
use raven_libc_abi::generated::signal::{
    CLD_CONTINUED, CLD_DUMPED, CLD_EXITED, CLD_KILLED, CLD_STOPPED, SIGCHLD, SIGCONT,
};
#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
use raven_spawn::Sys as _;

/// Maximum command bytes accepted by the kernel `PROC_SET_COMMAND`.
#[cfg(any(target_os = "none", target_os = "ravenbsd", test))]
const MAX_COMMAND: usize = 256;

/// Maximum number of children tracked at once.
pub const MAX_CHILDREN: usize = 128;

/// One free table slot.
const EMPTY: u64 = 0;
/// A slot that a spawner has claimed but not published yet.
const RESERVED: u64 = u64::MAX;

/// The pid -> handle table slot.
///
/// One `u64` holds `pid << 32 | handle`; zero is free and `u64::MAX` is a reservation. The table
/// is a fixed array of atomics so a `NativeSpawner` can live in a `static` without a lock or a
/// heap allocation.
type Slot = AtomicU64;

/// The signal state a `posix_spawn` request asks the child to start with.
///
/// The kernel creates every thread with default dispositions and an empty mask; libc owns the
/// child-side state. The launch carries these sets in the child's initial auxiliary vector so
/// the start path can install them before `main`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpawnSignals {
    /// Signals blocked in the child.
    pub sigmask: [u8; 128],
    /// Signals reset to their default action in the child.
    pub sigdefault: [u8; 128],
    /// Signals ignored by the parent and inherited by the child.
    pub ignored: [u8; 128],
}

impl Default for SpawnSignals {
    fn default() -> Self {
        Self {
            sigmask: [0; 128],
            sigdefault: [0; 128],
            ignored: [0; 128],
        }
    }
}

impl SpawnSignals {
    /// Whether any set carries a signal.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.sigmask.iter().any(|byte| *byte != 0)
            && !self.sigdefault.iter().any(|byte| *byte != 0)
            && !self.ignored.iter().any(|byte| *byte != 0)
    }
}

/// Read an image and start its first thread.
///
/// The real implementation lives in `raven-spawn`; host tests supply a fake.
pub trait Loader {
    /// Open `path`, read it and start the first thread, using the same open file description as
    /// the exec credential source; return the child process handle.
    #[allow(clippy::too_many_arguments)] // the native spawn boundary mirrors the spawn request
    fn load(
        &self,
        path: &str,
        argv: &[&str],
        env: &[&str],
        cwd: &[u8],
        fdmap: &[raven_spawn::SpawnFd],
        signals: &SpawnSignals,
        pgroup: Option<i32>,
    ) -> Result<u32, Errno>;
    /// Wait for a child; a `WNOHANG` miss returns pid 0 with a zero event.
    fn wait(&self, idtype: u32, id: i32, options: u32) -> Result<ChildWait, Errno>;
    /// Close one process handle.
    fn close(&self, handle: u32) -> Result<(), Errno>;
}

/// One completed child event from the loader.
///
/// The wait status is the POSIX word; `rusage` is the 144-byte FreeBSD `struct rusage` record
/// the kernel keeps for the child (`__wrusage::wru_self`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChildWait {
    /// Child pid, zero for a `WNOHANG` miss.
    pub pid: i32,
    /// Raw wait status.
    pub status: i32,
    /// Child usage record, zero when the provider has none.
    pub rusage: [u8; 144],
}

/// Turn a process handle into a pid (`PROC_HANDLE_INFO`, supplied by P9b).
pub trait HandleInfo {
    /// Map one live handle owned by the caller.
    fn pid_for_handle(&self, handle: u32) -> Result<i32, Errno>;
}

/// The native spawner: loader, handle conversion and the pid -> handle table.
pub struct NativeSpawner<L, H> {
    loader: L,
    info: H,
    children: [Slot; MAX_CHILDREN],
}

impl<L, H> NativeSpawner<L, H> {
    /// Create a spawner over one loader and one handle-info provider.
    #[must_use]
    pub const fn new(loader: L, info: H) -> Self {
        Self {
            loader,
            info,
            children: [const { AtomicU64::new(EMPTY) }; MAX_CHILDREN],
        }
    }

    /// Claim one free table slot before starting a child.
    fn reserve(&self) -> Result<&Slot, Errno> {
        for slot in &self.children {
            if slot
                .compare_exchange(EMPTY, RESERVED, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                return Ok(slot);
            }
        }
        Err(EAGAIN)
    }

    /// Publish a started child into its reserved slot.
    fn publish(slot: &Slot, pid: i32, handle: u32) {
        let pid = pid as u32;
        let value = (u64::from(pid) << 32) | u64::from(handle);
        slot.store(value, Ordering::Release);
    }

    /// Claim the slot for `pid` and return its handle.
    fn take(&self, pid: i32) -> Option<u32> {
        let pid = pid as u32;
        for slot in &self.children {
            let value = slot.load(Ordering::Acquire);
            if value == EMPTY || value == RESERVED || value >> 32 != u64::from(pid) {
                continue;
            }
            if slot
                .compare_exchange(value, EMPTY, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                return Some(value as u32);
            }
        }
        None
    }
}

impl<L: Loader, H> NativeSpawner<L, H> {
    /// Close the handle recorded for a child reaped through the kernel wait6 path.
    ///
    /// `waitid`/`wait4` wait on the kernel's child tree directly: it is the only interface that
    /// carries `WNOWAIT` and the per-child usage record. Releasing the spawner's process handle
    /// here keeps the pid -> handle table from retaining a child that wait6 already reported.
    pub fn release(&self, pid: i32) {
        if let Some(handle) = self.take(pid) {
            let _ = self.loader.close(handle);
        }
    }
}

/// Build the product `siginfo_t` bytes for one completed wait.
///
/// Transpiled from FreeBSD `sys/kern/kern_exit.c::wait_fill_siginfo` (BSD-3-Clause, pin
/// `133344405f532bd54ff3629a77d4c4e062f01fdb`): SIGCHLD, the `CLD_*` reason, the child pid and
/// the raw status. The record uses the product offsets: signo 0, errno 4, code 8, pid 16,
/// uid 20 and status 24. The native loader seam carries no child credential, so `si_uid` stays
/// zero here; the kernel `PROC_WAIT6` path reports the real uid.
fn siginfo_for(pid: i32, status: i32) -> [u8; 128] {
    let (code, child_status) = match decode(status) {
        Some(WaitStatus::Exited(exit)) => (CLD_EXITED, i32::from(exit)),
        Some(WaitStatus::Signaled { sig, core }) => {
            (if core { CLD_DUMPED } else { CLD_KILLED }, i32::from(sig))
        }
        Some(WaitStatus::Stopped(sig)) => (CLD_STOPPED, i32::from(sig)),
        Some(WaitStatus::Continued) => (CLD_CONTINUED, SIGCONT),
        None => (CLD_EXITED, 0),
    };
    let mut info = [0u8; 128];
    put_i32(&mut info, 0, SIGCHLD);
    put_i32(&mut info, 8, code);
    put_i32(&mut info, 16, pid);
    put_i32(&mut info, 24, child_status);
    info
}

/// Store one little-endian `i32` at a fixed record offset.
fn put_i32(record: &mut [u8; 128], offset: usize, value: i32) {
    if let Some(slot) = offset
        .checked_add(4)
        .and_then(|end| record.get_mut(offset..end))
    {
        slot.copy_from_slice(&value.to_le_bytes());
    }
}

/// Reject spawn attributes the native launch boundary cannot apply.
///
/// `POSIX_SPAWN_SETPGROUP` and `POSIX_SPAWN_RESETIDS` are valid requests: the C entry applies the
/// group on the direct child and verifies the inherited real ids, failing closed when the caller's
/// effective ids differ. A negative process group is the POSIX `EINVAL` case. The remaining
/// controls have no native setter on this boundary: the kernel's scheduler and session calls act
/// only on the caller, so an explicit request fails with `EOPNOTSUPP` rather than being silently
/// dropped. The two signal sets have a carrier in the child's initial auxiliary vector and are
/// applied before `main`.
fn validate_attributes(request: &SpawnRequest) -> Result<(), Errno> {
    let unsupported = u32::from(
        (POSIX_SPAWN_SETSCHEDPARAM | POSIX_SPAWN_SETSCHEDULER | POSIX_SPAWN_SETSID) as u16,
    );
    if request.spawn_flags & unsupported != 0 {
        return Err(EOPNOTSUPP);
    }
    let setpgroup = request.spawn_flags & u32::from(POSIX_SPAWN_SETPGROUP as u16) != 0;
    if setpgroup && request.pgroup < 0 {
        return Err(EINVAL);
    }
    Ok(())
}

impl<L: Loader, H: HandleInfo> EarlySpawn for NativeSpawner<L, H> {
    fn spawn(&self, request: &SpawnRequest) -> Result<i32, Errno> {
        validate_attributes(request)?;
        let path = core::str::from_utf8(&request.path).map_err(|_| EINVAL)?;
        if request.cwd.is_empty() || !request.cwd.starts_with(b"/") {
            return Err(EINVAL);
        }
        if request.cwd.len() >= 4096 {
            return Err(ENAMETOOLONG);
        }
        let resolved = resolve_image_path(path, &request.cwd)?;
        let argv = strings(&request.argv)?;
        let envp = strings(&request.envp)?;
        let slot = self.reserve()?;
        let result = (|| {
            let fds: Vec<raven_spawn::SpawnFd> = request
                .fdmap
                .iter()
                .map(|entry| raven_spawn::SpawnFd {
                    fd: entry.fd,
                    handle: entry.handle,
                    kind: entry.kind,
                    status: entry.status,
                    event: entry.event,
                })
                .collect();
            let signals = SpawnSignals {
                sigmask: request.sigmask,
                sigdefault: request.sigdefault,
                ignored: request.ignored,
            };
            let pgroup = (request.spawn_flags & u32::from(POSIX_SPAWN_SETPGROUP as u16) != 0)
                .then_some(request.pgroup);
            let handle = self.loader.load(
                &resolved,
                &argv,
                &envp,
                &request.cwd,
                &fds,
                &signals,
                pgroup,
            )?;
            let pid = match self.info.pid_for_handle(handle) {
                Ok(pid) => pid,
                Err(error) => {
                    let _ = self.loader.close(handle);
                    return Err(error);
                }
            };
            Ok((pid, handle))
        })();
        match result {
            Ok((pid, handle)) => {
                Self::publish(slot, pid, handle);
                Ok(pid)
            }
            Err(error) => {
                slot.store(EMPTY, Ordering::Release);
                Err(error)
            }
        }
    }

    fn wait(&self, idtype: u32, id: i64, options: u32) -> Result<WaitResult, Errno> {
        let id = i32::try_from(id).map_err(|_| EINVAL)?;
        let waited = self.loader.wait(idtype, id, kernel_wait_options(options))?;
        if waited.pid != 0
            && let Some(handle) = self.take(waited.pid)
        {
            let _ = self.loader.close(handle);
        }
        Ok(WaitResult {
            pid: waited.pid,
            status: waited.status,
            siginfo: if waited.pid == 0 {
                [0; 128]
            } else {
                siginfo_for(waited.pid, waited.status)
            },
            rusage: waited.rusage,
        })
    }
}

/// Resolve a spawn path against the parent's `cwd`.
fn resolve_image_path(path: &str, cwd: &[u8]) -> Result<String, Errno> {
    let scheme = match path.find(':') {
        Some(index) => !path[..index].contains('/'),
        None => false,
    };
    if scheme || path.starts_with('/') {
        return Ok(path.into());
    }
    let cwd = core::str::from_utf8(cwd).map_err(|_| EINVAL)?;
    if cwd.is_empty() || cwd == "/" {
        Ok(alloc::format!("/{path}"))
    } else {
        Ok(alloc::format!("{cwd}/{path}"))
    }
}

/// Convert the request byte strings into the loader's UTF-8 argument view.
fn strings(items: &[Vec<u8>]) -> Result<Vec<&str>, Errno> {
    let mut view = Vec::with_capacity(items.len());
    for item in items {
        view.push(core::str::from_utf8(item).map_err(|_| EINVAL)?);
    }
    Ok(view)
}

/// Translate a loader error into a C `errno` value.
#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
fn map_spawn_error(error: raven_spawn::SpawnError) -> Errno {
    use raven_spawn::SpawnError;
    match error {
        SpawnError::NotFound | SpawnError::FileNotFound => ENOENT,
        SpawnError::BadElf(_) | SpawnError::HasInterpreter => ENOEXEC,
        SpawnError::TooLarge => E2BIG,
        SpawnError::BadCwd => EINVAL,
        SpawnError::Sys(error) => i32::from(error.0),
    }
}

/// Choose and truncate the kernel command name for a native spawn.
///
/// `argv[0]` wins; an empty/missing argument list uses the image path. The result is capped at
/// [`MAX_COMMAND`] bytes at a UTF-8 boundary.
#[cfg(any(target_os = "none", target_os = "ravenbsd", test))]
fn command_name<'a>(argv: &[&'a str], path: &'a str) -> &'a str {
    let mut text = argv.first().copied().unwrap_or(path);
    if text.is_empty() {
        text = path;
    }
    let mut end = 0usize;
    for (index, character) in text.char_indices() {
        let next = index.saturating_add(character.len_utf8());
        if next > MAX_COMMAND {
            break;
        }
        end = next;
    }
    &text[..end]
}

/// Auxiliary-vector key for the child signal mask.
#[cfg(any(target_os = "none", target_os = "ravenbsd", test))]
const AT_RAVEN_SIGMASK: usize = 0x7008;
/// Auxiliary-vector key for the child default-disposition set.
#[cfg(any(target_os = "none", target_os = "ravenbsd", test))]
const AT_RAVEN_SIGDEFAULT: usize = 0x7009;
/// Auxiliary-vector key for the child ignored-signal set.
#[cfg(any(target_os = "none", target_os = "ravenbsd", test))]
const AT_RAVEN_SIGIGNORE: usize = 0x700A;
/// Auxiliary-vector key for the ABI version when an attribute page is present.
#[cfg(any(target_os = "none", target_os = "ravenbsd", test))]
const AT_RAVEN_ABI: usize = 0x7006;

/// The three signal sets written into the lowest page of the child stack.
#[cfg(any(target_os = "none", target_os = "ravenbsd", test))]
struct SignalPage {
    bytes: Vec<u8>,
    sigmask: usize,
    sigdefault: usize,
    ignored: usize,
}

#[cfg(any(target_os = "none", target_os = "ravenbsd", test))]
impl SignalPage {
    fn build(signals: &SpawnSignals) -> Option<Self> {
        if signals.is_empty() {
            return None;
        }
        let mut bytes = Vec::with_capacity(384);
        let sigmask = push_signal(&mut bytes, &signals.sigmask);
        let sigdefault = push_signal(&mut bytes, &signals.sigdefault);
        let ignored = push_signal(&mut bytes, &signals.ignored);
        Some(Self {
            bytes,
            sigmask,
            sigdefault,
            ignored,
        })
    }

    fn auxv(&self, address: usize) -> Vec<(usize, usize)> {
        alloc::vec![
            (AT_RAVEN_SIGMASK, address.saturating_add(self.sigmask)),
            (AT_RAVEN_SIGDEFAULT, address.saturating_add(self.sigdefault)),
            (AT_RAVEN_SIGIGNORE, address.saturating_add(self.ignored)),
            (AT_RAVEN_ABI, raven_abi::ABI_VERSION as usize),
        ]
    }
}

#[cfg(any(target_os = "none", target_os = "ravenbsd", test))]
fn push_signal(bytes: &mut Vec<u8>, set: &[u8; 128]) -> usize {
    while !bytes.len().is_multiple_of(8) {
        bytes.push(0);
    }
    let offset = bytes.len();
    bytes.extend_from_slice(set);
    offset
}

/// Insert `pairs` before the `AT_NULL` terminator and return the rewritten image and the
/// number of bytes the caller must subtract from `sp0`. Only the count/pointer/auxv array
/// moves; every string keeps its address.
#[cfg(any(target_os = "none", target_os = "ravenbsd", test))]
fn augment_stack(image: &[u8], pairs: &[(usize, usize)]) -> Result<(Vec<u8>, usize), AbiErrno> {
    let word = core::mem::size_of::<usize>();
    let argc = read_word(image, 0).ok_or(AbiErrno::E2BIG)?;
    if argc > 4096 {
        return Err(AbiErrno::E2BIG);
    }
    let argv_end = word
        .checked_add(
            argc.checked_add(1)
                .and_then(|count| count.checked_mul(word))
                .ok_or(AbiErrno::E2BIG)?,
        )
        .ok_or(AbiErrno::E2BIG)?;
    let mut cursor = argv_end;
    let mut env_count = 0usize;
    loop {
        let value = read_word(image, cursor).ok_or(AbiErrno::E2BIG)?;
        cursor = cursor.checked_add(word).ok_or(AbiErrno::E2BIG)?;
        if value == 0 {
            break;
        }
        env_count = env_count.checked_add(1).ok_or(AbiErrno::E2BIG)?;
        if env_count > 4096 {
            return Err(AbiErrno::E2BIG);
        }
    }
    let mut at_null = cursor;
    let mut auxv_count = 0usize;
    loop {
        let key = read_word(image, at_null).ok_or(AbiErrno::E2BIG)?;
        let value = read_word(image, at_null.checked_add(word).ok_or(AbiErrno::E2BIG)?)
            .ok_or(AbiErrno::E2BIG)?;
        if key == 0 && value == 0 {
            break;
        }
        at_null = at_null
            .checked_add(word.checked_mul(2).ok_or(AbiErrno::E2BIG)?)
            .ok_or(AbiErrno::E2BIG)?;
        auxv_count = auxv_count.checked_add(1).ok_or(AbiErrno::E2BIG)?;
        if auxv_count > 64 {
            return Err(AbiErrno::E2BIG);
        }
    }
    let extra = pairs
        .len()
        .checked_mul(word.checked_mul(2).ok_or(AbiErrno::E2BIG)?)
        .ok_or(AbiErrno::E2BIG)?;
    let mut rewritten = Vec::with_capacity(
        at_null
            .checked_add(extra)
            .and_then(|length| length.checked_add(word * 2))
            .ok_or(AbiErrno::E2BIG)?,
    );
    rewritten.extend_from_slice(image.get(..at_null).ok_or(AbiErrno::E2BIG)?);
    for (key, value) in pairs {
        rewritten.extend_from_slice(&key.to_le_bytes());
        rewritten.extend_from_slice(&value.to_le_bytes());
    }
    rewritten.extend_from_slice(&[0u8; 16]);
    Ok((rewritten, extra))
}

#[cfg(any(target_os = "none", target_os = "ravenbsd", test))]
fn read_word(image: &[u8], offset: usize) -> Option<usize> {
    let word = core::mem::size_of::<usize>();
    let bytes = image.get(offset..offset.checked_add(word)?)?;
    let mut value = [0u8; core::mem::size_of::<usize>()];
    value.copy_from_slice(bytes);
    Some(usize::from_le_bytes(value))
}

/// A syscall sink that names the child and installs its signal sets before the first thread.
#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
struct CommandSys<'a> {
    inner: raven_spawn::RtSys,
    command: &'a str,
    signals: SpawnSignals,
    pgroup: Option<i32>,
    child: Option<Handle>,
    last_write: Option<(usize, Vec<u8>)>,
    stack_map: Option<(usize, usize)>,
    stack_shift: Option<usize>,
    deferred_unmap: Option<(usize, usize)>,
    transferred: BTreeMap<u32, u32>,
}

#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
impl CommandSys<'_> {
    /// Copy the signal sets into the lowest page of the child's stack and add the auxiliary
    /// pointers that name them.
    ///
    /// The sets live inside the stack memory object, so they move with the loader's stack slide
    /// and need no fixed mapping below the stack. The parent writes them through the same shared
    /// scratch mapping that carries the stack image, before the child's private stack is mapped,
    /// so the child's first read observes the final bytes.
    fn install_attributes(
        &mut self,
        image: &[u8],
        write_address: usize,
        scratch: usize,
        stack_base: usize,
    ) -> Result<usize, AbiErrno> {
        let page = SignalPage::build(&self.signals).ok_or(AbiErrno::EINVAL)?;
        self.inner.write_parent_mem(scratch, &page.bytes);
        let pairs = page.auxv(stack_base);
        let (block, shift) = augment_stack(image, &pairs)?;
        let start = write_address.checked_sub(shift).ok_or(AbiErrno::E2BIG)?;
        self.inner.write_parent_mem(start, &block);
        Ok(shift)
    }

    fn unmap_deferred(&mut self) -> Result<(), AbiErrno> {
        if let Some((address, len)) = self.deferred_unmap.take() {
            self.inner.unmap(Handle::SELF_PROC, address, len)?;
        }
        Ok(())
    }
}

#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
impl Drop for CommandSys<'_> {
    fn drop(&mut self) {
        let _ = self.unmap_deferred();
    }
}

#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
impl raven_spawn::Sys for CommandSys<'_> {
    fn proc_create(&mut self) -> Result<Handle, AbiErrno> {
        self.last_write = None;
        let child = self.inner.proc_create()?;
        self.child = Some(child);
        Ok(child)
    }

    fn memobj_create(&mut self, len: usize) -> Result<Handle, AbiErrno> {
        self.last_write = None;
        self.inner.memobj_create(len)
    }

    fn map(
        &mut self,
        proc: Handle,
        memobj: Handle,
        offset: usize,
        addr: usize,
        len: usize,
        flags: usize,
    ) -> Result<usize, AbiErrno> {
        let stack_flags = map::pack(prot::READ | prot::WRITE, map::FIXED);
        if self.child == Some(proc)
            && flags == stack_flags
            && let Some((write_address, image)) = self.last_write.take()
        {
            // The loader writes the stack image into the parent scratch mapping immediately
            // before this child mapping. Install the signal sets in the stack's lowest page and
            // augment that image now: the child stack is private, so it must be mapped from the
            // final image rather than patched after the mapping already exists.
            //
            // The stack image ends at the top of the memobj, so its length gives the offset of
            // the image start and therefore the scratch base.
            let head = len.checked_sub(image.len()).ok_or(AbiErrno::E2BIG)?;
            let scratch = write_address.checked_sub(head).ok_or(AbiErrno::E2BIG)?;
            let shift = self.install_attributes(&image, write_address, scratch, addr)?;
            self.stack_map = Some((addr, len));
            self.stack_shift = Some(shift);
        }
        let address = self.inner.map(proc, memobj, offset, addr, len, flags)?;
        // A parent write is only the stack image when the very next child mapping consumes it.
        self.last_write = None;
        Ok(address)
    }

    fn unmap(&mut self, proc: Handle, addr: usize, len: usize) -> Result<(), AbiErrno> {
        self.last_write = None;
        if proc == Handle::SELF_PROC && self.deferred_unmap.is_none() && self.stack_map.is_some() {
            self.deferred_unmap = Some((addr, len));
            return Ok(());
        }
        self.inner.unmap(proc, addr, len)
    }

    fn protect(
        &mut self,
        proc: Handle,
        addr: usize,
        len: usize,
        protection: u8,
    ) -> Result<(), AbiErrno> {
        self.last_write = None;
        self.inner.protect(proc, addr, len, protection)
    }

    fn thread_create(
        &mut self,
        proc: Handle,
        entry: usize,
        stack_top: usize,
        arg: usize,
    ) -> Result<Handle, AbiErrno> {
        if let Some(pgroup) = self.pgroup {
            let pid = raven_spawn::pid_for_handle(proc.0).map_err(|error| AbiErrno(error.0))?;
            raven_libc_sys::sys::proc_setpgid(pid, pgroup).map_err(|error| AbiErrno(error.0))?;
        }
        raven_libc_sys::sys::proc_set_command(proc, self.command.as_bytes())?;
        if self.signals.is_empty() || self.child != Some(proc) {
            return self.inner.thread_create(proc, entry, stack_top, arg);
        }
        let Some(shift) = self.stack_shift.take() else {
            return Err(AbiErrno::EIO);
        };
        if self.stack_map.is_none() {
            return Err(AbiErrno::EIO);
        }
        let unmap = self.unmap_deferred();
        let new_stack = stack_top.checked_sub(shift).ok_or(AbiErrno::EINVAL)?;
        match unmap {
            Ok(()) => self.inner.thread_create(proc, entry, new_stack, new_stack),
            Err(error) => Err(error),
        }
    }

    fn handle_transfer(&mut self, dest: Handle, source: Handle) -> Result<Handle, AbiErrno> {
        // FreeBSD `fdcopy` copies every descriptor into one shared open-file description; the
        // loader calls `HANDLE_TRANSFER` once per child descriptor, so a parent table with
        // `dup2`-shared descriptors would move the same source handle more than once. Transfer
        // it once and reuse the child handle for the other descriptors of that OFD.
        self.last_write = None;
        if let Some(child) = self.transferred.get(&source.0).copied() {
            return Ok(Handle(child));
        }
        let child = self.inner.handle_transfer(dest, source)?;
        self.transferred.insert(source.0, child.0);
        Ok(child)
    }

    fn exec_cred(
        &mut self,
        proc: Handle,
        file: Handle,
        nosuid: bool,
        image: Handle,
        interp: Handle,
    ) -> Result<(), AbiErrno> {
        self.last_write = None;
        self.inner.exec_cred(proc, file, nosuid, image, interp)
    }

    fn handle_close(&mut self, handle: Handle) -> Result<(), AbiErrno> {
        self.last_write = None;
        self.inner.handle_close(handle)
    }

    fn write_parent_mem(&mut self, addr: usize, bytes: &[u8]) {
        // Keep the most recent parent write. The loader stages a file image and the descriptor
        // block through this seam too; only the write immediately before the fixed writable
        // child stack map is the stack image, and it is at most one stack buffer.
        const MAX_STACK_WRITE: usize = 512 * 1024;
        if self.child.is_some() && !self.signals.is_empty() && bytes.len() <= MAX_STACK_WRITE {
            self.last_write = Some((addr, bytes.to_vec()));
        }
        self.inner.write_parent_mem(addr, bytes);
    }

    fn copy_mapping(&mut self, destination: usize, source: usize, len: usize) {
        self.last_write = None;
        self.inner.copy_mapping(destination, source, len);
    }
}

/// The target loader: `raven-spawn` over the real syscalls.
#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
#[derive(Clone, Copy, Debug, Default)]
pub struct RtLoader;

#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
impl Loader for RtLoader {
    #[allow(clippy::too_many_arguments)]
    fn load(
        &self,
        path: &str,
        argv: &[&str],
        env: &[&str],
        cwd: &[u8],
        fdmap: &[raven_spawn::SpawnFd],
        signals: &SpawnSignals,
        pgroup: Option<i32>,
    ) -> Result<u32, Errno> {
        let options = raven_spawn::SpawnOptions { args: argv, env };
        let mut sys = CommandSys {
            inner: raven_spawn::RtSys,
            command: command_name(argv, path),
            signals: *signals,
            pgroup,
            child: None,
            last_write: None,
            stack_map: None,
            stack_shift: None,
            deferred_unmap: None,
            transferred: BTreeMap::new(),
        };
        // The release root is not mounted `nosuid` and the file servers publish no mount flags;
        // the product `spawn_file` callers pass `false` too. The opened image is the credential
        // source, so the kernel's `proc_exec_cred` applies its setuid/setgid bits.
        raven_spawn::spawn_file_image_with_fdmap_cwd(path, &options, cwd, fdmap, false, &mut sys)
            .map(|handle| handle.0)
            .map_err(map_spawn_error)
    }

    fn wait(&self, idtype: u32, id: i32, options: u32) -> Result<ChildWait, Errno> {
        let (pid, status) =
            raven_spawn::wait_ex(idtype, id, options).map_err(|error| i32::from(error.0))?;
        Ok(ChildWait {
            pid,
            status,
            rusage: [0; 144],
        })
    }

    fn close(&self, handle: u32) -> Result<(), Errno> {
        raven_spawn::close_handle(handle).map_err(|error| i32::from(error.0))
    }
}

/// The target `PROC_HANDLE_INFO` provider (P9b, raw `0x3E`).
#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
#[derive(Clone, Copy, Debug, Default)]
pub struct RtHandleInfo;

#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
impl HandleInfo for RtHandleInfo {
    fn pid_for_handle(&self, handle: u32) -> Result<i32, Errno> {
        raven_spawn::pid_for_handle(handle).map_err(|error| i32::from(error.0))
    }
}

/// The process-wide native spawner used by the target `ProcBackend`.
#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
pub static NATIVE_SPAWNER: NativeSpawner<RtLoader, RtHandleInfo> =
    NativeSpawner::new(RtLoader, RtHandleInfo);

#[cfg(test)]
#[path = "native_spawn_ut.rs"]
mod tests;
