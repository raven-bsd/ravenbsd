// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Static manifest for the built-in Security module.

use raven_setup::catalog::ModuleKind;
use raven_setup::sdk::{ModuleManifest, PackagingMetadata};
use raven_setup::wire::ProtocolRange;

/// Return the installed Security module manifest.
pub fn manifest() -> ModuleManifest {
    ModuleManifest {
        id: "raven-module-security".to_owned(),
        kind: ModuleKind::Class,
        title: "Security".to_owned(),
        version: "1.0.0".to_owned(),
        disabled: false,
        class: Some("security".to_owned()),
        own_class: None,
        target_class: None,
        target_category: None,
        category: "security".to_owned(),
        category_title: Some("Security".to_owned()),
        navigation_order: 30,
        mode: Some("security".to_owned()),
        protocol: ProtocolRange::new(
            raven_setup::wire::ProtocolVersion::new(1, 0),
            raven_setup::wire::ProtocolVersion::new(1, 1),
        ),
        executable: "security-module".to_owned(),
        service_identity: "raven-setup-security".to_owned(),
        service_args: Vec::new(),
        privileges: vec!["pf.conf.read".to_owned(), "pf.conf.write".to_owned()],
        capabilities: vec![
            "security.firewall.add".to_owned(),
            "security.firewall.edit".to_owned(),
            "security.firewall.configure".to_owned(),
            "security.firewall.delete_request".to_owned(),
            "security.firewall.cancel".to_owned(),
            "security.firewall.toggle".to_owned(),
        ],
        dependencies: Vec::new(),
        provides: Vec::new(),
        resources: Vec::new(),
        packaging: Some(PackagingMetadata {
            package: Some("raven-module-security".to_owned()),
            license: Some("BSD-3-Clause".to_owned()),
            provenance: Some("userland/servers/raven-module-security".to_owned()),
        }),
        pages: Vec::new(),
        capability_meta: Vec::new(),
    }
}
