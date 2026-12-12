// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pure probe and ring-buffer model for the RavenBSD DTrace provider.
//!
//! The kernel includes this crate's `lib.rs` through a `#[path]` attribute (the same pattern as
//! `raven-evq-core`) and hosts the real state; the host tests drive the same code without a kernel.
//! The ring is a single-producer/single-consumer lock-free queue: each CPU owns one ring and the
//! consumer serialises its drains.

#![cfg_attr(not(test), no_std)]
#![deny(unsafe_op_in_unsafe_fn)]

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
// The kernel includes this file as a private module and names items through `model::`; the host
// consumer crate uses these re-exports, so the kernel build sees them as unused imports.
#[allow(unused_imports)]
pub use ring::{CpuStats, PATH_BYTES, PATH_FAULT, PATH_TRUNCATED, Record, Ring};
#[allow(unused_imports)]
pub use syscall::{PathSource, SyscallInfo, name, path_source};
pub use target::Target;
