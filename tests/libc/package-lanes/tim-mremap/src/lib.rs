// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! K655 host harness: compile the product `mremap` core from the exact source path
//! so the target-only `raven-libc` platform module does not need a host-test
//! registration outside the ticket's Owns.

#![allow(dead_code)]

extern crate alloc;

#[path = "../../../../../libc/ravenlibc/crates/raven-libc/src/platform/mmap.rs"]
mod mremap;
