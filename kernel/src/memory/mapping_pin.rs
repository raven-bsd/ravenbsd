// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Reference-counted mapping pin used by deferred destruction and robust walks.
//!
//! Acquisition and release are paired exactly: callers acquire all required pins with
//! [`try_acquire_all`] and release exactly that acquired set. Saturation fails closed without
//! decrementing an existing pin on a later cleanup.

use core::sync::atomic::{AtomicU32, Ordering};

/// One saturating mapping-protection counter.
pub(crate) struct MappingPin {
    count: AtomicU32,
}

impl MappingPin {
    /// Create an unpinned counter.
    pub const fn new() -> Self {
        Self {
            count: AtomicU32::new(0),
        }
    }

    /// Try to acquire one pin; returns false at saturation without changing the count.
    pub(crate) fn try_acquire(&self) -> bool {
        self.count
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                count.checked_add(1)
            })
            .is_ok()
    }

    /// Release one previously acquired pin.
    pub(crate) fn release(&self) {
        let _ = self
            .count
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                count.checked_sub(1)
            });
    }

    /// True while at least one pin is held.
    pub(crate) fn is_pinned(&self) -> bool {
        self.count.load(Ordering::Acquire) != 0
    }

    /// Selftest hook: inject an exact pin count without billions of mappings.
    #[allow(dead_code)]
    pub(crate) fn set_count_for_selftest(&self, count: u32) {
        self.count.store(count, Ordering::SeqCst);
    }

    /// Selftest hook: observe the exact pin count.
    #[allow(dead_code)]
    pub(crate) fn count_for_selftest(&self) -> u32 {
        self.count.load(Ordering::SeqCst)
    }
}

impl Default for MappingPin {
    fn default() -> Self {
        Self::new()
    }
}

/// Acquire every pin in `pins` or roll back only the prefix successfully acquired.
pub(crate) fn try_acquire_all<'a, I>(pins: I) -> bool
where
    I: IntoIterator<Item = &'a MappingPin> + Clone,
{
    let prefix = pins.clone();
    let mut acquired = 0usize;
    for pin in pins {
        if pin.try_acquire() {
            acquired = acquired.saturating_add(1);
        } else {
            for done in prefix.into_iter().take(acquired) {
                done.release();
            }
            return false;
        }
    }
    true
}

/// Release every pin in `pins`; callers pass exactly the set acquired by [`try_acquire_all`].
pub(crate) fn release_all<'a, I>(pins: I)
where
    I: IntoIterator<Item = &'a MappingPin>,
{
    for pin in pins {
        pin.release();
    }
}

#[cfg(test)]
#[path = "mapping_pin_ut.rs"]
mod tests;
