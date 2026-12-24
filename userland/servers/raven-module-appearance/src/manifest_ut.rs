// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::manifest;

#[test]
fn appearance_manifest_matches_the_preset_catalogue_entry() {
    let manifest = manifest();
    manifest.validate().expect("valid manifest");
    assert_eq!(manifest.id, "raven-module-appearance");
    assert_eq!(manifest.class.as_deref(), Some("appearance"));
    assert_eq!(manifest.category, "appearance");
    assert_eq!(manifest.mode.as_deref(), Some("appearance"));
    assert_eq!(manifest.capabilities.len(), 3);
    assert!(manifest.privileges.contains(&"theme.write".to_owned()));
}
