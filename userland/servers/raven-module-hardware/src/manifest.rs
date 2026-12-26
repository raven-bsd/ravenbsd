// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Static manifest for the built-in module.

use raven_setup::catalog::ModuleKind;
use raven_setup::sdk::{ModuleManifest, PackagingMetadata};
use raven_setup::wire::ProtocolRange;

/// Return the installed CMDB module manifest.
pub fn manifest() -> ModuleManifest {
    ModuleManifest {
        id: "raven-module-hardware".to_owned(),
        kind: ModuleKind::Class,
        title: "CMDB".to_owned(),
        version: "1.0.0".to_owned(),
        disabled: false,
        class: Some("hardware".to_owned()),
        own_class: None,
        target_class: None,
        target_category: None,
        category: "cmdb".to_owned(),
        navigation_order: 50,
        mode: Some("hardware".to_owned()),
        protocol: ProtocolRange::new(
            raven_setup::wire::ProtocolVersion::new(1, 0),
            raven_setup::wire::ProtocolVersion::new(1, 1),
        ),
        executable: "hardware-module".to_owned(),
        service_identity: "raven-setup-hardware".to_owned(),
        service_args: Vec::new(),
        privileges: vec![
            "hardware.inventory".to_owned(),
            "hardware.asset".to_owned(),
            "hardware.snapshot".to_owned(),
        ],
        capabilities: vec![
            "hardware.inventory".to_owned(),
            "hardware.asset".to_owned(),
            "hardware.snapshot".to_owned(),
        ],
        dependencies: Vec::new(),
        provides: Vec::new(),
        resources: Vec::new(),
        packaging: Some(PackagingMetadata {
            package: Some("raven-module-hardware".to_owned()),
            license: Some("BSD-3-Clause".to_owned()),
            provenance: Some("userland/servers/raven-module-hardware".to_owned()),
        }),
        pages: Vec::new(),
        capability_meta: Vec::new(),
    }
}
