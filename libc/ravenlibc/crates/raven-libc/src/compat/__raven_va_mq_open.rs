// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `mq_open` and the process-local registry of open queue descriptions.
//!
//! POSIX leaves `mqd_t` implementation-defined; Raven returns the public queue-file descriptor,
//! exactly like the FreeBSD donor returns its `mqfs` file descriptor. The registry keeps the
//! per-open state (requested access, `O_NONBLOCK`, geometry) keyed by that descriptor.

use alloc::sync::Arc;
use core::cell::UnsafeCell;
use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::{AtomicBool, Ordering};

use raven_libc_abi::errno::Errno;
use raven_libc_abi::fcntl::O_CREAT;
use raven_libc_ipc::mqueue;

#[cfg(target_os = "none")]
use crate::stdio::va::{List, reader};
#[cfg(target_os = "none")]
use crate::va::VaReader;

use super::fail;

#[path = "mq_state.rs"]
pub(crate) mod state;

struct Global(UnsafeCell<Option<state::Registry>>);

// SAFETY: every access goes through `with_registry`, which holds `REGISTRY_LOCK` and creates
// the only live `&mut` to the cell.
unsafe impl Sync for Global {}

static REGISTRY: Global = Global(UnsafeCell::new(None));
static REGISTRY_LOCK: AtomicBool = AtomicBool::new(false);

/// Releases the registry lock on every return path.
struct RegistryGuard;

impl Drop for RegistryGuard {
    fn drop(&mut self) {
        REGISTRY_LOCK.store(false, Ordering::Release);
    }
}

/// Run `operation` with the process registry.
pub(crate) fn with_registry<T>(operation: impl FnOnce(&mut state::Registry) -> T) -> T {
    while REGISTRY_LOCK.swap(true, Ordering::Acquire) {
        core::hint::spin_loop();
    }
    let _guard = RegistryGuard;
    // SAFETY: the lock is held, so this is the only live reference to the cell.
    let slot = unsafe { &mut *REGISTRY.0.get() };
    let registry = slot.get_or_insert_with(state::Registry::default);
    operation(registry)
}

/// The open description for one `mqd_t`, if it is still the same open file description.
pub(crate) fn queue(mqd: c_int) -> Option<Arc<state::Queue>> {
    with_registry(|registry| registry.get(mqd))
}

/// Remove the open description for `mqd_t`, if present.
pub(crate) fn forget(mqd: c_int) -> Option<Arc<state::Queue>> {
    with_registry(|registry| registry.remove(mqd))
}

/// The open description, after checking that `mqd_t` still names the same description.
pub(crate) fn checked_queue(mqd: c_int) -> Result<Arc<state::Queue>, raven_abi::errno::Errno> {
    let description = queue(mqd).ok_or(raven_abi::errno::Errno::EBADF)?;
    description.matches(crate::ffi::platform::global(), mqd)?;
    Ok(description)
}

/// Report one platform error as `-1` with `errno` set.
pub(crate) fn platform_fail(error: raven_abi::errno::Errno) -> c_int {
    fail(Errno::from_generated(i32::from(error.0)))
}

/// Read one caller `struct mq_attr` (eight C `long` words).
///
/// # Safety
/// `pointer` is a live readable `struct mq_attr`.
pub(crate) unsafe fn read_attr(pointer: *const c_void) -> state::Attr {
    // SAFETY: the caller's C struct is eight `long` words; the unaligned read accepts any
    // caller alignment.
    let words = unsafe { core::ptr::read_unaligned(pointer.cast::<[i64; 8]>()) };
    state::Attr::from_words(words)
}

/// Write one caller `struct mq_attr`.
///
/// # Safety
/// `pointer` is a live writable `struct mq_attr`.
pub(crate) unsafe fn write_attr(pointer: *mut c_void, attr: state::Attr) {
    let words = attr.to_words();
    // SAFETY: the caller's C struct is eight `long` words; the unaligned write accepts any
    // caller alignment.
    unsafe { core::ptr::write_unaligned(pointer.cast::<[i64; 8]>(), words) };
}

#[cfg(target_os = "none")]
crate::raven_variadic!(
    prefix: "",
    export: "mq_open",
    target: __raven_va_mq_open,
    named: 2
);

/// The variadic target: `mq_open(name, flags, mode, attr)`.
///
/// The mode and attribute are read only when `O_CREAT` is present, as the donor does.
///
/// # Safety
/// `name` is a NUL-terminated string; the trampoline built `list`.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __raven_va_mq_open(
    name: *const c_char,
    flags: c_int,
    list: *mut List,
) -> c_int {
    if name.is_null() {
        return fail(Errno::from_generated(raven_libc_abi::errno::EINVAL));
    }
    let mut mode = 0u32;
    let mut attr = None;
    if flags & O_CREAT != 0 {
        // SAFETY: the trampoline's list is valid for the call.
        let mut values = unsafe { reader(list) };
        mode = values.next_u64() as u32;
        let pointer = values.next_u64() as *const [i64; 8];
        if !pointer.is_null() {
            // SAFETY: the caller passes a live `struct mq_attr` of eight `long` words.
            let words = unsafe { core::ptr::read_unaligned(pointer) };
            attr = Some(state::Attr::from_words(words));
        }
    }
    // SAFETY: the caller supplies a NUL-terminated name.
    let bytes = unsafe { crate::ffi::cstr::slice(name) };
    let platform = crate::ffi::platform::global();
    match state::open(platform, bytes, flags, mode, attr) {
        Ok((fd, queue)) => {
            let _ = with_registry(|registry| registry.insert(queue));
            fd
        }
        Err(error) => fail(Errno::from_generated(i32::from(error.0))),
    }
}
