// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Hosted Pi radio services. Controller access belongs to the hosting process.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;
pub mod discovery;
pub mod hci;

#[cfg(feature = "protected-bonds")]
pub mod bonds;
#[cfg(feature = "firmware")]
pub mod firmware;
pub mod keyboard;
mod l2cap;
pub mod scheme;
#[cfg(feature = "firmware")]
pub mod session;
#[cfg(feature = "protected-storage")]
pub mod storage;
pub mod wlan;

#[cfg(test)]
mod tests;
