// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! No-allocation parser for the RavenBSD kernel command line.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

mod imp;

pub use imp::*;
