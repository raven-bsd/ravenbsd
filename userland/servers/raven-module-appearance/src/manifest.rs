// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Static manifest for the built-in Appearance module.

use raven_setup::catalog::ModuleKind;
use raven_setup::sdk::{ModuleManifest, PackagingMetadata};
use raven_setup::wire::ProtocolRange;

/// Return the installed Appearance module manifest.
pub fn manifest() -> ModuleManifest {
    ModuleManifest {
        id: "raven-module-appearance".to_owned(),
        kind: ModuleKind::Class,
        title: "Appearance".to_owned(),
        version: "1.0.0".to_owned(),
        disabled: false,
        class: Some("appearance".to_owned()),
        own_class: None,
        target_class: None,
        target_category: None,
        category: "appearance".to_owned(),
        category_title: Some("Appearance".to_owned()),
        navigation_order: 70,
        mode: Some("appearance".to_owned()),
        protocol: ProtocolRange::new(
            raven_setup::wire::ProtocolVersion::new(1, 0),
            raven_setup::wire::ProtocolVersion::new(1, 1),
        ),
        executable: "appearance-module".to_owned(),
        service_identity: "raven-setup-appearance".to_owned(),
        service_args: Vec::new(),
        privileges: vec!["theme.read".to_owned(), "theme.write".to_owned()],
        capabilities: vec![
            "themes.list".to_owned(),
            "themes.current".to_owned(),
            "themes.set".to_owned(),
        ],
        dependencies: Vec::new(),
        provides: Vec::new(),
        resources: Vec::new(),
        packaging: Some(PackagingMetadata {
            package: Some("raven-module-appearance".to_owned()),
            license: Some("BSD-3-Clause".to_owned()),
            provenance: Some("userland/servers/raven-module-appearance".to_owned()),
        }),
        pages: Vec::new(),
        capability_meta: Vec::new(),
    }
}

#[cfg(test)]
#[path = "manifest_ut.rs"]
mod tests;
