// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Wire protocol identifiers for `raven-setup`.
//!
//! Messages are versioned JSON carried over Raven IPC/schema transports. The wire definitions
//! and compatibility rules live in `architecture/raven-setup/protocol.md` in
//! `ravenbsd-prjmgmt`.

/// Protocol family name carried in every request and response envelope.
pub const PROTOCOL_NAME: &str = "raven-setup";

/// Major protocol version. Incompatible message-shape changes increment this value.
pub const PROTOCOL_MAJOR: u16 = 1;

/// Minor protocol version. Backwards-compatible additions increment this value.
pub const PROTOCOL_MINOR: u16 = 0;
