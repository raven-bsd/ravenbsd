// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Static manifest for the built-in System module.

use raven_setup::catalog::ModuleKind;
use raven_setup::sdk::{ModuleManifest, PackagingMetadata};
use raven_setup::wire::ProtocolRange;

/// Return the installed System module manifest.
pub fn manifest() -> ModuleManifest {
    ModuleManifest {
        id: "raven-module-system".to_owned(),
        kind: ModuleKind::Class,
        title: "System".to_owned(),
        version: "1.0.0".to_owned(),
        disabled: false,
        class: Some("system".to_owned()),
        own_class: None,
        target_class: None,
        target_category: None,
        category: "system".to_owned(),
        category_title: Some("System".to_owned()),
        navigation_order: 10,
        mode: Some("system".to_owned()),
        protocol: ProtocolRange::new(
            raven_setup::wire::ProtocolVersion::new(1, 0),
            raven_setup::wire::ProtocolVersion::new(1, 1),
        ),
        executable: "system-module".to_owned(),
        service_identity: "raven-setup-system".to_owned(),
        service_args: Vec::new(),
        privileges: vec![
            "sys.hostname.read".to_owned(),
            "sys.hostname.write".to_owned(),
        ],
        capabilities: vec!["system.info".to_owned(), "system.hostname".to_owned()],
        dependencies: Vec::new(),
        provides: Vec::new(),
        resources: Vec::new(),
        packaging: Some(PackagingMetadata {
            package: Some("raven-module-system".to_owned()),
            license: Some("BSD-3-Clause".to_owned()),
            provenance: Some("userland/servers/raven-module-system".to_owned()),
        }),
        pages: Vec::new(),
        capability_meta: Vec::new(),
    }
}
