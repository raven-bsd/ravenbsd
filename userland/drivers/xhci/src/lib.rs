// SPDX-License-Identifier: BSD-3-Clause
//! Guest USB class bindings. The controller handles DMA and event ownership.
#![no_std]
#![forbid(unsafe_code)]
extern crate alloc;
pub mod capture;
pub mod feature;
#[cfg(target_os = "none")]
pub mod pcm;
pub mod streaming;
