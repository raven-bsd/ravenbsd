// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Module root the kernel includes with `#[path = ".../model.rs"]`.
//!
//! The kernel cannot include `lib.rs` directly: this crate declares `#![no_std]` for the
//! `target_os = "none"` build, and a crate-level attribute is rejected when the file is included
//! as a private module. The module list is therefore kept here and mirrored by `lib.rs`.

pub mod capture;
pub mod capture_abi;
pub mod capture_boot;
pub mod capture_gate;
pub mod capture_serial;
pub mod capture_session;
pub mod probe;
pub mod ring;
pub mod syscall;
pub mod target;

pub use probe::{PROBES, Probe, ProbeInfo, probe};
// Only the items the kernel names through `model::`; the complete public API is in `lib.rs`.
pub use ring::{CpuStats, PATH_FAULT, PATH_TRUNCATED, Record, Ring};
pub use target::Target;
