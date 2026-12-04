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
