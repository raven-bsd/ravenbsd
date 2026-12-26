// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Static manifest for the built-in Users module.

use raven_setup::catalog::ModuleKind;
use raven_setup::sdk::{ModuleManifest, PackagingMetadata};
use raven_setup::wire::ProtocolRange;

/// Return the installed Users module manifest.
pub fn manifest() -> ModuleManifest {
    ModuleManifest {
        id: "raven-module-users".to_owned(),
        kind: ModuleKind::Class,
        title: "Users & Groups".to_owned(),
        version: "1.0.0".to_owned(),
        disabled: false,
        class: Some("users".to_owned()),
        own_class: None,
        target_class: None,
        target_category: None,
        category: "security".to_owned(),
        category_title: Some("Security".to_owned()),
        navigation_order: 10,
        mode: Some("users".to_owned()),
        protocol: ProtocolRange::new(
            raven_setup::wire::ProtocolVersion::new(1, 0),
            raven_setup::wire::ProtocolVersion::new(1, 1),
        ),
        executable: "users-module".to_owned(),
        service_identity: "raven-setup-users".to_owned(),
        service_args: Vec::new(),
        privileges: vec![
            "passwd.write".to_owned(),
            "group.write".to_owned(),
            "shadow.write".to_owned(),
            "autologin.write".to_owned(),
        ],
        capabilities: vec![
            "users.list".to_owned(),
            "users.tab".to_owned(),
            "users.action".to_owned(),
            "users.dialog_cancel".to_owned(),
            "users.select".to_owned(),
            "users.configure".to_owned(),
            "users.delete_request".to_owned(),
            "groups.select".to_owned(),
            "groups.configure".to_owned(),
            "groups.member".to_owned(),
            "groups.delete_request".to_owned(),
        ],
        dependencies: Vec::new(),
        provides: Vec::new(),
        resources: Vec::new(),
        packaging: Some(PackagingMetadata {
            package: Some("raven-module-users".to_owned()),
            license: Some("BSD-3-Clause".to_owned()),
            provenance: Some("userland/servers/raven-module-users".to_owned()),
        }),
        pages: Vec::new(),
        capability_meta: Vec::new(),
    }
}
