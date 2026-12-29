// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host conformance runner for `kernel/src/memory/protect_complete.rs`.
//!
//! The module holds the ASID ownership and completion policy shared with the AArch64 MMU and
//! root-destruction paths. Compiling it directly lets the host tests exercise the root lease
//! retirement and invalidation ordering without a bare-metal target.

#[path = "../../../../kernel/src/memory/protect_complete.rs"]
mod protect_complete;
