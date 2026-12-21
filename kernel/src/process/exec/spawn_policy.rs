// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pure decisions shared with the host spawn unit tests.

use raven_abi::errno::Errno;

pub(crate) const SET_UID: u32 = 0o4000;
pub(crate) const SET_GID: u32 = 0o2000;

pub(crate) fn transition(
    mode: u32,
    trusted: bool,
    suppress: bool,
    nosuid: bool,
) -> Result<u32, Errno> {
    let bits = mode & (SET_UID | SET_GID);
    if bits != 0 && !trusted {
        return Err(Errno::EPERM);
    }
    Ok(if suppress || nosuid { 0 } else { bits })
}

pub(crate) fn image_end(
    bias: u64,
    segments: impl IntoIterator<Item = (u64, u64)>,
) -> Result<u64, Errno> {
    let mut end = 0;
    for (address, len) in segments {
        if len != 0 {
            let last = bias
                .checked_add(address)
                .and_then(|v| v.checked_add(len))
                .and_then(|v| v.checked_next_multiple_of(raven_abi::PAGE_SIZE as u64))
                .ok_or(Errno::ENOEXEC)?;
            end = end.max(last);
        }
    }
    Ok(end)
}

pub(crate) fn bootstrap(base: u64, offset: Option<u64>) -> u64 {
    if base == 0 { 0 } else { offset.unwrap_or(0) }
}

pub(crate) fn start(stack: u64, argument: u64, extended: bool) -> Result<(), Errno> {
    if stack != argument || extended {
        return Err(Errno::EPERM);
    }
    Ok(())
}
