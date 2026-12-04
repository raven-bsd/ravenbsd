// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host conformance tests for the kernel process-break state machine (K657-1).
//!
//! The crate compiles `kernel/src/memory/program_break.rs` directly, so the tested state machine
//! is exactly the code the kernel links. The tests live in the kernel module's `_ut.rs` file and
//! assert the NetBSD `sys_obreak` / `brk.2` contract: page-rounded growth and shrink, the
//! byte-exact query, `RLIMIT_DATA`, `ENOMEM` on a zero break and `EINVAL` below the initial
//! break.

#[path = "../../../../kernel/src/memory/program_break.rs"]
mod program_break;

pub use program_break::*;
