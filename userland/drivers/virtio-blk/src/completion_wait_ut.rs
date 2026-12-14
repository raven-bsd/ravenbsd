// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
use super::*;

#[test]
fn dedicated_irq_wakes_a_fast_completion_without_a_timer_quantum() {
    let deadline = COMPLETION_TIMEOUT_NS;
    assert_eq!(
        completion_action(0, 0, true, 0, deadline),
        CompletionAction::Interrupt(COMPLETION_RECHECK_NS),
        "an owned MSI-X completion must not be delayed by a fixed sleep"
    );
    // The IRQ wakes after 10us; the driver must then inspect the ring, not
    // wait out a 1ms timer or assume that the interrupt means the I/O succeeded.
    assert_eq!(
        completion_action(1, 0, true, 10_000, deadline),
        CompletionAction::Complete
    );
}

#[test]
fn a_lost_irq_still_rechecks_the_ring_within_the_original_fallback_interval() {
    assert_eq!(
        completion_action(9, 9, true, 100, 2_000_000_100),
        CompletionAction::Interrupt(1_000_000)
    );
    assert_eq!(
        completion_action(10, 9, true, 1_000_100, 2_000_000_100),
        CompletionAction::Complete
    );
}

#[test]
fn legacy_polling_retains_its_bound_without_using_a_released_irq() {
    assert_eq!(
        completion_action(7, 7, false, 0, COMPLETION_TIMEOUT_NS),
        CompletionAction::Sleep(1_000_000)
    );
    assert_eq!(
        completion_action(7, 7, false, 1_999_999_999, COMPLETION_TIMEOUT_NS),
        CompletionAction::Sleep(1)
    );
    assert_eq!(
        completion_action(7, 7, false, COMPLETION_TIMEOUT_NS, COMPLETION_TIMEOUT_NS),
        CompletionAction::Timeout
    );
}

#[test]
fn spurious_interrupts_cannot_renew_or_exceed_the_request_deadline() {
    for now in [1, 100_000, 1_999_999_990] {
        assert_eq!(
            completion_action(42, 42, true, now, COMPLETION_TIMEOUT_NS),
            CompletionAction::Interrupt((COMPLETION_TIMEOUT_NS - now).min(COMPLETION_RECHECK_NS))
        );
    }
    for now in [COMPLETION_TIMEOUT_NS, COMPLETION_TIMEOUT_NS + 1, u64::MAX] {
        assert_eq!(
            completion_action(42, 42, true, now, COMPLETION_TIMEOUT_NS),
            CompletionAction::Timeout
        );
    }
}

#[test]
fn ring_progress_not_irq_count_decides_completion_and_wraparound() {
    for irq in [false, true] {
        assert_eq!(
            completion_action(0, u16::MAX, irq, 0, COMPLETION_TIMEOUT_NS),
            CompletionAction::Complete
        );
        assert_eq!(
            completion_action(8, 6, irq, 0, COMPLETION_TIMEOUT_NS),
            CompletionAction::Malformed
        );
        assert_eq!(
            completion_action(5, 6, irq, 0, COMPLETION_TIMEOUT_NS),
            CompletionAction::Malformed
        );
    }
}
