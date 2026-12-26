// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Static manifest for the built-in module.

use raven_setup::catalog::ModuleKind;
use raven_setup::sdk::{ModuleManifest, PackagingMetadata};
use raven_setup::wire::ProtocolRange;

/// Return the installed Date & Time module manifest.
pub fn manifest() -> ModuleManifest {
    ModuleManifest {
        id: "raven-module-time".to_owned(),
        kind: ModuleKind::Class,
        title: "Date & Time".to_owned(),
        version: "1.0.0".to_owned(),
        disabled: false,
        class: Some("time".to_owned()),
        own_class: None,
        target_class: None,
        target_category: None,
        category: "system".to_owned(),
        category_title: Some("System".to_owned()),
        navigation_order: 20,
        mode: Some("time".to_owned()),
        protocol: ProtocolRange::new(
            raven_setup::wire::ProtocolVersion::new(1, 0),
            raven_setup::wire::ProtocolVersion::new(1, 1),
        ),
        executable: "time-module".to_owned(),
        service_identity: "raven-setup-time".to_owned(),
        service_args: Vec::new(),
        privileges: vec!["clock.read".to_owned(), "clock.write".to_owned()],
        capabilities: vec![
            "time.status".to_owned(),
            "time.zones".to_owned(),
            "time.configure".to_owned(),
        ],
        dependencies: Vec::new(),
        provides: Vec::new(),
        resources: Vec::new(),
        packaging: Some(PackagingMetadata {
            package: Some("raven-module-time".to_owned()),
            license: Some("BSD-3-Clause".to_owned()),
            provenance: Some("userland/servers/raven-module-time".to_owned()),
        }),
        pages: Vec::new(),
        capability_meta: Vec::new(),
    }
}
