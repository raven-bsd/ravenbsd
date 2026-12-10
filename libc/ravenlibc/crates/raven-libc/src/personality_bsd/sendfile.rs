// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! FreeBSD `sendfile(2)`: the file-to-socket ABI.
//!
//! The LC-20 fix lands the implementation in the following commit. This file exists first so
//! the ABI shape test can compile and fail on the current tree.

#[cfg(test)]
#[path = "sendfile_ut.rs"]
mod tests;
