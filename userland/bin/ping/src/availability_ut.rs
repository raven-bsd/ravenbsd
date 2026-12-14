// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Controls over ping's actual endpoint-acquisition policy.

use super::*;
use std::vec::Vec;

#[derive(Default)]
struct Model {
    now: u64,
    ready_at: u64,
    opens: usize,
    open_limit: Option<usize>,
    waits: Vec<u64>,
    open_error: Option<Errno>,
    clock_error: Option<Errno>,
    wait_error: Option<Errno>,
    frozen: bool,
    backwards: bool,
}

impl Endpoint for Model {
    type Connection = u32;

    fn open(&mut self) -> Result<u32, Errno> {
        self.opens += 1;
        assert!(self.open_limit.is_none_or(|limit| self.opens <= limit));
        if let Some(error) = self.open_error {
            return Err(error);
        }
        if self.now >= self.ready_at {
            Ok(42)
        } else {
            Err(Errno::ENOENT)
        }
    }

    fn now_ms(&mut self) -> Result<u64, Errno> {
        self.clock_error.map_or(Ok(self.now), Err)
    }

    fn wait_ms(&mut self, milliseconds: u64) -> Result<(), Errno> {
        self.waits.push(milliseconds);
        if self.backwards {
            self.now -= 1;
        } else if !self.frozen {
            self.now += milliseconds;
        }
        self.wait_error.map_or(Ok(()), Err)
    }
}

#[test]
fn a_ready_provider_needs_one_open_and_no_sleep() {
    let mut model = Model::default();
    assert_eq!(acquire(&mut model, 0, 100), Ok(42));
    assert_eq!(model.opens, 1);
    assert!(model.waits.is_empty());
}

#[test]
fn an_absent_provider_can_start_without_relogin_or_a_new_budget() {
    let mut model = Model {
        ready_at: 25,
        ..Model::default()
    };
    assert_eq!(acquire(&mut model, 0, 100), Ok(42));
    assert_eq!(model.opens, 4);
    assert_eq!(model.waits, [10, 10, 10]);
    assert_eq!(model.now, 30);
    assert_eq!(100 - model.now, 70, "probe must use the original deadline");
}

#[test]
fn every_nonabsence_error_is_returned_immediately() {
    for error in [
        Errno::EACCES,
        Errno::EPERM,
        Errno::EIO,
        Errno::EPROTO,
        Errno::EAGAIN,
    ] {
        let mut model = Model {
            open_error: Some(error),
            ..Model::default()
        };
        assert_eq!(acquire(&mut model, 0, 100), Err(error));
        assert_eq!(model.opens, 1);
        assert!(model.waits.is_empty());
    }
}

#[test]
fn a_missing_provider_times_out_without_an_open_at_the_deadline() {
    let mut model = Model {
        ready_at: 20,
        ..Model::default()
    };
    assert_eq!(acquire(&mut model, 0, 20), Err(Errno::ETIMEDOUT));
    assert_eq!(model.opens, 2);
    assert_eq!(model.now, 20);
}

#[test]
fn short_remaining_budgets_are_not_rounded_up_or_reset() {
    let mut model = Model {
        now: 7,
        ready_at: 11,
        ..Model::default()
    };
    assert_eq!(acquire(&mut model, 0, 10), Err(Errno::ETIMEDOUT));
    assert_eq!(model.waits, [3]);
    assert_eq!(model.now, 10);
    assert_eq!(model.opens, 1);
}

#[test]
fn stopped_clocks_and_interrupted_waits_have_an_independent_attempt_bound() {
    for interrupted in [false, true] {
        let mut model = Model {
            ready_at: 1,
            frozen: true,
            open_limit: Some(3),
            wait_error: if interrupted {
                Some(Errno::EINTR)
            } else {
                None
            },
            ..Model::default()
        };
        assert_eq!(acquire(&mut model, 0, 20), Err(Errno::ETIMEDOUT));
        assert_eq!(model.opens, 3);
        assert_eq!(model.waits.len(), 3);
    }
}

#[test]
fn clock_and_wait_failures_and_clock_reversal_fail_closed() {
    let mut model = Model {
        clock_error: Some(Errno::EIO),
        ..Model::default()
    };
    assert_eq!(acquire(&mut model, 0, 20), Err(Errno::EIO));
    assert_eq!(model.opens, 0);
    let mut model = Model {
        ready_at: 100,
        wait_error: Some(Errno::EPERM),
        ..Model::default()
    };
    assert_eq!(acquire(&mut model, 0, 20), Err(Errno::EPERM));
    assert_eq!(model.opens, 1);
    let mut model = Model {
        now: 10,
        ready_at: 100,
        backwards: true,
        ..Model::default()
    };
    assert_eq!(acquire(&mut model, 10, 30), Err(Errno::EIO));
    assert_eq!(model.opens, 1);
}

#[test]
fn invalid_or_expired_budgets_never_open_anything() {
    for (started, deadline, error) in [
        (1, 0, Errno::EINVAL),
        (0, crate::MAX_TIMEOUT_SECS * 1000 + 1, Errno::EINVAL),
        (0, 0, Errno::ETIMEDOUT),
    ] {
        let mut model = Model::default();
        assert_eq!(acquire(&mut model, started, deadline), Err(error));
        assert_eq!(model.opens, 0);
    }
}
