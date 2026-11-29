// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `mkdtemp(3)`.

use raven_libc_abi::errno::{EEXIST, EINVAL};
use raven_libc_platform::Errno as PlatformErrno;

const MAX_TRIES: usize = 10_000;

fn mkdtemp_impl<F, R>(
    _template: &mut [u8],
    _mkdir: &mut F,
    _random: &mut R,
) -> Result<(), PlatformErrno>
where
    F: FnMut(&[u8], u32) -> Result<(), PlatformErrno>,
    R: FnMut(&mut [u8; 6]),
{
    Err(PlatformErrno(EINVAL as u16))
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
#[path = "mkdtemp_ut.rs"]
mod tests;
