// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{Errno, UserSlice, usercopy};

/// Publish only the records returned, after releasing all snapshot locks.
pub(super) fn write(address: u64, bytes: &[u8]) -> Result<(), Errno> {
    if bytes.is_empty() {
        return Ok(());
    }
    // A private file-backed destination may need interruptible pager service.
    usercopy::copy_to_user_prepared(UserSlice::new(address, bytes.len() as u64)?, bytes)
}
