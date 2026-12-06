// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Bootstrap plan seeds: the services started before the root pivot and the full plan.

use alloc::vec::Vec;

/// Services that every root-capable image starts before the root pivot and the getty plan.
///
/// `procfsd` registers `proc:` before `vfsd` snapshots its scheme namespace, so the boot mount
/// table can attach `/proc` and `vfsd` can proxy it.  A profile that does not stage `procfsd`
/// simply skips it.
pub const BOOTSTRAP_SEEDS: &[&str] = &[
    "logd", "initfsd", "ramfsd", "nulld", "zerod", "randd", "procfsd", "blockd", "fsd-ufs", "vfsd",
];

/// The bootstrap seed list for the current image.
///
/// The platform device launcher (`devd`) probes storage and network functions. It is only on
/// the bootstrap path when the image pivots to a UFS root and needs the block driver before the
/// root is mounted; an initfs-rooted image starts it with the optional services after login.
pub fn bootstrap_seeds(pivot: bool) -> Vec<&'static str> {
    let mut seeds = BOOTSTRAP_SEEDS.to_vec();
    if pivot {
        seeds.push("devd");
    }
    seeds
}
