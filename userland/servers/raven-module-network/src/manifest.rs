// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Static manifest for the built-in Network module.

use raven_setup::catalog::ModuleKind;
use raven_setup::sdk::{ModuleManifest, PackagingMetadata};
use raven_setup::wire::ProtocolRange;

/// Return the installed Network module manifest.
pub fn manifest() -> ModuleManifest {
    ModuleManifest {
        id: "raven-module-network".to_owned(),
        kind: ModuleKind::Class,
        title: "Network".to_owned(),
        version: "1.0.0".to_owned(),
        disabled: false,
        class: Some("network".to_owned()),
        own_class: None,
        target_class: None,
        target_category: None,
        category: "network".to_owned(),
        navigation_order: 20,
        mode: Some("network".to_owned()),
        protocol: ProtocolRange::new(
            raven_setup::wire::ProtocolVersion::new(1, 0),
            raven_setup::wire::ProtocolVersion::new(1, 1),
        ),
        executable: "network-module".to_owned(),
        service_identity: "raven-setup-network".to_owned(),
        service_args: Vec::new(),
        privileges: vec![
            "network.config.read".to_owned(),
            "network.config.write".to_owned(),
            "network.live.read".to_owned(),
            "network.wifi.control".to_owned(),
        ],
        capabilities: vec![
            "network.config".to_owned(),
            "network.configure".to_owned(),
            "network.wifi.status".to_owned(),
            "network.wifi.scan".to_owned(),
            "network.wifi.select".to_owned(),
            "network.wifi.configure".to_owned(),
            "network.wifi.connect".to_owned(),
            "network.wifi.cancel".to_owned(),
            "network.wifi.disconnect".to_owned(),
            "network.wifi.reconnect".to_owned(),
            "network.wifi.forget".to_owned(),
            "network.wifi.refresh".to_owned(),
            "network.wifi.country".to_owned(),
        ],
        dependencies: Vec::new(),
        provides: Vec::new(),
        resources: Vec::new(),
        packaging: Some(PackagingMetadata {
            package: Some("raven-module-network".to_owned()),
            license: Some("BSD-3-Clause".to_owned()),
            provenance: Some("userland/servers/raven-module-network".to_owned()),
        }),
        pages: Vec::new(),
        capability_meta: Vec::new(),
    }
}
