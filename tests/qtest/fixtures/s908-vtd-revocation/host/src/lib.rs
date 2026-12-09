// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host proof for the S908 VT-d revocation retention state machine.
//!
//! The kernel module is compiled into this test crate unchanged, so the tests
//! exercise the production source rather than a copy.

extern crate alloc;

// The library target exists only to compile the kernel module for its tests;
// the non-test build intentionally uses none of its items.
#[allow(dead_code)]
#[path = "../../../../../../kernel/src/arch/x86_64/vtd_revocation.rs"]
mod vtd_revocation;
