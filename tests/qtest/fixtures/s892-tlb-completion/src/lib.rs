// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host conformance runner for the kernel TLB completion and ASID ownership contract.
//!
//! The crate compiles the kernel module directly, so the failure policy and the ASID allocator
//! are tested on the host without the bare-metal kernel target.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

#[path = "../../../../../kernel/src/memory/protect_complete.rs"]
mod protect_complete;

pub use protect_complete::{
    AsidAssignment, AsidLease, AsidTable, FrameDisposition, TlbWait, protect_result,
    targets_cpu, unmap_disposition, unmap_result,
};
