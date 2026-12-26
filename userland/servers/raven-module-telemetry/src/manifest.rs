// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Static manifest for the built-in module.

use raven_setup::catalog::ModuleKind;
use raven_setup::sdk::{ModuleManifest, PackagingMetadata};
use raven_setup::wire::ProtocolRange;

/// Return the installed Telemetry module manifest.
pub fn manifest() -> ModuleManifest {
    ModuleManifest {
        id: "raven-module-telemetry".to_owned(),
        kind: ModuleKind::Class,
        title: "Telemetry".to_owned(),
        version: "1.0.0".to_owned(),
        disabled: false,
        class: Some("telemetry".to_owned()),
        own_class: None,
        target_class: None,
        target_category: None,
        category: "system".to_owned(),
        category_title: Some("System".to_owned()),
        navigation_order: 40,
        mode: Some("telemetry".to_owned()),
        protocol: ProtocolRange::new(
            raven_setup::wire::ProtocolVersion::new(1, 0),
            raven_setup::wire::ProtocolVersion::new(1, 1),
        ),
        executable: "telemetry-module".to_owned(),
        service_identity: "raven-setup-telemetry".to_owned(),
        service_args: Vec::new(),
        privileges: vec!["services.config".to_owned(), "services.control".to_owned()],
        capabilities: vec![
            "telemetry.status".to_owned(),
            "telemetry.logging.toggle".to_owned(),
            "telemetry.rotation.edit".to_owned(),
            "telemetry.rotation.configure".to_owned(),
            "telemetry.rotation.cancel".to_owned(),
        ],
        dependencies: Vec::new(),
        provides: Vec::new(),
        resources: Vec::new(),
        packaging: Some(PackagingMetadata {
            package: Some("raven-module-telemetry".to_owned()),
            license: Some("BSD-3-Clause".to_owned()),
            provenance: Some("userland/servers/raven-module-telemetry".to_owned()),
        }),
        pages: Vec::new(),
        capability_meta: Vec::new(),
    }
}
