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

use raven_abi::errno::Errno;
use raven_abi::types::futex;
use raven_usercopy::{UserSlice, is_user_address};
use spin::Mutex;

use crate::memory::root_lifecycle::ROOT_LIFECYCLE;
use crate::process::{self, Process};
use crate::sched;
use crate::usercopy::{copy_from_user, copy_to_user};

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
/// One target borrow and one stable mapping-identity snapshot span all registered lists and
/// waiter wakes. Owner destruction may publish retirement intent concurrently, but the admitted
/// borrower remains protected until every list has been processed and the temporary root has
/// been restored. Shared futex keys are resolved from the retained snapshot, not by relocking the
/// process address-space slot that destruction may already have removed.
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
    /// `None` when this process no longer owns the borrowed root and the retained snapshot is
    /// authoritative.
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

    fn read_u32(&self, address: u64) -> Result<u32, Errno> {
        let mut bytes = [0u8; 4];
        self.read_bytes(address, &mut bytes)?;
        Ok(u32::from_ne_bytes(bytes))
    }

    fn write_u32_and_wake(&self, address: u64, value: u32, max: usize) -> Result<(), Errno> {
        // Resolve and pin the mapping now visible in the installed root. The address-space
        // lock is released before usercopy so external unmap/shootdown and the table-reader
        // path can progress; a second resolution after the write catches same-VA replacement
        // and wakes both candidate keys.
        let pin = self.pin_current_key(address)?;
        let key = pin
            .as_ref()
            .and_then(crate::memory::uspace::FutexKeyPin::key)
            .or_else(|| self.snapshot.futex_key(address).ok());
        copy_to_user(UserSlice::new(address, 4)?, &value.to_ne_bytes())?;
        let mut replacement_key = None;
        let mut replacement_pin = None;
        if pin.is_some()
            && let Ok(Some(after)) = self.pin_current_key(address)
        {
            if let Some(after_key) = after.key()
                && Some(after_key) != key
            {
                replacement_key = Some(after_key);
            }
            replacement_pin = Some(after);
        }
        if let Some((space, key)) = key {
            let _ = crate::syscall::futex::wake_resolved(space, key, max);
        }
        if let Some(replacement) = replacement_key {
            let _ = crate::syscall::futex::wake_resolved(replacement.0, replacement.1, max);
        }
        drop(replacement_pin);
        drop(pin);
        Ok(())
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
        let word = walker.read_u32(address)?;
        let word = (word & !futex::OWNER_TID) | futex::OWNER_DIED;
        walker.write_u32_and_wake(address, word, 1)?;
        next = following;
        count = count.saturating_add(1);
    }
    Ok(())
}

const _: () = assert!(HEAD_SIZE == 24);
const _: () = assert!(MAX_ENTRIES == 2048);
