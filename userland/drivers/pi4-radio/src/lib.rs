// SPDX-License-Identifier: BSD-3-Clause
//! Hosted Pi radio services. Controller access belongs to the hosting process.
#![no_std]
#![forbid(unsafe_code)]

#[cfg(feature = "protected-bonds")]
pub mod bonds;
pub mod keyboard;
mod l2cap;
pub mod scheme;
pub mod wlan;

#[cfg(test)]
mod tests;
