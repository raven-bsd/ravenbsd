// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host conformance runner for the temporary root activation protocol.
//!
//! Compiles the production `root_lifecycle.rs` and `temporary_root.rs` modules directly so the
//! borrowing, activation publication, boundary hooks and restoration outcomes are exercised on
//! the host as well as on the bare-metal selftest paths.

#[path = "../../../../kernel/src/memory/root_lifecycle.rs"]
mod root_lifecycle;
#[path = "../../../../kernel/src/memory/temporary_root.rs"]
mod temporary_root;
