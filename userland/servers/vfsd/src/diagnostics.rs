// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Routine successful-operation diagnostics, separate from errors/control replies.

/// Emit a routine operation trace only when the handler's explicit tracing is enabled.
/// The callback keeps formatting and output out of the default hot path.
pub(crate) fn operation_trace(enabled: bool, emit: impl FnOnce()) {
    if enabled {
        emit();
    }
}

#[cfg(test)]
#[path = "diagnostics_ut.rs"]
mod tests;
