// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Static manifest for the built-in Packages module.

use raven_setup::catalog::ModuleKind;
use raven_setup::sdk::{ModuleManifest, PackagingMetadata};
use raven_setup::wire::ProtocolRange;

/// Return the installed Packages module manifest.
pub fn manifest() -> ModuleManifest {
    ModuleManifest {
        id: "raven-module-packages".to_owned(),
        kind: ModuleKind::Class,
        title: "Packages".to_owned(),
        version: "1.0.0".to_owned(),
        disabled: true,
        class: Some("packages".to_owned()),
        own_class: None,
        target_class: None,
        target_category: None,
        category: "software".to_owned(),
        category_title: Some("Software".to_owned()),
        navigation_order: 10,
        mode: Some("packages".to_owned()),
        protocol: ProtocolRange::new(
            raven_setup::wire::ProtocolVersion::new(1, 0),
            raven_setup::wire::ProtocolVersion::new(1, 1),
        ),
        executable: "packages-module".to_owned(),
        service_identity: "raven-setup-packages".to_owned(),
        service_args: Vec::new(),
        privileges: vec![
            "rpx.inspect".to_owned(),
            "rpx.plan".to_owned(),
            "rpx.apply".to_owned(),
        ],
        capabilities: vec!["packages.inspect".to_owned(), "packages.action".to_owned()],
        dependencies: Vec::new(),
        provides: Vec::new(),
        resources: Vec::new(),
        packaging: Some(PackagingMetadata {
            package: Some("raven-module-packages".to_owned()),
            license: Some("BSD-3-Clause".to_owned()),
            provenance: Some("userland/servers/raven-module-packages".to_owned()),
        }),
        pages: Vec::new(),
        capability_meta: Vec::new(),
    }
}
