// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Exercise the kernel's retirement decisions independently of CPU scheduling.

#[path = "../../../kernel/src/process/exec/transition.rs"]
mod transition;

use transition::{ExecContext, ExitDecision, Transition};

const OWNER: u64 = (1 << 32) + 1;
const FRAME: ExecContext = ExecContext {
    entry: 0x400000,
    stack: 0x700000,
};

#[test]
fn exit_before_election_takes_teardown() {
    let mut state = Transition::Idle;
    assert!(!state.busy());
    assert_eq!(state.request_exit(None, 77), ExitDecision::Teardown(77));
}

#[test]
fn deferred_exit_survives_publication_and_repeated_requests() {
    for mut state in [Transition::Retiring(OWNER), Transition::Ready(OWNER)] {
        for requester in [None, Some(1)] {
            let mut race = state;
            assert_eq!(race.request_exit(requester, -9), ExitDecision::Deferred);
            race.ready();
            assert!(race.busy());
            assert_eq!(race.request_exit(None, 97), ExitDecision::AlreadyRequested);
            assert_eq!(race.finish(1, FRAME, |_| unreachable!()), Ok(false));
            assert_eq!(race.finish(OWNER, FRAME, |_| unreachable!()), Err(-9));
            assert_eq!(
                race.request_exit(Some(OWNER), 5),
                ExitDecision::Teardown(-9)
            );
        }
        assert_eq!(
            state.request_exit(Some(OWNER), 15),
            ExitDecision::Teardown(15)
        );
    }
}

#[test]
fn only_the_owner_can_consume_the_frame_once() {
    let mut state = Transition::Retiring(OWNER);
    assert_eq!(state.finish(OWNER, FRAME, |_| unreachable!()), Ok(false));
    state.ready();
    assert_eq!(state.finish(1, FRAME, |_| unreachable!()), Ok(false));
    assert!(state.busy());
    let mut frame = None;
    assert_eq!(
        state.finish(OWNER, FRAME, |ctx| frame = Some(ctx)),
        Ok(true)
    );
    assert_eq!(frame, Some(FRAME));
    assert!(!state.busy());
    assert_eq!(state.finish(OWNER, FRAME, |_| unreachable!()), Ok(false));
}
