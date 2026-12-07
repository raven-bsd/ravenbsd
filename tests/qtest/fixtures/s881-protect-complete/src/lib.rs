// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host conformance runner for `kernel/src/memory/protect_complete.rs`.
//!
//! The crate compiles the kernel module directly, so the completion contract is tested on the
//! host without the bare-metal kernel target.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

#[path = "../../../../../kernel/src/memory/protect_complete.rs"]
mod protect_complete;

pub use protect_complete::protect_result;
