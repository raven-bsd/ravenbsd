// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! One outstanding control request to the optional WLAN provider.
enum State<Q, R> {
    Idle,
    Queued(Q),
    Running(bool),
    Finished(bool, R),
}

pub(crate) struct WlanControl<Q, R>(State<Q, R>);

impl<Q, R> WlanControl<Q, R> {
    pub(crate) const fn new() -> Self {
        Self(State::Idle)
    }

    pub(crate) fn submit(&mut self, request: Q) -> bool {
        if !matches!(self.0, State::Idle) {
            return false;
        }
        self.0 = State::Queued(request);
        true
    }

    pub(crate) fn take_request(&mut self) -> Option<Q> {
        if !matches!(self.0, State::Queued(_)) {
            return None;
        }
        let State::Queued(request) = core::mem::replace(&mut self.0, State::Running(true)) else {
            unreachable!();
        };
        Some(request)
    }

    pub(crate) fn finish(&mut self, result: R) {
        let State::Running(current) = self.0 else {
            unreachable!("WLAN worker finished without a request");
        };
        self.0 = State::Finished(current, result);
    }

    pub(crate) fn take_result(&mut self) -> Option<(bool, R)> {
        if !matches!(self.0, State::Finished(..)) {
            return None;
        }
        let State::Finished(current, result) = core::mem::replace(&mut self.0, State::Idle) else {
            unreachable!();
        };
        Some((current, result))
    }

    pub(crate) fn invalidate(&mut self) {
        match &mut self.0 {
            State::Running(current) | State::Finished(current, _) => *current = false,
            State::Queued(_) => self.0 = State::Idle,
            State::Idle => {}
        }
    }
}
