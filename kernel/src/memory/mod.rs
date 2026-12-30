// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Kernel memory management.
//!
//! The frame allocator, page tables, heap, MMIO window and the user address-space code compile
//! for both architectures; the user mapping layer selects the architecture's page encoding.

pub mod aslr;
pub mod aspace;
#[allow(dead_code)] // The alloc/free API is consumed by S05/S06.
pub mod frame;
pub mod heap;
#[cfg(target_arch = "x86_64")]
pub mod km01_a01_selftest;
pub mod km01_a02_selftest;
#[cfg(target_arch = "aarch64")]
pub mod km01_a03_selftest;
pub mod km01_a05_selftest;
pub mod km01_selftest;
pub(crate) mod mapping_pin;
pub mod mmio;
pub mod pager;
pub mod paging;
pub mod program_break;
#[cfg(target_arch = "x86_64")]
pub mod program_break_selftest;
pub mod protect_complete;
pub mod root_lifecycle;
pub(crate) mod selftest_roots;
pub mod table_reader;
pub mod table_retire;
pub mod temporary_root;
pub mod uspace;
#[cfg(target_arch = "x86_64")]
pub mod uspace_selftest;
