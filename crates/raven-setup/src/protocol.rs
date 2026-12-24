// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Wire protocol types for `raven-setup`.
//!
//! The protocol lives in the independent `raven-setup-protocol` crate so executable module
//! packages and frontends can share it without linking control-plane internals. This module
//! re-exports that contract for `raven-setup` clients.

pub use raven_setup_protocol::*;

#[cfg(test)]
#[path = "protocol_ut.rs"]
mod tests;
