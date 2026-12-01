// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the process-break state machine.
//!
//! The expected values come from NetBSD `sys/uvm/uvm_unix.c` `sys_obreak` and `brk.2`:
//! page-rounded allocation, byte-exact query, the `RLIMIT_DATA` bound on the total data
//! segment, `ENOMEM` for a zero break, and no change below the initial break.

use super::*;

const PAGE: u64 = PAGE_SIZE;
const BASE: u64 = 0x0000_0000_4000_0000;
const INFINITE: u64 = u64::MAX;

fn image(len_pages: u64) -> ProgramBreak {
    ProgramBreak::new(BASE.saturating_add(PAGE.saturating_mul(len_pages)))
}

#[test]
fn new_rounds_the_initial_break_up_to_a_page() {
    let state = ProgramBreak::new(BASE.saturating_add(1));
    assert_eq!(state.base(), BASE.saturating_add(PAGE));
    assert_eq!(state.current(), BASE.saturating_add(PAGE));
    assert_eq!(state.mapped_end(), BASE.saturating_add(PAGE));
}

#[test]
fn query_returns_the_byte_exact_break() {
    let mut state = image(1);
    let base = state.mapped_end();
    let grown = state.plan(base.saturating_add(17), INFINITE).unwrap();
    state.commit(grown);
    let change = state
        .plan(state.current().saturating_add(10), INFINITE)
        .unwrap();
    assert_eq!(change.action(), BreakAction::None);
    state.commit(change);
    assert_eq!(state.current(), base.saturating_add(27));
    assert_eq!(state.mapped_end(), base.saturating_add(PAGE));
}

#[test]
fn a_growth_that_crosses_no_page_maps_nothing() {
    let mut state = image(1);
    let base = state.base();
    // Move the byte-exact break into the page first: a page-aligned base plus one byte is a
    // real grow, after which a small downward move stays inside the mapped page.
    let grown = state.plan(base.saturating_add(17), INFINITE).unwrap();
    state.commit(grown);
    let change = state.plan(base.saturating_add(10), INFINITE).unwrap();
    assert_eq!(change.action(), BreakAction::None);
    state.commit(change);
    assert_eq!(state.mapped_end(), base.saturating_add(PAGE));
    assert_eq!(state.current(), base.saturating_add(10));
}

#[test]
fn growth_maps_every_crossed_page_from_the_old_edge() {
    let state = image(1);
    let old_edge = state.mapped_end();
    let change = state
        .plan(
            old_edge
                .saturating_add(PAGE.saturating_mul(3))
                .saturating_add(1),
            INFINITE,
        )
        .unwrap();
    assert_eq!(
        change.action(),
        BreakAction::Grow {
            start: old_edge,
            len: PAGE.saturating_mul(4),
        }
    );
    assert_eq!(change.previous(), old_edge);
}

#[test]
fn shrink_releases_whole_pages_back_to_the_requested_break() {
    let mut state = image(1);
    let base = state.mapped_end();
    let change = state
        .plan(base.saturating_add(PAGE.saturating_mul(4)), INFINITE)
        .unwrap();
    state.commit(change);
    let shrink = state.plan(base.saturating_add(PAGE), INFINITE).unwrap();
    assert_eq!(
        shrink.action(),
        BreakAction::Shrink {
            start: base.saturating_add(PAGE),
            len: PAGE.saturating_mul(3),
        }
    );
}

#[test]
fn an_unchanged_break_is_a_no_op() {
    let state = image(2);
    let change = state.plan(state.current(), INFINITE).unwrap();
    assert_eq!(change.action(), BreakAction::None);
    assert!(!change.establishes());
}

#[test]
fn a_break_below_the_initial_position_is_einval() {
    let state = image(2);
    assert_eq!(
        state.plan(state.base().saturating_sub(PAGE), INFINITE),
        Err(Errno::EINVAL)
    );
}

#[test]
fn a_break_one_byte_below_the_initial_position_is_einval() {
    let state = image(2);
    assert_eq!(
        state.plan(state.base().saturating_sub(1), INFINITE),
        Err(Errno::EINVAL)
    );
}

#[test]
fn a_zero_break_is_enomem() {
    let state = image(2);
    assert_eq!(state.plan(0, INFINITE), Err(Errno::ENOMEM));
}

#[test]
fn rlimit_data_bounds_the_total_data_segment() {
    let state = image(1);
    let limit = PAGE.saturating_mul(4);
    let fits = state.base().saturating_add(limit);
    assert!(state.plan(fits, limit).is_ok());
    assert_eq!(
        state.plan(fits.saturating_add(PAGE), limit),
        Err(Errno::ENOMEM)
    );
}

#[test]
fn a_lowered_limit_does_not_block_shrinking() {
    let mut state = image(1);
    let grown = state
        .plan(
            state.mapped_end().saturating_add(PAGE.saturating_mul(8)),
            INFINITE,
        )
        .unwrap();
    state.commit(grown);
    assert!(state.plan(state.base().saturating_add(PAGE), 0).is_ok());
}

#[test]
fn rounding_overflow_is_enomem() {
    let state = image(1);
    assert_eq!(state.plan(u64::MAX, INFINITE), Err(Errno::ENOMEM));
}

#[test]
fn a_break_beyond_the_user_range_is_enomem() {
    let state = image(1);
    assert_eq!(
        state.plan(USER_END.saturating_add(PAGE), INFINITE),
        Err(Errno::ENOMEM)
    );
}

#[test]
fn plan_is_inert_until_commit() {
    let mut state = image(1);
    let before = state;
    let change = state
        .plan(state.mapped_end().saturating_add(PAGE), INFINITE)
        .unwrap();
    assert_eq!(state, before);
    state.commit(change);
    assert_eq!(state.mapped_end(), before.mapped_end().saturating_add(PAGE));
}

#[test]
fn commit_only_advances_after_a_successful_mapping() {
    let state = image(1);
    let before = state;
    let change = state
        .plan(state.mapped_end().saturating_add(PAGE), INFINITE)
        .unwrap();
    // The address-space adapter failed: the caller drops the change instead of committing.
    let _uncommitted = change;
    assert_eq!(state, before);
}

#[test]
fn reset_starts_from_the_new_image() {
    let mut state = image(1);
    let change = state
        .plan(
            state.mapped_end().saturating_add(PAGE.saturating_mul(2)),
            INFINITE,
        )
        .unwrap();
    state.commit(change);
    state.reset(BASE.saturating_add(PAGE.saturating_mul(3)));
    assert_eq!(state.base(), BASE.saturating_add(PAGE.saturating_mul(3)));
    assert_eq!(state.current(), state.base());
}

#[test]
fn instances_are_isolated() {
    let mut first = image(1);
    let second = image(1);
    let change = first
        .plan(first.mapped_end().saturating_add(PAGE), INFINITE)
        .unwrap();
    first.commit(change);
    assert_eq!(second.current(), second.base());
    assert_ne!(first.current(), second.current());
}

#[test]
fn the_first_call_on_a_spawned_image_establishes_the_base() {
    let mut state = ProgramBreak::empty();
    let requested = BASE.saturating_add(123);
    let change = state.plan(requested, INFINITE).unwrap();
    assert!(change.establishes());
    assert_eq!(change.action(), BreakAction::None);
    assert_eq!(state.current(), 0);
    state.commit(change);
    assert_eq!(state.base(), BASE.saturating_add(PAGE));
    assert_eq!(state.current(), requested);
    assert_eq!(state.mapped_end(), BASE.saturating_add(PAGE));
}
