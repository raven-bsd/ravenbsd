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
    lists.retain(|entry| entry.process_id != process_id);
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

/// Walk the calling thread's robust list, then drop its registration.
///
/// The current root is borrowed before the first user access so an external destroyer cannot
/// retire the mappings underneath this walk even if the thread is concurrently leaving.
pub fn walk_thread() -> Result<(), Errno> {
    let Some(thread) = sched::current_thread() else {
        return Ok(());
    };
    let Some(entry) = take_thread(thread.id) else {
        return Ok(());
    };
    let process = process::current().ok_or(Errno::ESRCH)?;
    let cpu = crate::sched::smp::percpu::this_cpu();
    let Some((root, incarnation)) = ROOT_LIFECYCLE.current_binding(cpu) else {
        return Ok(());
    };
    let Some(_borrow) = ROOT_LIFECYCLE.borrow_root(root, incarnation) else {
        return Ok(());
    };
    walk_entry(entry.head, entry.len, &process)
}

/// Walk every registered robust list of `process` (process termination).
///
/// The target root is borrowed under the address-space lock before the lock is released. The
/// temporary installation then routes through the full root activation, publication and
/// restoration protocol, holding both the borrowed target and the saved caller root until the
/// temporary switch is fully restored. Faults stop the walk and are ignored because the process
/// is already terminal.
pub fn walk_process(process: &Arc<Process>) {
    while let Some(entry) = take_process(process.id) {
        let target_borrow = {
            let guard = process.address_space.lock();
            let Some(space) = guard.as_ref() else {
                continue;
            };
            ROOT_LIFECYCLE.borrow_root(space.root().0, space.root_incarnation())
        };
        let Some(target_borrow) = target_borrow else {
            continue;
        };
        let _ = crate::memory::uspace::with_borrowed_user_root(target_borrow, || {
            let _ = walk_entry(entry.head, entry.len, process);
        });
    }
}

fn walk_entry(head: u64, _len: u64, process: &Arc<Process>) -> Result<(), Errno> {
    let offset = read_i64(head.checked_add(8).ok_or(Errno::EFAULT)?)?;
    let mut next = read_u64(head)?;
    let mut count = 0usize;
    while next != head && count < MAX_ENTRIES {
        if next == 0 || next & 7 != 0 || !is_user_address(next) {
            return Err(Errno::EINVAL);
        }
        let following = read_u64(next)?;
        let address = (next as i64).checked_add(offset).ok_or(Errno::EFAULT)? as u64;
        if address & 3 != 0 || !is_user_address(address) {
            return Err(Errno::EINVAL);
        }
        let word = read_u32(address)?;
        let word = (word & !futex::OWNER_TID) | futex::OWNER_DIED;
        write_u32(address, word)?;
        let _ = crate::syscall::futex::wake_process_address(process, address, 1);
        next = following;
        count = count.saturating_add(1);
    }
    Ok(())
}

fn read_u64(address: u64) -> Result<u64, Errno> {
    let mut bytes = [0u8; 8];
    copy_from_user(&mut bytes, UserSlice::new(address, 8)?)?;
    Ok(u64::from_ne_bytes(bytes))
}

fn read_i64(address: u64) -> Result<i64, Errno> {
    let mut bytes = [0u8; 8];
    copy_from_user(&mut bytes, UserSlice::new(address, 8)?)?;
    Ok(i64::from_ne_bytes(bytes))
}

fn read_u32(address: u64) -> Result<u32, Errno> {
    let mut bytes = [0u8; 4];
    copy_from_user(&mut bytes, UserSlice::new(address, 4)?)?;
    Ok(u32::from_ne_bytes(bytes))
}

fn write_u32(address: u64, value: u32) -> Result<(), Errno> {
    copy_to_user(UserSlice::new(address, 4)?, &value.to_ne_bytes())
}

const _: () = assert!(HEAD_SIZE == 24);
const _: () = assert!(MAX_ENTRIES == 2048);
