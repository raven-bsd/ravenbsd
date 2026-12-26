// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Static manifest for the built-in Storage module.

use raven_setup::catalog::ModuleKind;
use raven_setup::sdk::{ModuleManifest, PackagingMetadata};
use raven_setup::wire::ProtocolRange;

/// Return the installed Storage module manifest.
pub fn manifest() -> ModuleManifest {
    ModuleManifest {
        id: "raven-module-storage".to_owned(),
        kind: ModuleKind::Class,
        title: "Storage".to_owned(),
        version: "1.0.0".to_owned(),
        disabled: false,
        class: Some("storage".to_owned()),
        own_class: None,
        target_class: None,
        target_category: None,
        category: "storage".to_owned(),
        category_title: Some("Storage".to_owned()),
        navigation_order: 40,
        mode: Some("storage".to_owned()),
        protocol: ProtocolRange::new(
            raven_setup::wire::ProtocolVersion::new(1, 0),
            raven_setup::wire::ProtocolVersion::new(1, 1),
        ),
        executable: "storage-module".to_owned(),
        service_identity: "raven-setup-storage".to_owned(),
        service_args: Vec::new(),
        privileges: vec![
            "storage.inventory".to_owned(),
            "storage.mount".to_owned(),
            "storage.format".to_owned(),
        ],
        capabilities: vec![
            "storage.inventory".to_owned(),
            "storage.mount".to_owned(),
            "storage.unmount".to_owned(),
            "storage.format".to_owned(),
        ],
        dependencies: Vec::new(),
        provides: Vec::new(),
        resources: Vec::new(),
        packaging: Some(PackagingMetadata {
            package: Some("raven-module-storage".to_owned()),
            license: Some("BSD-3-Clause".to_owned()),
            provenance: Some("userland/servers/raven-module-storage".to_owned()),
        }),
        pages: Vec::new(),
        capability_meta: Vec::new(),
    }
}
