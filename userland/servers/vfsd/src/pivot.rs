// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Root pivot for the vfsd mount table.

use raven_abi::errno::Errno;
use raven_vfs_core::MountTable;

/// Replace the root mount with `scheme`, preserving every non-root mount id.
///
/// The replacement is a clone with one changed row: every non-root mount keeps its id, and the
/// new root receives a fresh id from the table's monotonic allocator. The caller publishes the
/// replacement atomically; the original table is untouched, so a held descriptor keeps the
/// routing identity it resolved under.
#[allow(dead_code)] // the mount handler is target-only; the host build omits it
pub(crate) fn pivot_root(
    table: &MountTable,
    scheme: &str,
    policy: u32,
) -> Result<MountTable, Errno> {
    let mut replacement = table.clone();
    replacement.replace_root_with_policy(scheme, policy)?;
    Ok(replacement)
}

#[cfg(test)]
#[path = "pivot_ut.rs"]
mod tests;
