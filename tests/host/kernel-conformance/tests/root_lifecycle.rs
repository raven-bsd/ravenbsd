// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host conformance runner for `kernel/src/memory/root_lifecycle.rs`.
//!
//! The module is shared by the x86-64 and AArch64 schedulers and MMU switch paths; compiling it
//! directly lets the host model exercise activation exclusion, in-progress switch visibility and
//! retirement drains without a bare-metal target.

#[path = "../../../../kernel/src/memory/root_lifecycle.rs"]
mod root_lifecycle;
