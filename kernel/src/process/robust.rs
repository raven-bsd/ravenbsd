// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Per-thread robust futex lists (PG-5).
//!
//! `ROBUST_LIST_SET` registers a Linux `robust_list_head` per thread. At thread
//! exit, process exit and `PROC_TERMINATE` the kernel walks the circular list
//! through usercopy, bounded to 2048 entries: it sets `OWNER_DIED`, clears the
//! owner tid and wakes one waiter on the futex word. A fault is reported to the
//! caller; it never reads kernel memory and never panics.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use raven_abi::errno::Errno;
use raven_abi::types::futex;
use raven_usercopy::{UserSlice, is_user_address};
use spin::Mutex;

use crate::memory::root_lifecycle::ROOT_LIFECYCLE;
use crate::process::{self, Process};
use crate::sched;
use crate::usercopy::copy_from_user;

/// Linux `struct robust_list_head` size on the 64-bit ABI.
pub const HEAD_SIZE: usize = 24;
/// Maximum entries examined by one walk.
pub const MAX_ENTRIES: usize = 2048;

struct Entry {
    process_id: u64,
    thread_id: u64,
    head: u64,
    len: u64,
}

static LISTS: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

static BIND_MISS_PAUSE_ARMED: AtomicBool = AtomicBool::new(false);
static BIND_MISS_PAUSE_REACHED: AtomicBool = AtomicBool::new(false);
static BIND_MISS_PAUSE_RELEASE: AtomicBool = AtomicBool::new(false);

/// Selftest hook: pause the next detached lookup miss before its retirement-state decision.
#[allow(dead_code)]
pub(crate) fn arm_bind_miss_pause() {
    BIND_MISS_PAUSE_REACHED.store(false, Ordering::SeqCst);
    BIND_MISS_PAUSE_RELEASE.store(false, Ordering::SeqCst);
    BIND_MISS_PAUSE_ARMED.store(true, Ordering::SeqCst);
}

/// True once the armed detached lookup-miss boundary was reached.
#[allow(dead_code)]
pub(crate) fn bind_miss_pause_reached() -> bool {
    BIND_MISS_PAUSE_REACHED.load(Ordering::Acquire)
}

/// Release a paused detached lookup-miss boundary.
#[allow(dead_code)]
pub(crate) fn release_bind_miss_pause() {
    BIND_MISS_PAUSE_RELEASE.store(true, Ordering::SeqCst);
}

/// Clear the detached lookup-miss pause after a fixture completes or aborts.
#[allow(dead_code)]
pub(crate) fn disarm_bind_miss_pause() {
    BIND_MISS_PAUSE_ARMED.store(false, Ordering::SeqCst);
    BIND_MISS_PAUSE_RELEASE.store(true, Ordering::SeqCst);
    BIND_MISS_PAUSE_REACHED.store(false, Ordering::SeqCst);
}

fn bind_miss_pause_point() {
    if !BIND_MISS_PAUSE_ARMED.swap(false, Ordering::AcqRel) {
        return;
    }
    BIND_MISS_PAUSE_REACHED.store(true, Ordering::Release);
    while !BIND_MISS_PAUSE_RELEASE.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
}

static WORD_PAUSE_ARMED: AtomicBool = AtomicBool::new(false);
static WORD_PAUSE_REACHED: AtomicBool = AtomicBool::new(false);
static WORD_PAUSE_RELEASE: AtomicBool = AtomicBool::new(false);

/// Selftest hook: pause the next robust owner-death word operation after its read.
#[allow(dead_code)]
pub(crate) fn arm_word_access_pause() {
    WORD_PAUSE_REACHED.store(false, Ordering::SeqCst);
    WORD_PAUSE_RELEASE.store(false, Ordering::SeqCst);
    WORD_PAUSE_ARMED.store(true, Ordering::SeqCst);
}

/// True once the armed word-access boundary was reached.
#[allow(dead_code)]
pub(crate) fn word_access_pause_reached() -> bool {
    WORD_PAUSE_REACHED.load(Ordering::Acquire)
}

/// Release a paused word-access boundary.
#[allow(dead_code)]
pub(crate) fn release_word_access_pause() {
    WORD_PAUSE_RELEASE.store(true, Ordering::SeqCst);
}

/// Clear the word-access pause after a fixture completes or aborts.
#[allow(dead_code)]
pub(crate) fn disarm_word_access_pause() {
    WORD_PAUSE_ARMED.store(false, Ordering::SeqCst);
    WORD_PAUSE_RELEASE.store(true, Ordering::SeqCst);
    WORD_PAUSE_REACHED.store(false, Ordering::SeqCst);
}

fn word_access_pause_point() {
    if !WORD_PAUSE_ARMED.swap(false, Ordering::AcqRel) {
        return;
    }
    WORD_PAUSE_REACHED.store(true, Ordering::Release);
    #[cfg(target_arch = "aarch64")]
    let saved_daif: u64;
    #[cfg(target_arch = "aarch64")]
    // SAFETY: the selftest pause runs under the scheduler critical section; temporarily enabling
    // IRQ delivery lets a targeted TLB shootdown SGI acknowledge while the root is installed.
    // The saved DAIF is restored before returning into the word operation.
    unsafe {
        core::arch::asm!(
            "mrs {}, daif",
            "msr daifclr, #2",
            out(reg) saved_daif,
            options(nomem, nostack, preserves_flags),
        );
    }
    while !WORD_PAUSE_RELEASE.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    #[cfg(target_arch = "aarch64")]
    // SAFETY: restore the exact DAIF captured above on the same CPU.
    unsafe {
        core::arch::asm!(
            "msr daif, {}",
            in(reg) saved_daif,
            options(nomem, nostack, preserves_flags),
        );
    }
}

/// `ROBUST_LIST_SET(head, len)` for the calling thread.
pub fn set(head: u64, len: u64) -> Result<(), Errno> {
    let thread = sched::current_thread().ok_or(Errno::ESRCH)?;
    let process = process::current().ok_or(Errno::ESRCH)?;
    if head == 0 {
        if len != 0 {
            return Err(Errno::EINVAL);
        }
        remove_thread(thread.id);
        return Ok(());
    }
    if len != HEAD_SIZE as u64 || head & 7 != 0 || !is_user_address(head) {
        return Err(Errno::EINVAL);
    }
    UserSlice::new(head, HEAD_SIZE as u64).map_err(|_| Errno::EINVAL)?;
    let mut lists = LISTS.lock();
    lists.retain(|entry| entry.thread_id != thread.id);
    lists.push(Entry {
        process_id: process.id,
        thread_id: thread.id,
        head,
        len,
    });
    Ok(())
}

/// Register one robust-list entry for a named process without requiring that process to be
/// current. Selftest-only support for walking a dedicated target address space.
#[allow(dead_code)]
pub(crate) fn register_for_selftest(
    process_id: u64,
    thread_id: u64,
    head: u64,
    len: u64,
) -> Result<(), Errno> {
    if head == 0 || len != HEAD_SIZE as u64 || head & 7 != 0 || !is_user_address(head) {
        return Err(Errno::EINVAL);
    }
    UserSlice::new(head, len).map_err(|_| Errno::EINVAL)?;
    let mut lists = LISTS.lock();
    lists.retain(|entry| entry.thread_id != thread_id);
    lists.push(Entry {
        process_id,
        thread_id,
        head,
        len,
    });
    Ok(())
}

fn remove_thread(thread_id: u64) {
    LISTS.lock().retain(|entry| entry.thread_id != thread_id);
}

fn take_thread(thread_id: u64) -> Option<Entry> {
    let mut lists = LISTS.lock();
    lists
        .iter()
        .position(|entry| entry.thread_id == thread_id)
        .map(|index| lists.remove(index))
}

fn take_process(process_id: u64) -> Option<Entry> {
    let mut lists = LISTS.lock();
    lists
        .iter()
        .position(|entry| entry.process_id == process_id)
        .map(|index| lists.remove(index))
}

fn has_process_entries(process_id: u64) -> bool {
    LISTS
        .lock()
        .iter()
        .any(|entry| entry.process_id == process_id)
}

fn clear_process_entries(process_id: u64) {
    LISTS.lock().retain(|entry| entry.process_id != process_id);
}

/// Walk the calling thread's robust list, then drop its registration.
///
/// The current root is borrowed and the mapping identity is captured under the address-space
/// lock before the first user access so an external destroyer cannot retire the mappings or make
/// shared futex keys unresolvable underneath this walk.
pub fn walk_thread() -> Result<(), Errno> {
    let Some(thread) = sched::current_thread() else {
        return Ok(());
    };
    let Some(entry) = take_thread(thread.id) else {
        return Ok(());
    };
    let process = process::current().ok_or(Errno::ESRCH)?;
    let cpu = crate::sched::smp::percpu::this_cpu();
    let backing = crate::memory::uspace::backing_lifecycle();
    let prepared = {
        let guard = process.address_space.lock();
        let Some(space) = guard.as_ref() else {
            return Ok(());
        };
        let Some((root, incarnation)) = ROOT_LIFECYCLE.current_binding(cpu) else {
            return Ok(());
        };
        let Some(borrow) = ROOT_LIFECYCLE.borrow_root(root, incarnation) else {
            return Ok(());
        };
        let Some(identity) = space.futex_identity_snapshot(process.id) else {
            return Ok(());
        };
        Some((borrow, identity))
    };
    drop(backing);
    let Some((_borrow, identity)) = prepared else {
        return Ok(());
    };
    let walker = RobustWalker {
        process: &process,
        snapshot: &identity,
    };
    walk_entry(&walker, entry.head, entry.len)
}

/// Walk every registered robust list of `process` (process termination).
///
/// One target borrow and one retained owner snapshot span all registered lists and waiter wakes.
/// Owner destruction may publish retirement intent concurrently, but the admitted borrower remains
/// protected until every list has been processed and the temporary root has been restored. Each
/// word resolves the actual mapping of the borrowed root through the live slot or the detached
/// mapping table published by destruction, never a stale initial key.
pub fn walk_process(process: &Arc<Process>) {
    if !has_process_entries(process.id) {
        return;
    }
    let backing = crate::memory::uspace::backing_lifecycle();
    let prepared = {
        let guard = process.address_space.lock();
        let Some(space) = guard.as_ref() else {
            clear_process_entries(process.id);
            return;
        };
        let Some(borrow) = ROOT_LIFECYCLE.borrow_root(space.root().0, space.root_incarnation())
        else {
            clear_process_entries(process.id);
            return;
        };
        let Some(identity) = space.futex_identity_snapshot(process.id) else {
            clear_process_entries(process.id);
            return;
        };
        Some((borrow, identity))
    };
    drop(backing);
    let Some((target_borrow, identity)) = prepared else {
        return;
    };
    let process_id = process.id;
    let ran = crate::memory::uspace::with_borrowed_user_root(target_borrow, || {
        let walker = RobustWalker {
            process,
            snapshot: &identity,
        };
        while let Some(entry) = take_process(process_id) {
            let _ = walk_entry(&walker, entry.head, entry.len);
        }
    });
    if ran.is_none() {
        clear_process_entries(process_id);
    }
}

struct RobustWalker<'a> {
    process: &'a Arc<Process>,
    snapshot: &'a crate::memory::uspace::FutexIdentitySnapshot,
}

impl RobustWalker<'_> {
    /// Resolve the current mapping identity under the backing reader/slot locks, or return
    /// `None` when this process no longer owns the borrowed root.
    fn pin_current_key(
        &self,
        address: u64,
    ) -> Result<Option<crate::memory::uspace::FutexKeyPin>, Errno> {
        let _backing = crate::memory::uspace::backing_lifecycle();
        let guard = self.process.address_space.lock();
        let Some(space) = guard.as_ref() else {
            return Ok(None);
        };
        if space.root().0 != self.snapshot.root()
            || space.root_incarnation() != self.snapshot.incarnation()
        {
            return Ok(None);
        }
        space
            .pin_futex_key(address, self.snapshot.process_id())
            .map(Some)
    }

    /// Bind one user word to the actual mapping of the borrowed root. A detached root resolves
    /// through the destruction owner's published mapping table; the caller spins briefly while a
    /// just-taken slot has not reached that publication point.
    fn bind_word(&self, address: u64) -> Result<crate::memory::uspace::FutexWordBinding, Errno> {
        loop {
            let attached = {
                let _backing = crate::memory::uspace::backing_lifecycle();
                let mut guard = self.process.address_space.lock();
                if let Some(space) = guard.as_mut()
                    && space.root().0 == self.snapshot.root()
                    && space.root_incarnation() == self.snapshot.incarnation()
                {
                    Some(space.bind_futex_word(address, self.snapshot.process_id())?)
                } else {
                    None
                }
            };
            if let Some(binding) = attached {
                return Ok(binding);
            }
            let detached = {
                let _backing = crate::memory::uspace::backing_lifecycle();
                crate::memory::uspace::bind_detached_futex_word(
                    self.snapshot.root(),
                    self.snapshot.incarnation(),
                    address,
                    self.snapshot.process_id(),
                )?
            };
            if let Some(binding) = detached {
                return Ok(binding);
            }
            bind_miss_pause_point();
            if !ROOT_LIFECYCLE.validate_binding(self.snapshot.root(), self.snapshot.incarnation())
                || ROOT_LIFECYCLE.is_retiring(self.snapshot.incarnation())
            {
                // Publication precedes the retirement marker. A lookup that missed just before
                // publication releases the table lock before this decision, so repeat the lookup
                // after observing retirement before treating absence as final.
                let detached = {
                    let _backing = crate::memory::uspace::backing_lifecycle();
                    crate::memory::uspace::bind_detached_futex_word(
                        self.snapshot.root(),
                        self.snapshot.incarnation(),
                        address,
                        self.snapshot.process_id(),
                    )?
                };
                if let Some(binding) = detached {
                    return Ok(binding);
                }
                return Err(Errno::EFAULT);
            }
            core::hint::spin_loop();
        }
    }

    /// Commit the owner-death word only when the mapping bound for the read is still current.
    fn commit_word(
        &self,
        binding: &crate::memory::uspace::FutexWordBinding,
        address: u64,
        value: u32,
    ) -> Result<bool, Errno> {
        if binding.is_detached() {
            let _backing = crate::memory::uspace::backing_lifecycle();
            crate::memory::uspace::commit_detached_futex_word(binding, address, value)?;
            return Ok(true);
        }
        let _backing = crate::memory::uspace::backing_lifecycle();
        let mut guard = self.process.address_space.lock();
        let Some(space) = guard.as_mut() else {
            return Ok(false);
        };
        match space.commit_futex_word(binding, address, value)? {
            crate::memory::uspace::FutexWordCommit::Written => Ok(true),
            crate::memory::uspace::FutexWordCommit::Changed => Ok(false),
        }
    }

    fn read_bytes(&self, address: u64, out: &mut [u8]) -> Result<(), Errno> {
        let _pin = self.pin_current_key(address)?;
        let slice = UserSlice::new(address, out.len() as u64)?;
        copy_from_user(out, slice)
    }

    fn read_u64(&self, address: u64) -> Result<u64, Errno> {
        let mut bytes = [0u8; 8];
        self.read_bytes(address, &mut bytes)?;
        Ok(u64::from_ne_bytes(bytes))
    }

    fn read_i64(&self, address: u64) -> Result<i64, Errno> {
        let mut bytes = [0u8; 8];
        self.read_bytes(address, &mut bytes)?;
        Ok(i64::from_ne_bytes(bytes))
    }

    /// Common owner-death word operation used by both thread and process walks.
    ///
    /// Bind the actual mapping, read the word through usercopy (preserving external unmap,
    /// shootdown and table-reader progress), then commit the update only if the mapping bound
    /// for the read is still current. A replacement at the read/write boundary retries against
    /// the new mapping so flags from the old object are never applied to the new one, and the
    /// wake key is the key of the mapping that was actually written.
    fn owner_died_and_wake(&self, address: u64, max: usize) -> Result<(), Errno> {
        loop {
            let binding = self.bind_word(address)?;
            let mut bytes = [0u8; 4];
            copy_from_user(&mut bytes, UserSlice::new(address, 4)?)?;
            word_access_pause_point();
            let word = u32::from_ne_bytes(bytes);
            let updated = (word & !futex::OWNER_TID) | futex::OWNER_DIED;
            if !self.commit_word(&binding, address, updated)? {
                continue;
            }
            if let Some((space, key)) = binding.key() {
                let _ = crate::syscall::futex::wake_resolved(space, key, max);
            }
            return Ok(());
        }
    }
}

fn walk_entry(walker: &RobustWalker<'_>, head: u64, _len: u64) -> Result<(), Errno> {
    let offset = walker.read_i64(head.checked_add(8).ok_or(Errno::EFAULT)?)?;
    let mut next = walker.read_u64(head)?;
    let mut count = 0usize;
    while next != head && count < MAX_ENTRIES {
        if next == 0 || next & 7 != 0 || !is_user_address(next) {
            return Err(Errno::EINVAL);
        }
        let following = walker.read_u64(next)?;
        let address = (next as i64).checked_add(offset).ok_or(Errno::EFAULT)? as u64;
        if address & 3 != 0 || !is_user_address(address) {
            return Err(Errno::EINVAL);
        }
        walker.owner_died_and_wake(address, 1)?;
        next = following;
        count = count.saturating_add(1);
    }
    Ok(())
}

const _: () = assert!(HEAD_SIZE == 24);
const _: () = assert!(MAX_ENTRIES == 2048);
