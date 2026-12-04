// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `copy_file_range` contract test.
//!
//! The export itself lives in `personality_linux/copy_file_range.rs` over the
//! `raven-libc-personality-linux` bounce loop; it is already present in
//! `Symbol.map` and `Symbols.list` on the base, so this ticket adds no second
//! definition.  These tests keep the C contract in the raven-libc package
//! test lane named by the K600-207 acceptance command.

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
#[path = "copy_file_range_ut.rs"]
mod tests;
