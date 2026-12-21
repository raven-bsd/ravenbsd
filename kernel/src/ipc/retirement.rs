// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Reserve a FIFO link when acquiring a resource, like the embedded queue
//! links in BSD vnode and page structures. An index stays stable when the
//! vector grows. Enqueue, cancellation, reactivation and drain never grow it.

use alloc::collections::TryReserveError;
use alloc::vec::Vec;

const END: usize = usize::MAX;

/// One live resource's queue link. Only the allocating FIFO may use it.
pub(crate) struct Slot(usize);

impl Slot {
    pub(crate) fn take(&mut self) -> Self {
        core::mem::replace(self, Self(END))
    }
}

struct Link<T> {
    prev: usize,
    next: usize,
    job: Option<T>,
}

pub(crate) struct Queue<T> {
    links: Vec<Link<T>>,
    first: usize,
    last: usize,
    free: usize,
    live: usize,
    queued: usize,
}

impl<T> Queue<T> {
    pub(crate) const fn new() -> Self {
        Self {
            links: Vec::new(),
            first: END,
            last: END,
            free: END,
            live: 0,
            queued: 0,
        }
    }

    pub(crate) fn reserve(&mut self) -> Result<Slot, TryReserveError> {
        let index = if let Some(link) = self.links.get_mut(self.free) {
            let index = self.free;
            self.free = link.next;
            link.next = END;
            index
        } else {
            self.links.try_reserve(1)?;
            let index = self.links.len();
            self.links.push(Link {
                prev: END,
                next: END,
                job: None,
            });
            index
        };
        self.live = self.live.saturating_add(1);
        Ok(Slot(index))
    }

    /// True if no resources, queued or idle, still own a link.
    pub(crate) fn unused(&self) -> bool {
        self.live == 0
    }

    pub(crate) fn len(&self) -> usize {
        self.queued
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.first == END
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> {
        let mut next = self.first;
        core::iter::from_fn(move || {
            let link = self.links.get(next)?;
            next = link.next;
            link.job.as_ref()
        })
    }

    pub(crate) fn push(&mut self, slot: &Slot, job: T) {
        let link = self.links.get_mut(slot.0).expect("reserved queue link");
        assert!(link.job.is_none(), "retirement queued twice");
        link.job = Some(job);
        link.prev = self.last;
        if let Some(last) = self.links.get_mut(self.last) {
            last.next = slot.0;
        } else {
            self.first = slot.0;
        }
        self.last = slot.0;
        self.queued = self.queued.saturating_add(1);
    }

    /// A reusable reservation remains with the resource until release.
    pub(crate) fn withdraw(&mut self, slot: &Slot) -> Option<T> {
        let link = self.links.get_mut(slot.0)?;
        let job = link.job.take()?;
        let prev = core::mem::replace(&mut link.prev, END);
        let next = core::mem::replace(&mut link.next, END);
        if let Some(before) = self.links.get_mut(prev) {
            before.next = next;
        } else {
            self.first = next;
        }
        if let Some(after) = self.links.get_mut(next) {
            after.prev = prev;
        } else {
            self.last = prev;
        }
        self.queued = self.queued.saturating_sub(1);
        Some(job)
    }

    pub(crate) fn release(&mut self, slot: Slot) -> Option<T> {
        let job = self.withdraw(&slot);
        let link = self.links.get_mut(slot.0).expect("live queue link");
        link.next = self.free;
        self.free = slot.0;
        self.live = self.live.saturating_sub(1);
        job
    }

    pub(crate) fn front_mut(&mut self) -> Option<&mut T> {
        self.links.get_mut(self.first)?.job.as_mut()
    }

    /// Withdraw the oldest job, leaving the reservation live until the
    /// consumer has published it or returned it for a retry.
    pub(crate) fn take_front(&mut self) -> Option<(Slot, T)> {
        let slot = Slot(self.first);
        let job = self.withdraw(&slot)?;
        Some((slot, job))
    }

    /// A final close or release transfers the slot to the queue. A writeback
    /// leaves it with the resident for the next dirty detach.
    pub(crate) fn pop(&mut self, reusable: impl FnOnce(&T) -> bool) -> Option<T> {
        let slot = Slot(self.first);
        if reusable(self.front_mut()?) {
            self.withdraw(&slot)
        } else {
            self.release(slot)
        }
    }
}
