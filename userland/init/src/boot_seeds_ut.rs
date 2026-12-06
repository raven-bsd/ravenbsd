// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host regression: the platform device launcher is not on the initfs bootstrap path.

use crate::boot_seeds::bootstrap_seeds;

#[test]
fn the_platform_launcher_is_seeded_only_for_a_ufs_root() {
    assert!(
        !bootstrap_seeds(false).contains(&"devd"),
        "an initfs-rooted boot must not seed devd in the bootstrap"
    );
    assert!(
        bootstrap_seeds(true).contains(&"devd"),
        "a UFS pivot boot must seed devd for the block driver"
    );
}

#[test]
fn procfs_registers_before_vfsd_snapshots_the_scheme_namespace() {
    let seeds = bootstrap_seeds(true);
    let procfsd = seeds
        .iter()
        .position(|seed| *seed == "procfsd")
        .expect("the UFS boot must seed procfsd so proc: exists before vfsd starts");
    let vfsd = seeds
        .iter()
        .position(|seed| *seed == "vfsd")
        .expect("the UFS boot must seed vfsd");
    assert!(
        procfsd < vfsd,
        "procfsd must start before vfsd, which snapshots the live scheme names at creation"
    );
}
