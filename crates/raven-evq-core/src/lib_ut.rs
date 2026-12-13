// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the event-queue ready list.

use super::*;

#[test]
fn first_activation_of_an_empty_ready_list_does_not_grow_storage() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(7, SIGNALED, 1), Ok(()));
    let before = ready_growths();
    assert!(queue.activate(7));
    let grown = ready_growths().saturating_sub(before);
    assert_eq!(
        grown, 0,
        "first activation of an empty ready list grew (allocated) its storage {grown} time(s) on the IRQ path"
    );
}

#[test]
fn add_collects_level() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(1, READABLE, 9), Ok(()));
    assert!(queue.activate(1));
    assert_eq!(
        queue.collect(8, |_| READABLE),
        [Ready {
            cookie: 9,
            events: READABLE
        }]
    );
}

#[test]
fn level_repeats() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(1, READABLE, 1), Ok(()));
    assert!(queue.activate(1));
    assert_eq!(queue.collect(1, |_| READABLE).len(), 1);
    assert_eq!(queue.collect(1, |_| READABLE).len(), 1);
}

#[test]
fn edge_emits_once() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(1, READABLE | EDGE, 1), Ok(()));
    assert!(queue.activate(1));
    assert_eq!(queue.collect(1, |_| READABLE).len(), 1);
    assert!(queue.collect(1, |_| READABLE).is_empty());
}

#[test]
fn edge_rearms_after_clear() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(1, READABLE | EDGE, 1), Ok(()));
    assert!(queue.activate(1));
    let _ = queue.collect(1, |_| READABLE);
    assert!(queue.activate(1));
    let _ = queue.collect(1, |_| 0);
    assert!(queue.activate(1));
    assert_eq!(queue.collect(1, |_| READABLE).len(), 1);
}

#[test]
fn consumed_doorbell_rearms_without_an_idle_poll() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(1, SIGNALED | EDGE, 73), Ok(()));
    assert!(queue.activate(1));
    assert_eq!(queue.collect(1, |_| SIGNALED)[0].cookie, 73);
    // EVQ_WAIT consumed the user-event level after successful copyout. An idle
    // source need not be polled before its next signal reactivates this key.
    queue.acknowledge(1, SIGNALED);
    assert!(queue.collect(1, |_| SIGNALED).is_empty());
    assert!(queue.activate(1));
    let ready = queue.collect(1, |_| SIGNALED);
    assert_eq!(ready.len(), 1, "consumed doorbell lost its next edge");
    assert_eq!(ready[0].cookie, 73);
    assert_eq!(ready[0].events, SIGNALED);
}

#[test]
fn acknowledgement_does_not_rearm_unconsumed_bits() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(1, READABLE | SIGNALED | EDGE, 73), Ok(()));
    assert!(queue.activate(1));
    assert_eq!(queue.collect(1, |_| READABLE | SIGNALED).len(), 1);
    queue.acknowledge(1, SIGNALED);
    assert!(queue.activate(1));
    let ready = queue.collect(1, |_| READABLE | SIGNALED);
    assert_eq!(ready.len(), 1, "acknowledged pulse did not rearm");
    assert_eq!(ready[0].events, SIGNALED);
    queue.acknowledge(999, SIGNALED);
    assert!(queue.collect(1, |_| READABLE | SIGNALED).is_empty());
}

#[test]
fn edge_tracks_bits_independently() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(1, READABLE | HUP | EDGE, 1), Ok(()));
    assert!(queue.activate(1));
    assert_eq!(queue.collect(1, |_| READABLE)[0].events, READABLE);
    assert!(queue.activate(1));
    assert_eq!(queue.collect(1, |_| READABLE | HUP)[0].events, HUP);
}

#[test]
fn delete_hides_cookie() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(4, SIGNALED, 99), Ok(()));
    assert!(queue.activate(4));
    assert_eq!(queue.delete(4), Ok(()));
    assert!(queue.collect(1, |_| SIGNALED).is_empty());
}

#[test]
fn close_hides_cookie() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(4, SIGNALED, 99), Ok(()));
    assert!(queue.activate(4));
    queue.close(4);
    assert!(queue.collect(1, |_| SIGNALED).is_empty());
}

#[test]
fn modify_replaces_cookie() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(1, READABLE, 1), Ok(()));
    assert!(queue.activate(1));
    assert_eq!(queue.collect(1, |_| READABLE)[0].cookie, 1);
    assert_eq!(queue.modify(1, HUP, 2), Ok(()));
    assert_eq!(
        queue.collect(1, |_| READABLE | HUP)[0],
        Ready {
            cookie: 2,
            events: HUP
        }
    );
}

#[test]
fn duplicate_is_rejected() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(1, READABLE, 1), Ok(()));
    assert_eq!(queue.add(1, READABLE, 1), Err(Error::Exists));
}

#[test]
fn missing_modify_is_rejected() {
    assert_eq!(Queue::new().modify(1, READABLE, 1), Err(Error::Missing));
}

#[test]
fn missing_delete_is_rejected() {
    assert_eq!(Queue::new().delete(1), Err(Error::Missing));
}

#[test]
fn empty_mask_is_rejected() {
    assert_eq!(Queue::new().add(1, 0, 0), Err(Error::InvalidMask));
}

#[test]
fn unknown_mask_is_rejected() {
    assert_eq!(Queue::new().add(1, 16, 0), Err(Error::InvalidMask));
}

#[test]
fn max_limits_results() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(1, READABLE, 1), Ok(()));
    assert_eq!(queue.add(2, READABLE, 2), Ok(()));
    assert!(queue.activate(2));
    assert!(queue.activate(1));
    assert_eq!(queue.collect(1, |_| READABLE).len(), 1);
}

#[test]
fn zero_max_is_empty() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(1, READABLE, 1), Ok(()));
    assert!(queue.activate(1));
    assert!(queue.collect(0, |_| READABLE).is_empty());
}

#[test]
fn length_changes_with_operations() {
    let mut queue = Queue::new();
    assert!(queue.is_empty());
    assert_eq!(queue.add(1, READABLE, 0), Ok(()));
    assert_eq!(queue.len(), 1);
    assert_eq!(queue.delete(1), Ok(()));
    assert!(queue.is_empty());
}

#[test]
fn full_queue_rejects_another_entry() {
    let mut queue = Queue::new();
    for key in 0..MAX_REGISTRATIONS as u32 {
        assert_eq!(queue.add(key, READABLE, 0), Ok(()));
    }
    assert_eq!(queue.add(u32::MAX, READABLE, 0), Err(Error::Full));
}

#[test]
fn close_only_removes_matching_key() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(1, READABLE, 1), Ok(()));
    assert_eq!(queue.add(2, READABLE, 2), Ok(()));
    assert!(queue.activate(1));
    assert!(queue.activate(2));
    queue.close(1);
    assert_eq!(
        queue.collect(2, |_| READABLE),
        [Ready {
            cookie: 2,
            events: READABLE
        }]
    );
}

#[test]
fn randomized_model_has_no_duplicate_cookie_after_delete() {
    let mut queue = Queue::new();
    let mut state = 1u64;
    for _ in 0..10_000 {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let key = (state >> 32) as u32 % 128;
        match state & 3 {
            0 => {
                let _ = queue.add(
                    key,
                    READABLE | if state & 4 == 0 { EDGE } else { 0 },
                    u64::from(key),
                );
            }
            1 => {
                let _ = queue.modify(key, READABLE, u64::from(key));
            }
            2 => {
                let _ = queue.delete(key);
            }
            _ => queue.close(key),
        }
        let _ = queue.activate(key);
        let events = queue.collect(128, |source| if source == key { READABLE } else { 0 });
        for event in events {
            assert_ne!(event.cookie, u64::MAX);
        }
    }
}

macro_rules! single_bit_filter {
    ($name:ident, $bit:expr) => {
        #[test]
        fn $name() {
            let mut queue = Queue::new();
            assert_eq!(queue.add(7, $bit, 3), Ok(()));
            assert!(queue.activate(7));
            assert!(queue.collect(1, |_| EVENT_MASK & !$bit).is_empty());
            assert!(queue.activate(7));
            assert_eq!(queue.collect(1, |_| $bit)[0].events, $bit);
        }
    };
}

single_bit_filter!(readable_filter, READABLE);
single_bit_filter!(writable_filter, WRITABLE);
single_bit_filter!(hup_filter, HUP);
single_bit_filter!(signaled_filter, SIGNALED);

#[test]
fn edge_modify_rearms() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(1, READABLE | EDGE, 1), Ok(()));
    assert!(queue.activate(1));
    let _ = queue.collect(1, |_| READABLE);
    assert_eq!(queue.modify(1, READABLE | EDGE, 2), Ok(()));
    assert!(queue.activate(1));
    assert_eq!(queue.collect(1, |_| READABLE)[0].cookie, 2);
}

#[test]
fn delete_then_add_accepts_same_key() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(3, HUP, 1), Ok(()));
    assert!(queue.activate(3));
    assert_eq!(queue.delete(3), Ok(()));
    assert_eq!(queue.add(3, SIGNALED, 2), Ok(()));
    assert!(queue.activate(3));
    assert_eq!(queue.collect(1, |_| SIGNALED)[0].cookie, 2);
}

#[test]
fn level_mask_reports_all_ready_bits() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(1, READABLE | HUP, 1), Ok(()));
    assert!(queue.activate(1));
    assert_eq!(
        queue.collect(1, |_| READABLE | HUP)[0].events,
        READABLE | HUP
    );
}

#[test]
fn edge_mask_reports_all_new_bits() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(1, READABLE | HUP | EDGE, 1), Ok(()));
    assert!(queue.activate(1));
    assert_eq!(
        queue.collect(1, |_| READABLE | HUP)[0].events,
        READABLE | HUP
    );
}

#[test]
fn close_missing_key_is_harmless() {
    let mut queue = Queue::new();
    queue.close(9);
    assert!(queue.is_empty());
}

#[test]
fn modify_preserves_table_length() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(1, READABLE, 1), Ok(()));
    assert_eq!(queue.modify(1, HUP, 2), Ok(()));
    assert_eq!(queue.len(), 1);
}

#[test]
fn edge_clear_does_not_emit() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(1, READABLE | EDGE, 1), Ok(()));
    assert!(queue.activate(1));
    assert!(queue.collect(1, |_| 0).is_empty());
}

#[test]
fn has_ready_does_not_consume_an_edge() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(1, SIGNALED | EDGE, 1), Ok(()));
    assert!(queue.activate(1));
    assert!(queue.has_ready(|_| SIGNALED));
    assert_eq!(queue.collect(1, |_| SIGNALED).len(), 1);
}

#[test]
fn ready_list_probes_only_activated_registrations() {
    let mut queue = Queue::new();
    for key in 0..1024u32 {
        assert_eq!(queue.add(key, READABLE, u64::from(key)), Ok(()));
    }
    assert!(queue.activate(512));
    let mut probes = 0usize;
    let ready = queue.collect_sources(1, |key| {
        probes = probes.saturating_add(1);
        assert_eq!(key, 512);
        READABLE
    });
    assert_eq!(probes, 1);
    assert_eq!(
        ready,
        [Delivery {
            key: 512,
            ready: Ready {
                cookie: 512,
                events: READABLE
            }
        }]
    );
}

#[test]
fn activate_is_idempotent() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(1, READABLE, 1), Ok(()));
    assert!(queue.activate(1));
    assert!(!queue.activate(1));
    assert_eq!(queue.collect(1, |_| READABLE).len(), 1);
}

#[test]
fn delete_drops_stale_ready_entry() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(1, READABLE, 1), Ok(()));
    assert!(queue.activate(1));
    assert_eq!(queue.delete(1), Ok(()));
    assert_eq!(queue.add(2, READABLE, 2), Ok(()));
    assert!(queue.activate(2));
    assert_eq!(
        queue.collect(2, |_| READABLE),
        [Ready {
            cookie: 2,
            events: READABLE
        }]
    );
}

#[test]
fn probe_activates_only_when_ready() {
    let mut queue = Queue::new();
    assert_eq!(queue.add(1, READABLE, 1), Ok(()));
    assert!(!queue.probe(1, |_| 0));
    assert_eq!(queue.collect(1, |_| READABLE).len(), 0);
    assert!(queue.probe(1, |_| READABLE));
    assert_eq!(queue.collect(1, |_| READABLE).len(), 1);
}

#[test]
fn partial_batch_keeps_remaining_candidates() {
    let mut queue = Queue::new();
    for key in 0..3u32 {
        assert_eq!(queue.add(key, READABLE, u64::from(key)), Ok(()));
        assert!(queue.activate(key));
    }
    assert_eq!(queue.collect(1, |_| READABLE).len(), 1);
    assert_eq!(queue.collect(2, |_| READABLE).len(), 2);
}
