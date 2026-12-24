// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Raven Setup Date & Time class module backed by the system clock and sntpd service state.

pub mod manifest;
pub mod module;

pub use manifest::manifest;
pub use module::{ClockState, LiveTimeBackend, NtpStatus, TimeBackend, TimeModule};
