// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! The one process environment table of the shell (C41's `EnvTable`, C60c).
//!
//! C61's start stores the kernel `envp` array in the exported `environ`; the first mutation
//! adopts that array (BP-1: no environment read at start). A mutation publishes a new malloc'd
//! pointer array (FreeBSD `lib/libc/stdlib/getenv.c`: `__rebuild_environ`) and leaves the strings
//! owned by C41 (deviation D-2: no string is ever freed).
//!
//! Reads are the FreeBSD `getenv` shape: a pure scan of the published `environ` array with no
//! lazy mutable state (`__findenv_environ`). One internal lock serialises mutations; the lock is
//! registered with the fork lock registry so the fork child repairs it (NetBSD `_env.c` has one
//! environment lock; the exported fork takes registered locks and zeroes them in the child).
//! Publication swaps the array atomically and waits for in-flight readers before freeing the old
//! array, so a reader never holds freed storage.

use alloc::vec::Vec;
#[cfg(target_os = "none")]
use core::cell::UnsafeCell;
use core::ffi::c_char;
#[cfg(target_os = "none")]
use core::sync::atomic::{AtomicI32, AtomicPtr, AtomicU8, AtomicUsize, Ordering};

use raven_libc_abi::errno::Errno;
use raven_libc_stdlib::env::table::SetenvPlan;
use raven_libc_stdlib::env::{EnvTable, parts};

/// The longest environment array a scan accepts (the old reload's bound).
const MAX_ENTRIES: usize = 65_536;

/// The platform operations behind the environment publication.
///
/// The shell implementation is the real `environ` symbol, the C heap, the registered fork lock
/// and the reader count. The unit tests provide the same seam over a plain pointer slot and a
/// test heap, so the exact publication and lifetime logic runs on the host.
pub(crate) trait EnvPlatform {
    /// The array `environ` currently points at.
    fn published(&self) -> *mut *mut c_char;
    /// Publish `array` as `environ` under a grace period; free the previous array when
    /// `free_old` is set and no reader of its epoch remains.
    fn publish(&self, array: *mut *mut c_char, free_old: bool);
    /// Enter a read epoch and return the array to scan and the epoch slot to leave.
    fn enter_read(&self) -> (*mut *mut c_char, u8);
    /// Leave a read epoch.
    fn leave_read(&self, slot: u8);
    /// Allocate `slots` pointer slots, or `None` when the allocator fails.
    fn allocate(&self, slots: usize) -> Option<*mut *mut c_char>;
    /// Free an array previously returned by [`Self::allocate`].
    fn release(&self, array: *mut *mut c_char);
    /// Take the mutation lock.
    fn lock(&self);
    /// Release the mutation lock.
    fn unlock(&self);
    /// Repair the reader and writer-registration state inherited by a fork child: no reader
    /// from the parent survives in the child, and the gate may have been snapshotted mid
    /// registration (NetBSD `_env.c` read/write ownership; FreeBSD `getenv.c`).
    fn reset_after_fork(&self);
}

/// A name is non-empty and contains no `=` or NUL (A-stdlib-14).
fn valid_name(name: &[u8]) -> Option<&[u8]> {
    if name.is_empty() || name.contains(&b'=') || name.contains(&0) {
        return None;
    }
    Some(name)
}

/// The value of `name` in the published array, FreeBSD `__findenv_environ`.
///
/// # Safety
/// `array` is NULL or a NULL-terminated array of NUL-terminated strings that live for the
/// process (the environment string contract, D-2).
unsafe fn scan(array: *mut *mut c_char, name: &[u8]) -> Option<&'static [u8]> {
    if array.is_null() {
        return None;
    }
    let mut index = 0usize;
    while index < MAX_ENTRIES {
        // SAFETY: the published array is NULL-terminated and its slots are readable.
        let pointer = unsafe { *array.add(index) };
        if pointer.is_null() {
            break;
        }
        // SAFETY: each slot is a NUL-terminated environment string.
        let entry: &'static [u8] = unsafe { crate::ffi::cstr::slice(pointer) };
        if let Some((entry_name, value)) = parts(entry)
            && entry_name == name
        {
            return Some(value);
        }
        index = index.wrapping_add(1);
    }
    None
}

/// `getenv` over the platform's published array.
pub(crate) fn get_with<P: EnvPlatform>(platform: &P, name: &[u8]) -> Option<&'static [u8]> {
    let name = valid_name(name)?;
    let (array, slot) = platform.enter_read();
    // SAFETY: the read epoch keeps the array alive until `leave_read`.
    let result = unsafe { scan(array, name) };
    platform.leave_read(slot);
    result
}

/// `getenv_r` over the platform's published array.
///
/// # Errors
///
/// `ENOENT` for an invalid or absent name, `ERANGE` when `buf` cannot hold the value and its NUL.
pub(crate) fn get_r_with<P: EnvPlatform>(
    platform: &P,
    name: &[u8],
    buf: &mut [u8],
) -> Result<usize, Errno> {
    let Some(name) = valid_name(name) else {
        return Err(errno(raven_libc_abi::errno::ENOENT));
    };
    let (array, slot) = platform.enter_read();
    // SAFETY: the read epoch keeps the array alive until `leave_read`.
    let result = match unsafe { scan(array, name) } {
        Some(value) => {
            let needed = value.len().wrapping_add(1);
            if buf.len() < needed {
                Err(errno(raven_libc_abi::errno::ERANGE))
            } else {
                if let Some(slot) = buf.get_mut(..value.len()) {
                    slot.copy_from_slice(value);
                }
                if let Some(slot) = buf.get_mut(value.len()) {
                    *slot = 0;
                }
                Ok(value.len())
            }
        }
        None => Err(errno(raven_libc_abi::errno::ENOENT)),
    };
    platform.leave_read(slot);
    result
}

/// The mutable table and the published array it reflects.
pub(crate) struct EnvState {
    table: EnvTable,
    token: *mut *mut c_char,
    owned: bool,
    ready: bool,
}

impl EnvState {
    /// An empty table that adopts the program's `environ` on the first mutation.
    pub(crate) const fn new() -> Self {
        Self {
            table: EnvTable::new(),
            token: core::ptr::null_mut(),
            owned: false,
            ready: false,
        }
    }
}

/// Adopt the program's array when it assigned `environ` itself.
fn sync<P: EnvPlatform>(platform: &P, state: &mut EnvState) -> Result<(), Errno> {
    let current = platform.published();
    if state.ready && state.token == current {
        return Ok(());
    }
    let mut entries: Vec<&'static [u8]> = Vec::new();
    if !current.is_null() {
        let mut index = 0usize;
        while index < MAX_ENTRIES {
            // SAFETY: `current` is the program's NULL-terminated array.
            let pointer = unsafe { *current.add(index) };
            if pointer.is_null() {
                break;
            }
            entries
                .try_reserve(1)
                .map_err(|_| errno(raven_libc_abi::errno::ENOMEM))?;
            // SAFETY: each slot is a NUL-terminated string that lives for the process.
            entries.push(unsafe { crate::ffi::cstr::slice(pointer) });
            index = index.wrapping_add(1);
        }
    }
    let mut table = EnvTable::new();
    table.adopt_prepared(entries);
    state.table = table;
    state.token = current;
    state.owned = false;
    state.ready = true;
    Ok(())
}

/// Allocate and fill a new `environ` array for `entries`.
fn build_array<P: EnvPlatform>(
    platform: &P,
    entries: &[&'static [u8]],
    slots: usize,
) -> Result<*mut *mut c_char, Errno> {
    let array = platform
        .allocate(slots)
        .ok_or_else(|| errno(raven_libc_abi::errno::ENOMEM))?;
    for (index, entry) in entries.iter().enumerate() {
        // SAFETY: `array` has `slots` slots and `entries.len() + 1 <= slots`.
        unsafe { *array.add(index) = entry.as_ptr().cast::<c_char>().cast_mut() };
    }
    // SAFETY: the terminator slot is inside the allocation.
    unsafe { *array.add(entries.len()) = core::ptr::null_mut() };
    Ok(array)
}

/// Apply one mutation under the platform lock and publish a complete new array.
fn mutate_with<P, F>(platform: &P, state: &mut EnvState, op: F) -> Result<(), Errno>
where
    P: EnvPlatform,
    F: FnOnce(&mut EnvTable) -> Result<(), Errno>,
{
    platform.lock();
    let result = mutate_locked(platform, state, op);
    platform.unlock();
    result
}

/// Publish `next` and make it the table the following mutations start from.
fn commit_table<P: EnvPlatform>(
    platform: &P,
    state: &mut EnvState,
    next: EnvTable,
) -> Result<(), Errno> {
    let slots = next
        .len()
        .checked_add(1)
        .ok_or_else(|| errno(raven_libc_abi::errno::ENOMEM))?;
    let array = build_array(platform, next.as_slice(), slots)?;
    let old_owned = state.owned;
    platform.publish(array, old_owned);
    state.table = next;
    state.token = array;
    state.owned = true;
    state.ready = true;
    Ok(())
}

fn mutate_locked<P, F>(platform: &P, state: &mut EnvState, op: F) -> Result<(), Errno>
where
    P: EnvPlatform,
    F: FnOnce(&mut EnvTable) -> Result<(), Errno>,
{
    sync(platform, state)?;
    // The mutation is applied to a copy: a failed publication must leave the old environment
    // intact, including the table the next mutation starts from. The copy is a checked
    // allocation, so an exhausted heap returns `ENOMEM` instead of aborting.
    let before = state.table.generation();
    let mut next = state.table.try_clone()?;
    op(&mut next)?;
    if next.generation() == before {
        // The donor deactivates nothing and rebuilds nothing for a no-op mutation.
        return Ok(());
    }
    commit_table(platform, state, next)
}

/// `setenv` without the platform lock. FreeBSD `__setenv` decides reuse before rebuilding
/// `environ`; an unchanged table is never copied or republished.
pub(crate) fn set_with<P: EnvPlatform>(
    platform: &P,
    state: &mut EnvState,
    name: &[u8],
    value: &[u8],
    overwrite: bool,
) -> Result<(), Errno> {
    sync(platform, state)?;
    match state.table.plan_setenv(name, value, overwrite)? {
        SetenvPlan::Unchanged => Ok(()),
        SetenvPlan::Reuse { index } => reuse_entry(state, index, name, value),
        SetenvPlan::Publish { replace, staged } => {
            let mut next = state.table.try_clone()?;
            if replace.is_none() {
                next.reserve_one()?;
            }
            let appended = if replace.is_none() { 1usize } else { 0usize };
            let slots = next
                .len()
                .checked_add(appended)
                .and_then(|sum| sum.checked_add(1))
                .ok_or_else(|| errno(raven_libc_abi::errno::ENOMEM))?;
            // The array is built while the new bytes are still staged: any failure drops the
            // staged allocation instead of retaining it in a transaction that never published.
            let array =
                build_array_planned(platform, next.as_slice(), replace, staged.bytes(), slots)?;
            let leaked = staged.commit();
            next.commit_setenv(replace, leaked, value.len());
            let old_owned = state.owned;
            platform.publish(array, old_owned);
            state.table = next;
            state.token = array;
            state.owned = true;
            state.ready = true;
            Ok(())
        }
    }
}

/// Rewrite an owned entry in place (FreeBSD `__setenv` reuse of a large enough value slot).
fn reuse_entry(state: &mut EnvState, index: usize, name: &[u8], value: &[u8]) -> Result<(), Errno> {
    let Some(entry) = state.table.as_slice().get(index).copied() else {
        return Err(errno(raven_libc_abi::errno::EINVAL));
    };
    let offset = name
        .len()
        .checked_add(1)
        .ok_or_else(|| errno(raven_libc_abi::errno::ENOMEM))?;
    let end = offset
        .checked_add(value.len())
        .ok_or_else(|| errno(raven_libc_abi::errno::ENOMEM))?;
    let length = end
        .checked_add(1)
        .ok_or_else(|| errno(raven_libc_abi::errno::ENOMEM))?;
    // SAFETY: `plan_setenv` selected this entry because `setenv` allocated it with
    // `name.len() + 1 + capacity + 1` bytes and `capacity >= value.len()`. The copy covers the
    // value and writes its NUL inside the same allocation; the published array already points
    // at this address, so no reader can observe a stale pointer.
    unsafe {
        let base = entry.as_ptr().cast_mut();
        core::ptr::copy(value.as_ptr(), base.add(offset), value.len());
        base.add(end).write(0);
    }
    state.table.resize_entry(index, length)
}

/// `build_array` with one staged entry substituted at `replace`, or appended after the list.
fn build_array_planned<P: EnvPlatform>(
    platform: &P,
    entries: &[&'static [u8]],
    replace: Option<usize>,
    staged: &[u8],
    slots: usize,
) -> Result<*mut *mut c_char, Errno> {
    if let Some(index) = replace
        && index >= entries.len()
    {
        return Err(errno(raven_libc_abi::errno::EINVAL));
    }
    let array = platform
        .allocate(slots)
        .ok_or_else(|| errno(raven_libc_abi::errno::ENOMEM))?;
    let mut out = 0usize;
    for (index, entry) in entries.iter().enumerate() {
        let bytes: &[u8] = if replace == Some(index) {
            staged
        } else {
            entry
        };
        // SAFETY: `out` is below `entries.len() + 1`, inside the `slots` allocation.
        unsafe { *array.add(out) = bytes.as_ptr().cast::<c_char>().cast_mut() };
        out = out.wrapping_add(1);
    }
    if replace.is_none() {
        // SAFETY: the caller reserved one slot for the appended entry.
        unsafe { *array.add(out) = staged.as_ptr().cast::<c_char>().cast_mut() };
        out = out.wrapping_add(1);
    }
    // SAFETY: the terminator slot is the last one inside the allocation.
    unsafe { *array.add(out) = core::ptr::null_mut() };
    Ok(array)
}

/// `unsetenv` without the platform lock; a missing name is a donor no-op.
pub(crate) fn unset_with<P: EnvPlatform>(
    platform: &P,
    state: &mut EnvState,
    name: &[u8],
) -> Result<(), Errno> {
    sync(platform, state)?;
    if !state.table.unsetenv_changes(name)? {
        return Ok(());
    }
    mutate_locked(platform, state, |table| table.unsetenv(name))
}

/// `putenv` without the platform lock; removing a missing name is a donor no-op.
fn put_with<P: EnvPlatform>(
    platform: &P,
    state: &mut EnvState,
    pointer: *mut c_char,
) -> Result<(), Errno> {
    // SAFETY: the caller's NUL-terminated string contract.
    let bytes = unsafe { crate::ffi::cstr::slice(pointer) };
    // SAFETY: POSIX `putenv` keeps the caller's storage for the life of the process.
    let leaked: &'static [u8] = unsafe { core::slice::from_raw_parts(bytes.as_ptr(), bytes.len()) };
    sync(platform, state)?;
    if !state.table.putenv_changes(leaked)? {
        return Ok(());
    }
    mutate_locked(platform, state, |table| table.putenv(leaked))
}

/// `clearenv` without the platform lock; an empty table is a donor no-op.
fn clear_with<P: EnvPlatform>(platform: &P, state: &mut EnvState) -> Result<(), Errno> {
    sync(platform, state)?;
    if state.table.is_empty() {
        return Ok(());
    }
    mutate_locked(platform, state, |table| {
        table.clearenv();
        Ok(())
    })
}

/// The real shell platform.
#[cfg(target_os = "none")]
struct ShellEnv;

#[cfg(target_os = "none")]
impl EnvPlatform for ShellEnv {
    fn published(&self) -> *mut *mut c_char {
        // SAFETY: `environ` is one aligned pointer slot for the process lifetime.
        unsafe { AtomicPtr::from_ptr(&raw mut crate::stdlib::environ::environ) }
            .load(Ordering::Acquire)
    }

    fn publish(&self, array: *mut *mut c_char, free_old: bool) {
        let old_slot = current_slot();
        // Odd epoch: readers starting now wait; readers already in `old_slot` are visible.
        EPOCH.fetch_add(1, Ordering::AcqRel);
        // SAFETY: as above.
        let old = unsafe { AtomicPtr::from_ptr(&raw mut crate::stdlib::environ::environ) }
            .swap(array, Ordering::AcqRel);
        // Even epoch: new readers use the new array and the other slot.
        EPOCH.fetch_add(1, Ordering::AcqRel);
        if free_old && !old.is_null() {
            while readers(old_slot).load(Ordering::SeqCst) != 0 {
                core::hint::spin_loop();
            }
            self.release(old);
        }
    }

    fn enter_read(&self) -> (*mut *mut c_char, u8) {
        loop {
            let epoch = EPOCH.load(Ordering::Acquire);
            if epoch & 1 != 0 {
                core::hint::spin_loop();
                continue;
            }
            let slot = segment(epoch);
            readers(slot).fetch_add(1, Ordering::AcqRel);
            if EPOCH.load(Ordering::Acquire) == epoch {
                return (self.published(), slot);
            }
            readers(slot).fetch_sub(1, Ordering::Release);
        }
    }

    fn leave_read(&self, slot: u8) {
        readers(slot).fetch_sub(1, Ordering::Release);
    }

    fn allocate(&self, slots: usize) -> Option<*mut *mut c_char> {
        let bytes = slots.checked_mul(core::mem::size_of::<*mut c_char>())?;
        // SAFETY: the shell allocator returns `bytes` writable bytes or NULL.
        let pointer = unsafe { crate::malloc::abi_alloc(bytes) } as *mut *mut c_char;
        if pointer.is_null() {
            None
        } else {
            Some(pointer)
        }
    }

    fn release(&self, array: *mut *mut c_char) {
        // SAFETY: `array` came from `allocate` and no reader of its epoch remains.
        unsafe { crate::malloc::free::free(array.cast::<core::ffi::c_void>()) };
    }

    fn lock(&self) {
        register_gate();
        // A fork child has one thread; a lock word inherited from a parent thread that was
        // mutating at fork time must not park the survivor. `fork_child` zeroes registered
        // words; this clear covers a fork that raced the one-time registration.
        if raven_libc_thread::state_probe::threads() == 1 {
            GATE.store(0, Ordering::Release);
        }
        let kernel = raven_libc_thread::raw::SysKernel::new();
        raven_libc_thread::sync::lock::lock(&kernel, &GATE);
    }

    fn unlock(&self) {
        let kernel = raven_libc_thread::raw::SysKernel::new();
        raven_libc_thread::sync::lock::unlock(&kernel, &GATE);
    }

    fn reset_after_fork(&self) {
        // The child has one thread: readers counted by the parent cannot still be inside a
        // scan, and both epoch segments are retired together. The gate word is re-initialised
        // and its one-time registration settled, so the next mutation does not wait for a
        // writer or registrant that does not exist in the child.
        EPOCH.store(0, Ordering::Release);
        READERS_A.store(0, Ordering::Release);
        READERS_B.store(0, Ordering::Release);
        GATE.store(0, Ordering::Release);
        GATE_STATE.store(GATE_REGISTERED, Ordering::Release);
    }
}

/// The read epoch: even when stable, odd while a publication swaps the array. Readers in the
/// retiring segment are counted so the publisher frees the old array without waiting for new
/// readers, which use the other segment.
#[cfg(target_os = "none")]
static EPOCH: AtomicUsize = AtomicUsize::new(0);
#[cfg(target_os = "none")]
static READERS_A: AtomicUsize = AtomicUsize::new(0);
#[cfg(target_os = "none")]
static READERS_B: AtomicUsize = AtomicUsize::new(0);

#[cfg(target_os = "none")]
fn segment(epoch: usize) -> u8 {
    ((epoch >> 1) & 1) as u8
}

#[cfg(target_os = "none")]
fn current_slot() -> u8 {
    segment(EPOCH.load(Ordering::Acquire))
}

#[cfg(target_os = "none")]
fn readers(slot: u8) -> &'static AtomicUsize {
    if slot == 0 { &READERS_A } else { &READERS_B }
}

/// The mutation lock, registered with the fork lock registry so the child repairs it.
#[cfg(target_os = "none")]
static GATE: AtomicI32 = AtomicI32::new(0);
#[cfg(target_os = "none")]
const GATE_UNREGISTERED: u8 = 0;
#[cfg(target_os = "none")]
const GATE_REGISTERING: u8 = 1;
#[cfg(target_os = "none")]
const GATE_REGISTERED: u8 = 2;
#[cfg(target_os = "none")]
static GATE_STATE: AtomicU8 = AtomicU8::new(GATE_UNREGISTERED);

/// Register [`GATE`] exactly once, before it can be taken by `fork`.
#[cfg(target_os = "none")]
fn register_gate() {
    match GATE_STATE.compare_exchange(
        GATE_UNREGISTERED,
        GATE_REGISTERING,
        Ordering::AcqRel,
        Ordering::Acquire,
    ) {
        Ok(_) => {
            raven_libc_thread::fork::register_lock(&GATE, raven_libc_thread::sync::rank::SUBSYSTEM);
            GATE_STATE.store(GATE_REGISTERED, Ordering::Release);
        }
        Err(GATE_REGISTERING) => {
            while GATE_STATE.load(Ordering::Acquire) != GATE_REGISTERED {
                core::hint::spin_loop();
            }
        }
        Err(_) => {}
    }
}

#[cfg(target_os = "none")]
struct EnvCell(UnsafeCell<EnvState>);

#[cfg(target_os = "none")]
// SAFETY: all access to STATE's mutable environment is serialized by GATE;
// register_gate also makes fork take the same lock before copying this state.
unsafe impl Sync for EnvCell {}

#[cfg(target_os = "none")]
static STATE: EnvCell = EnvCell(UnsafeCell::new(EnvState::new()));

#[cfg(target_os = "none")]
fn shell() -> &'static ShellEnv {
    static SHELL: ShellEnv = ShellEnv;
    &SHELL
}

#[cfg(target_os = "none")]
fn with_state<R>(f: impl FnOnce(&ShellEnv, &mut EnvState) -> R) -> R {
    let platform = shell();
    platform.lock();
    // SAFETY: the mutation lock serialises every access to the cell and it is never moved.
    let state = unsafe { &mut *STATE.0.get() };
    let result = f(platform, state);
    platform.unlock();
    result
}

/// Repair the environment reader state in the fork child (S888). The child has one thread and
/// no reader left in either epoch segment; the writer gate may also have been snapshotted
/// between its registration transitions.
#[cfg(target_os = "none")]
pub(crate) fn reset_after_fork() {
    shell().reset_after_fork();
}

/// `getenv`: the value slice, or `None`.
#[cfg(target_os = "none")]
pub(crate) fn get(name: &[u8]) -> Option<&'static [u8]> {
    get_with(shell(), name)
}

/// `getenv_r`: copy the value and its NUL into `buf`.
///
/// # Errors
///
/// `ENOENT`/`ERANGE` as [`get_r_with`].
#[cfg(target_os = "none")]
pub(crate) fn get_r(name: &[u8], buf: &mut [u8]) -> Result<usize, Errno> {
    get_r_with(shell(), name, buf)
}

/// `secure_getenv`: the value slice only for a process that is not secure (S882 L-02).
#[cfg(target_os = "none")]
pub(crate) fn secure(name: &[u8]) -> Option<&'static [u8]> {
    if raven_libc_stdlib::env::at_secure() {
        None
    } else {
        get(name)
    }
}

/// `setenv` plus the array publication.
#[cfg(target_os = "none")]
pub(crate) fn set(name: &[u8], value: &[u8], overwrite: bool) -> Result<(), Errno> {
    with_state(|platform, state| set_with(platform, state, name, value, overwrite))
}

/// `putenv` plus the array publication; the caller's storage stays the value (POSIX).
#[cfg(target_os = "none")]
pub(crate) fn put(pointer: *mut c_char) -> Result<(), Errno> {
    with_state(|platform, state| put_with(platform, state, pointer))
}

/// `unsetenv` plus the array publication.
#[cfg(target_os = "none")]
pub(crate) fn unset(name: &[u8]) -> Result<(), Errno> {
    with_state(|platform, state| unset_with(platform, state, name))
}

/// `clearenv` plus the array publication.
#[cfg(target_os = "none")]
pub(crate) fn clear() -> Result<(), Errno> {
    with_state(|platform, state| clear_with(platform, state))
}

fn errno(value: i32) -> Errno {
    Errno(value as u16)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
#[path = "env_support_ut.rs"]
mod tests;
