// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pure registration and readiness state for RavenBSD event queues.
//!
//! Registration is split into two steps, exactly as the kqueue donor splits knote attach from
//! activation: the kernel publishes a membership when it registers the source, and every
//! source transition activates that membership on the queue-local ready list. A wait drains the
//! bounded ready list; it never rescans unrelated registrations.

#![cfg_attr(not(target_os = "none"), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

/// A source is readable.
pub const READABLE: u32 = 1;
/// A source is writable.
pub const WRITABLE: u32 = 2;
/// A source has hung up.
pub const HUP: u32 = 4;
/// A notification-style source fired.
pub const SIGNALED: u32 = 8;
/// Report transitions rather than current readiness.
pub const EDGE: u32 = 0x8000_0000;
/// All event bits that may be registered.
pub const EVENT_MASK: u32 = READABLE | WRITABLE | HUP | SIGNALED;
/// Maximum registrations in one event queue.
pub const MAX_REGISTRATIONS: usize = 4096;

/// Activations that had to grow the ready-list storage. A growth is an allocation: `VecDeque`
/// reallocates exactly when a push would exceed its capacity. Registration reserves the storage,
/// so the IRQ-side activation path must never change this counter.
static READY_GROWTHS: AtomicU64 = AtomicU64::new(0);

/// Number of ready-list storage growths caused by activation since boot (S926 evidence).
pub fn ready_growths() -> u64 {
    READY_GROWTHS.load(Ordering::Relaxed)
}

/// A ready event returned to the kernel wrapper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ready {
    /// User-provided opaque value.
    pub cookie: u64,
    /// Ready bits matching the registration mask.
    pub events: u32,
}

/// One source selected for delivery, including its internal handle key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Delivery {
    /// Handle value used as the registration key.
    pub key: u32,
    /// Public event record.
    pub ready: Ready,
}

/// Errors from registration operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The event mask is empty or contains unknown bits.
    InvalidMask,
    /// The operation would create a duplicate registration.
    Exists,
    /// The registration does not exist.
    Missing,
    /// The registration table is full.
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Registration {
    events: u32,
    cookie: u64,
    edge: bool,
    seen: u32,
    queued: bool,
}

/// Bounded registrations with independent edge/level bookkeeping and a ready list.
#[derive(Default)]
pub struct Queue {
    /// Registration table keyed by the caller's handle value.
    registrations: BTreeMap<u32, Registration>,
    /// Memberships activated by a source transition, in activation order.
    ready: VecDeque<u32>,
}

impl Queue {
    /// Make an empty queue.
    pub const fn new() -> Self {
        Self {
            registrations: BTreeMap::new(),
            ready: VecDeque::new(),
        }
    }

    /// Number of active registrations.
    #[allow(dead_code)] // The kernel inclusion needs only mutation; host users query this state.
    pub fn len(&self) -> usize {
        self.registrations.len()
    }

    /// True when no registrations exist.
    #[allow(dead_code)] // The kernel inclusion needs only mutation; host users query this state.
    pub fn is_empty(&self) -> bool {
        self.registrations.is_empty()
    }

    /// Add a handle registration.
    ///
    /// The caller publishes the reverse source membership and calls [`Self::probe`] afterwards;
    /// a newly added registration is deliberately not on the ready list yet.
    pub fn add(&mut self, key: u32, events: u32, cookie: u64) -> Result<(), Error> {
        let (mask, edge) = validate(events)?;
        if self.registrations.contains_key(&key) {
            return Err(Error::Exists);
        }
        if self.registrations.len() == MAX_REGISTRATIONS {
            return Err(Error::Full);
        }
        self.registrations.insert(
            key,
            Registration {
                events: mask,
                cookie,
                edge,
                seen: 0,
                queued: false,
            },
        );
        // Registration owns the ready-list storage, exactly as the donor's knote owns the link
        // node it queues: activation only links a membership, so the IRQ-side path must not
        // allocate. Reserve one entry per registration; `activate` queues a membership at most
        // once, so the ready list can never grow past this capacity.
        let queued = self.ready.len();
        self.ready
            .reserve(self.registrations.len().saturating_sub(queued));
        Ok(())
    }

    /// Replace a registration's filter and cookie.
    pub fn modify(&mut self, key: u32, events: u32, cookie: u64) -> Result<(), Error> {
        let (mask, edge) = validate(events)?;
        let entry = self.registrations.get_mut(&key).ok_or(Error::Missing)?;
        entry.events = mask;
        entry.cookie = cookie;
        entry.edge = edge;
        entry.seen = 0;
        Ok(())
    }

    /// Delete a registration. Later observations cannot return its cookie.
    pub fn delete(&mut self, key: u32) -> Result<(), Error> {
        let Some(entry) = self.registrations.remove(&key) else {
            return Err(Error::Missing);
        };
        if entry.queued {
            self.remove_queued(key);
        }
        Ok(())
    }

    /// Delete every registration for a handle value, including its generation bits.
    pub fn close(&mut self, key: u32) {
        if let Some(entry) = self.registrations.remove(&key)
            && entry.queued
        {
            self.remove_queued(key);
        }
    }

    /// Drop one queued membership from the ready list (the donor `knote_dequeue`).
    fn remove_queued(&mut self, key: u32) {
        if let Some(position) = self.ready.iter().position(|queued| *queued == key) {
            self.ready.remove(position);
        }
    }

    /// Put a registration on the ready list after its source transitioned.
    ///
    /// This is the donor `knote_activate`/`knote_enqueue` step: a membership is queued once and
    /// the queue count is the scan bound. Returns false for an unknown key or an already queued
    /// membership.
    pub fn activate(&mut self, key: u32) -> bool {
        let Some(entry) = self.registrations.get_mut(&key) else {
            return false;
        };
        if entry.queued {
            return false;
        }
        entry.queued = true;
        let capacity = self.ready.capacity();
        self.ready.push_back(key);
        if self.ready.capacity() != capacity {
            READY_GROWTHS.fetch_add(1, Ordering::Relaxed);
        }
        true
    }

    /// Forget readiness bits consumed by the source after successful delivery.
    ///
    /// The caller holds its source/queue interlock across source consumption and
    /// this acknowledgement. No event is queued here; a subsequent notification
    /// may report the consumed bits again without requiring an intervening idle poll.
    pub fn acknowledge(&mut self, key: u32, consumed: u32) {
        if let Some(entry) = self.registrations.get_mut(&key) {
            entry.seen &= !consumed;
        }
    }

    /// Check one membership against the live level and activate it when ready.
    ///
    /// The kernel calls this once after publishing a new membership, closing the attach race
    /// without probing any unrelated registration. The check does not consume an edge bit.
    pub fn probe(&mut self, key: u32, readiness: impl FnOnce(u32) -> u32) -> bool {
        let Some(entry) = self.registrations.get(&key) else {
            return false;
        };
        let current = readiness(key) & entry.events;
        let report = if entry.edge {
            current & !entry.seen
        } else {
            current
        };
        report != 0 && self.activate(key)
    }

    /// True when at least one queued membership would be reported without changing edge state.
    ///
    /// The kernel uses this while holding a wait queue's lock immediately before enqueueing a
    /// waiter. A membership is only examined after a source transition queued it, so an idle
    /// queue is O(1) and the check never consumes an edge.
    pub fn has_ready(&self, mut readiness: impl FnMut(u32) -> u32) -> bool {
        self.ready.iter().any(|key| {
            let Some(entry) = self.registrations.get(key) else {
                return false;
            };
            let current = readiness(*key) & entry.events;
            let report = if entry.edge {
                current & !entry.seen
            } else {
                current
            };
            report != 0
        })
    }

    /// Observe readiness for queued sources through a caller-provided query.
    ///
    /// Edge registrations emit newly-set bits once. Level registrations emit every time they are
    /// observed ready and are re-queued behind the current batch. The callback is intentionally
    /// read-only: the kernel holds its queue lock while taking a coherent readiness snapshot.
    #[allow(dead_code)] // Kernel delivery also needs source keys; host clients use the public view.
    pub fn collect(&mut self, max: usize, readiness: impl FnMut(u32) -> u32) -> Vec<Ready> {
        self.collect_sources(max, readiness)
            .into_iter()
            .map(|delivery| delivery.ready)
            .collect()
    }

    /// Observe readiness and retain each selected registration key for kernel-side acknowledgement.
    ///
    /// Only memberships already on the ready list are inspected. A level membership that is still
    /// ready is re-queued at the tail so the next wait sees it; an edge membership records the
    /// observed bits and is re-armed by the next source transition.
    pub fn collect_sources(
        &mut self,
        max: usize,
        mut readiness: impl FnMut(u32) -> u32,
    ) -> Vec<Delivery> {
        let mut ready = Vec::new();
        // The scan is bounded to the memberships queued when it starts; a level membership
        // re-queued below is picked up by the next wait, not by this batch (the donor end marker).
        let mut remaining = self.ready.len();
        while ready.len() < max && remaining != 0 {
            remaining = remaining.saturating_sub(1);
            let Some(key) = self.ready.pop_front() else {
                break;
            };
            let (report, cookie, edge) = {
                let Some(entry) = self.registrations.get_mut(&key) else {
                    continue;
                };
                if !entry.queued {
                    continue;
                }
                entry.queued = false;
                let current = readiness(key) & entry.events;
                if entry.edge {
                    let changed = current & !entry.seen;
                    entry.seen = current;
                    (changed, entry.cookie, true)
                } else {
                    (current, entry.cookie, false)
                }
            };
            if report == 0 {
                continue;
            }
            ready.push(Delivery {
                key,
                ready: Ready {
                    cookie,
                    events: report,
                },
            });
            if !edge && let Some(entry) = self.registrations.get_mut(&key) {
                entry.queued = true;
                self.ready.push_back(key);
            }
        }
        ready
    }
}

fn validate(events: u32) -> Result<(u32, bool), Error> {
    let edge = events & EDGE != 0;
    let mask = events & !EDGE;
    if mask == 0 || mask & !EVENT_MASK != 0 {
        return Err(Error::InvalidMask);
    }
    Ok((mask, edge))
}

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;
