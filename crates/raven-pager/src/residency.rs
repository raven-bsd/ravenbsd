// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! NetBSD sys/uvm/uvm_pdaemon.c (uvmpd_tune, uvmpd_scan_queue) at
//! 36eddebcc36cb0775aa2962005b9c05419a6ff01. Behavioral adaptation:
//! physical free-page feedback and an inactive queue. RavenBSD selects
//! only unmapped clean file objects, never mapped, anonymous or dirty pages.

use crate::file_backing_ctl::CtlError;

/// (Free minimum, refill target), in 4 KiB frames. Scale by usable memory
/// and online CPUs, including on systems smaller than the allocator span.
pub fn watermarks(usable: u64, cpus: usize) -> (u64, u64) {
    let low = (usable / 200)
        .clamp(32, 256)
        .saturating_mul(cpus.max(1) as u64);
    (low, low.saturating_mul(4) / 3)
}

/// Serialized with the provider index. Each grant, provider read and
/// transaction owns one use. VMAs and descriptors share their grant.
pub struct Residency {
    users: usize,
    retain: bool,
    ticket: Option<u64>,
    writeback_queued: bool,
}

impl Residency {
    /// A newly issued object starts with no uses or cached pages.
    pub const fn new(retain: bool) -> Self {
        Self {
            users: 0,
            retain,
            ticket: None,
            writeback_queued: false,
        }
    }

    /// Acquire before dropping the index lock. Cancel any pending scan.
    pub fn acquire(&mut self) -> Result<Option<u64>, CtlError> {
        self.users = self.users.checked_add(1).ok_or(CtlError::Overflow)?;
        Ok(self.ticket.take())
    }

    /// True if the caller retires the last active use.
    pub fn release(&mut self) -> bool {
        debug_assert_ne!(self.users, 0);
        self.users = self.users.saturating_sub(1);
        self.users == 0
    }

    /// An unlink never revokes live mappings, including after a new open
    /// using a still-live descriptor. Retire immediately if already idle.
    pub fn forget(&mut self) -> bool {
        self.retain = false;
        self.users == 0
    }

    /// NetBSD uvn_markdirty's VI_ONWORKLST: a delayed provider must not
    /// accumulate duplicate notifications for the same object.
    pub fn queue_writeback(&mut self) -> bool {
        if self.users != 0 || self.writeback_queued {
            return false;
        }
        self.writeback_queued = true;
        true
    }

    /// Recheck last use at dequeue. A new user takes responsibility for
    /// scheduling the next pass on detach.
    pub fn take_writeback(&mut self) -> bool {
        core::mem::take(&mut self.writeback_queued) && self.users == 0
    }

    /// Record a new FIFO position only at the last clean detach.
    pub fn park(&mut self, ticket: u64) -> bool {
        if !self.retain || self.users != 0 || self.ticket.is_some() {
            return false;
        }
        self.ticket = Some(ticket);
        true
    }

    /// A victim selected before reactivation fails this check, even if the
    /// same backing has since become inactive again.
    pub const fn ticket(&self) -> Option<u64> {
        self.ticket
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PageIn, PageOut, PageOutJoin, PagerObject};

    #[test]
    fn last_close_reactivates_without_admitting_an_old_scan() {
        let mut file = Residency::new(true);
        assert_eq!(file.acquire(), Ok(None));
        file.acquire().unwrap();
        assert!(!file.release());
        assert!(!file.park(1));
        assert!(file.release());
        assert!(file.park(2));
        assert_eq!(file.acquire(), Ok(Some(2)));
        assert_eq!(file.ticket(), None);
        assert!(file.release());
        assert!(file.park(3));
        assert_ne!(file.ticket(), Some(2));
        assert!(file.forget());
        let mut live = Residency::new(true);
        live.acquire().unwrap();
        assert!(!live.forget());
        assert!(live.release());
        assert!(!live.park(4));
        assert!(!Residency::new(false).park(5));
    }

    #[test]
    fn dirty_detach_coalesces_until_provider_receives_or_owner_reopens() {
        let mut file = Residency::new(true);
        assert!(file.queue_writeback());
        assert!(!file.queue_writeback());
        file.acquire().unwrap();
        assert!(!file.take_writeback());
        assert!(!file.queue_writeback());
        assert!(file.release());
        assert!(file.queue_writeback());
        assert!(file.take_writeback());
        assert!(!file.take_writeback());
    }

    #[test]
    fn exhausted_generations_do_not_requeue_an_unwritable_dirty_page() {
        let mut object = PagerObject::new(1).unwrap();
        object.supply(0).unwrap();
        object.mark_dirty(0);
        object.generation = u64::MAX;
        assert_eq!(object.begin_page_out(0), PageOut::Exhausted);
        assert!(object.has_writable_pages());
        assert_eq!(object.next_writeback(0), None);
    }

    #[test]
    fn failed_writeback_stays_dirty_without_a_background_retry_loop() {
        let mut object = PagerObject::new(8).unwrap();
        for page in [0, 3, 7] {
            object.supply(page).unwrap();
            object.mark_dirty(page);
        }
        object.writable_alias_mapped(0);
        assert_eq!(object.next_writeback(0), Some(3));
        let PageOut::Send(first) = object.begin_page_out(3) else {
            panic!()
        };
        assert!(object.page_out_fail(3, first));
        assert_eq!(object.next_writeback(0), Some(7));
        let PageOut::Send(second) = object.begin_page_out(7) else {
            panic!()
        };
        assert!(object.page_out_done(7, second));
        assert_eq!(object.next_writeback(0), None);
        assert!(object.has_writable_pages());
        assert!(!object.inactive_clean());
        object.writable_alias_unmapped(0);
        assert_eq!(object.next_writeback(7), Some(0));
        // A subsequent explicit msync may retry the failed generation.
        let PageOut::Send(retry) = object.begin_page_out(3) else {
            panic!()
        };
        assert!(object.page_out_done(3, retry));
        let PageOut::Send(last) = object.begin_page_out(0) else {
            panic!()
        };
        assert!(object.page_out_done(0, last));
        assert!(object.inactive_clean());
    }

    #[test]
    fn sparse_reclaim_excludes_busy_dirty_and_joined_pages() {
        let mut object = PagerObject::new(1 << 20).unwrap();
        assert!(!object.inactive_clean());
        object.supply(0).unwrap();
        assert_eq!(object.begin_page_in(99999), PageIn::Send);
        assert!(!object.inactive_clean());
        assert!(!object.reclaim_last(99999));
        object.supply(99999).unwrap();
        assert!(object.inactive_clean());
        assert!(!object.reclaim_last(0));
        object.mark_dirty(99999);
        assert!(!object.reclaim_last(99999));
        let PageOut::Send(generation) = object.begin_page_out(99999) else {
            panic!()
        };
        assert_eq!(object.join_page_out(99999), PageOutJoin::Joined(generation));
        assert!(!object.reclaim_last(99999));
        assert!(object.page_out_done(99999, generation));
        assert!(!object.inactive_clean());
        assert!(!object.reclaim_last(99999));
        object.observe_page_out(99999, generation).unwrap();
        assert!(object.inactive_clean());
        assert!(object.reclaim_last(99999));
        assert!(object.ready(0));
        assert_eq!(object.begin_page_in(99999), PageIn::Send);
    }

    #[test]
    fn thresholds_scale_with_memory_and_cpu_count() {
        assert_eq!(watermarks(4096, 1), (32, 42));
        assert_eq!(watermarks(32768, 2), (326, 434));
        assert_eq!(watermarks(131072, 4), (1024, 1365));
    }
}
