// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Thread stacks: one mapping per thread, the guard, the LIFO cache and the zombie list.
//!
//! The cache holds at most [`STACK_CACHE_MAX`] default-size stacks. A cached stack is only
//! reused when its previous owner is provably gone; the joiner never frees on a user-space flag
//! alone (A-thr-3). Without `exit_ex` a detached thread pushes its stack on the zombie list and
//! the next create/join/exit reaps entries whose `exit_word` is set and that the kernel reports
//! dead after one yield.

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::kernel::ThreadKernel;
use crate::limits::{EAGAIN, EINVAL, Errno, STACK_CACHE_MAX};
use crate::raw;

const PAGE: usize = 4096;

fn round_up(value: usize, align: usize) -> Option<usize> {
    let mask = align.checked_sub(1)?;
    value.checked_add(mask).map(|sum| sum & !mask)
}

fn round_down(value: usize, align: usize) -> usize {
    value & !align.wrapping_sub(1)
}

/// One reserved stack mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StackAlloc {
    /// Base of the mapping that `unmap`/`protect_none` take (zero for a user stack).
    pub map_base: usize,
    /// Length of that mapping (zero for a user stack).
    pub map_size: usize,
    /// Guard length at the low end (zero for a user stack).
    pub guard: usize,
    /// Low address of the usable stack.
    pub stack_limit: usize,
    /// High address of the usable stack (16-byte aligned).
    pub stack_top: usize,
    /// Base of the TLS block.
    pub tls_base: usize,
    /// Base of the TSD array.
    pub tsd_base: usize,
    /// Reserved TLS bytes.
    pub tls_size: usize,
    /// Reserved TSD bytes.
    pub tsd_size: usize,
}

static CACHE_LOCK: AtomicBool = AtomicBool::new(false);
static CACHE_BASE: [AtomicUsize; STACK_CACHE_MAX] =
    [const { AtomicUsize::new(0) }; STACK_CACHE_MAX];
static CACHE_SIZE: [AtomicUsize; STACK_CACHE_MAX] =
    [const { AtomicUsize::new(0) }; STACK_CACHE_MAX];
static CACHE_LEN: AtomicUsize = AtomicUsize::new(0);

static ZOMBIE_LOCK: AtomicBool = AtomicBool::new(false);
/// Unlinked TCBs whose detached stack has not been released yet; the TCB's `next` word links
/// the list and its `map_base`/`map_size` describe the mapping (FreeBSD `_thread_gc_list`).
static ZOMBIE_HEAD: AtomicUsize = AtomicUsize::new(0);
static ZOMBIE_LEN: AtomicUsize = AtomicUsize::new(0);

fn spin_lock(flag: &AtomicBool) {
    while flag
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
}

fn spin_unlock(flag: &AtomicBool) {
    flag.store(false, Ordering::Release);
}

/// Empty both caches (startup and each serialised host test).
pub fn reset() {
    CACHE_LEN.store(0, Ordering::Release);
    ZOMBIE_HEAD.store(0, Ordering::Release);
    ZOMBIE_LEN.store(0, Ordering::Release);
}

/// Number of cached stacks.
#[must_use]
pub fn cached() -> usize {
    CACHE_LEN.load(Ordering::Acquire)
}

/// Number of zombie stacks.
#[must_use]
pub fn zombies() -> usize {
    ZOMBIE_LEN.load(Ordering::Acquire)
}

/// Push a dead thread's stack on the LIFO cache; return false when the cache is full.
fn cache_push(base: usize, size: usize) -> bool {
    spin_lock(&CACHE_LOCK);
    let length = CACHE_LEN.load(Ordering::Acquire);
    if length < STACK_CACHE_MAX {
        if let (Some(base_slot), Some(size_slot)) = (CACHE_BASE.get(length), CACHE_SIZE.get(length))
        {
            base_slot.store(base, Ordering::Release);
            size_slot.store(size, Ordering::Release);
        }
        CACHE_LEN.store(length.wrapping_add(1), Ordering::Release);
        spin_unlock(&CACHE_LOCK);
        return true;
    }
    spin_unlock(&CACHE_LOCK);
    false
}

/// Push a freed default-size stack on the cache, or unmap it when it does not belong there.
///
/// # Errors
///
/// `EAGAIN` when the zombie list is full.
pub fn release<K: ThreadKernel>(kernel: &K, alloc: StackAlloc) -> Result<(), Errno> {
    if alloc.map_base == 0 || alloc.map_size == 0 {
        return Ok(());
    }
    if alloc.map_size
        == alloc
            .guard
            .wrapping_add(round_up_or_zero(crate::limits::DEFAULT_STACK_SIZE))
        && cache_push(alloc.map_base, alloc.map_size)
    {
        return Ok(());
    }
    kernel.unmap(alloc.map_base, alloc.map_size)
}

fn round_up_or_zero(value: usize) -> usize {
    round_up(value, PAGE).unwrap_or(0)
}

/// Pop a cached stack of exactly `map_size`.
#[must_use]
pub fn acquire_cached(map_size: usize) -> Option<StackAlloc> {
    spin_lock(&CACHE_LOCK);
    let mut length = CACHE_LEN.load(Ordering::Acquire);
    let mut found = None;
    while length > 0 {
        length -= 1;
        let size = CACHE_SIZE
            .get(length)
            .map_or(0, |slot| slot.load(Ordering::Acquire));
        if size == map_size {
            let base = CACHE_BASE
                .get(length)
                .map_or(0, |slot| slot.load(Ordering::Acquire));
            if let (Some(base_slot), Some(size_slot)) =
                (CACHE_BASE.get(length), CACHE_SIZE.get(length))
            {
                base_slot.store(0, Ordering::Release);
                size_slot.store(0, Ordering::Release);
            }
            CACHE_LEN.store(length, Ordering::Release);
            found = Some(base);
            break;
        }
    }
    spin_unlock(&CACHE_LOCK);
    found.map(|base| StackAlloc {
        map_base: base,
        map_size,
        guard: 0,
        stack_limit: base,
        stack_top: base.wrapping_add(map_size),
        tls_base: 0,
        tsd_base: 0,
        tls_size: 0,
        tsd_size: 0,
    })
}

/// Push a detached thread's stack on the zombie list.
///
/// The unlinked TCB is the record: its `map_base`/`map_size` describe the mapping and its
/// `next` word links the list, so the list is bounded by live mappings, not a fixed slot table.
/// `owner`, `base` and `size` are the exiting thread's own non-zero TCB and mapping.
pub fn push_zombie(base: usize, size: usize, owner: usize) {
    debug_assert!(
        owner != 0 && base != 0 && size != 0,
        "a detached stack record needs an unlinked TCB and a mapping"
    );
    if owner == 0 || base == 0 || size == 0 {
        return;
    }
    let pthread = raw::tcb_mut(owner);
    pthread.map_base = base;
    pthread.map_size = size;
    spin_lock(&ZOMBIE_LOCK);
    let head = ZOMBIE_HEAD.load(Ordering::Acquire);
    raw::set_zombie_link(owner, head);
    ZOMBIE_HEAD.store(owner, Ordering::Release);
    ZOMBIE_LEN.fetch_add(1, Ordering::AcqRel);
    spin_unlock(&ZOMBIE_LOCK);
}

/// Reap zombies whose owner's `exit_word` is set after one yield.
///
/// The list is detached under the lock before death is confirmed; a producer that runs while
/// this reaper inspects the list appends to an empty head and is never overwritten by the
/// reaper's length store. Survivors are relinked under the same lock afterwards.
pub fn reap<K: ThreadKernel>(kernel: &K) {
    kernel.yield_now();
    spin_lock(&ZOMBIE_LOCK);
    let mut node = ZOMBIE_HEAD.swap(0, Ordering::AcqRel);
    ZOMBIE_LEN.store(0, Ordering::Release);
    spin_unlock(&ZOMBIE_LOCK);

    let mut live_head = 0usize;
    while node != 0 {
        let next = raw::zombie_link(node);
        let pthread = raw::tcb(node);
        let exited = pthread.exit_word.load(Ordering::Acquire) == 1 && kernel.thread_is_dead(node);
        if exited {
            let base = pthread.map_base;
            let size = pthread.map_size;
            if !cache_push(base, size) {
                let _ = kernel.unmap(base, size);
            }
        } else {
            raw::set_zombie_link(node, live_head);
            live_head = node;
        }
        node = next;
    }

    if live_head != 0 {
        spin_lock(&ZOMBIE_LOCK);
        while live_head != 0 {
            let next = raw::zombie_link(live_head);
            let head = ZOMBIE_HEAD.load(Ordering::Acquire);
            raw::set_zombie_link(live_head, head);
            ZOMBIE_HEAD.store(live_head, Ordering::Release);
            ZOMBIE_LEN.fetch_add(1, Ordering::AcqRel);
            live_head = next;
        }
        spin_unlock(&ZOMBIE_LOCK);
    }
}

/// Reserve the mapping for one thread.
///
/// # Errors
///
/// `EINVAL` for an impossible user stack, `EAGAIN` when the kernel cannot map.
pub fn allocate<K: ThreadKernel>(
    kernel: &K,
    stack_size: usize,
    guard_size: usize,
    user_stack: Option<(usize, usize)>,
    tls_size: usize,
    tsd_size: usize,
) -> Result<StackAlloc, Errno> {
    let need = tls_size.checked_add(tsd_size).ok_or(EINVAL)?;
    if let Some((address, size)) = user_stack {
        if size < crate::limits::PTHREAD_STACK_MIN || address == 0 {
            return Err(EINVAL);
        }
        let top = address.wrapping_add(size);
        if need < size / 8 && need < 2048 {
            let tsd_base = round_down(top.wrapping_sub(tsd_size), 16);
            let tls_base = round_down(tsd_base.wrapping_sub(tls_size), 16);
            Ok(StackAlloc {
                map_base: 0,
                map_size: 0,
                guard: 0,
                stack_limit: address,
                stack_top: tls_base & !15,
                tls_base,
                tsd_base,
                tls_size,
                tsd_size,
            })
        } else {
            let map_size = round_up(need, PAGE).ok_or(EINVAL)?;
            let base = kernel.map(map_size)?;
            Ok(StackAlloc {
                map_base: base,
                map_size,
                guard: 0,
                stack_limit: address,
                stack_top: round_down(top, 16),
                tls_base: base,
                tsd_base: base.wrapping_add(tls_size),
                tls_size,
                tsd_size,
            })
        }
    } else {
        let guard = round_up(guard_size, PAGE).ok_or(EINVAL)?;
        let body = round_up(stack_size.checked_add(need).ok_or(EINVAL)?, PAGE).ok_or(EINVAL)?;
        let map_size = guard.checked_add(body).ok_or(EINVAL)?;
        let cached = acquire_cached(map_size);
        let base = match cached {
            Some(cached) => {
                kernel.protect_none(cached.map_base, guard)?;
                cached.map_base
            }
            None => {
                let base = kernel.map(map_size)?;
                if guard != 0 && kernel.protect_none(base, guard).is_err() {
                    let _ = kernel.unmap(base, map_size);
                    return Err(EAGAIN);
                }
                base
            }
        };
        let tsd_base = base.wrapping_add(map_size).wrapping_sub(tsd_size);
        let tls_base = round_down(tsd_base.wrapping_sub(tls_size), 16);
        Ok(StackAlloc {
            map_base: base,
            map_size,
            guard,
            stack_limit: base.wrapping_add(guard),
            stack_top: tls_base & !15,
            tls_base,
            tsd_base,
            tls_size,
            tsd_size,
        })
    }
}

/// Unmap a mapping that was never published as a thread.
pub fn abort<K: ThreadKernel>(kernel: &K, alloc: StackAlloc) {
    if alloc.map_base != 0 && alloc.map_size != 0 {
        let _ = kernel.unmap(alloc.map_base, alloc.map_size);
    }
}

#[cfg(test)]
#[path = "stack_ut.rs"]
mod tests;
