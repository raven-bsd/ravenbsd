// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! FreeBSD kern_exec.c and kern_exit.c share SINGLE_EXIT. Raven keeps the
//! elected kernel thread id through the final register write. The process
//! state lock serializes election with exit and thread admission. The inner
//! transition lock serializes the last exit request with frame installation.

/// The user context a successful exec installs on syscall return.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecContext {
    /// New user entry point.
    pub entry: u64,
    /// New user stack pointer (the C8 block).
    pub stack: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Transition {
    Idle,
    Retiring(u64),
    Ready(u64),
    Exit(u64, i32),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ExitDecision {
    Teardown(i32),
    Deferred,
    AlreadyRequested,
}

impl Transition {
    pub(crate) fn busy(&self) -> bool {
        !matches!(self, Self::Idle)
    }

    /// The caller holds process.state through terminal publication. A sibling
    /// must never enter a second quiescence wait for the owner.
    pub(crate) fn request_exit(&mut self, thread: Option<u64>, code: i32) -> ExitDecision {
        match *self {
            Self::Idle => ExitDecision::Teardown(code),
            Self::Exit(owner, first) if Some(owner) == thread => ExitDecision::Teardown(first),
            Self::Exit(..) => ExitDecision::AlreadyRequested,
            Self::Retiring(owner) | Self::Ready(owner) if Some(owner) == thread => {
                ExitDecision::Teardown(code)
            }
            Self::Retiring(owner) | Self::Ready(owner) => {
                *self = Self::Exit(owner, code);
                ExitDecision::Deferred
            }
        }
    }

    pub(super) fn ready(&mut self) {
        if let Self::Retiring(owner) = *self {
            *self = Self::Ready(owner);
        }
    }

    /// The callback writes the complete saved frame under the transition
    /// lock. Only after it returns can another thread be admitted.
    pub(super) fn finish(
        &mut self,
        thread: u64,
        context: ExecContext,
        install: impl FnOnce(ExecContext),
    ) -> Result<bool, i32> {
        match *self {
            Self::Ready(owner) if owner == thread => {
                install(context);
                *self = Self::Idle;
                Ok(true)
            }
            Self::Exit(owner, code) if owner == thread => Err(code),
            _ => Ok(false),
        }
    }
}
