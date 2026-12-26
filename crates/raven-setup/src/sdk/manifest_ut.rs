// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use crate::catalog::ModuleKind;
use crate::sdk::ModuleManifest;
use crate::wire::{ErrorCode, ProtocolRange, ProtocolVersion};

const CLASS_MANIFEST: &str = r#"
id = "raven-module-network"
kind = "class"
title = "Network"
version = "1.0.0"
class = "network"
category = "network"
category_title = "Network"
navigation_order = 20
mode = "net"
protocol = { min = { major = 1, minor = 0 }, max = { major = 1, minor = 2 } }
executable = "network-module"
service_identity = "raven-setup-network"
service_args = ["--listen", "net"]
privileges = ["network.read", "network.write"]
capabilities = ["interfaces.address", "interfaces.status"]

[[dependencies]]
id = "raven-module-system"
version = ">=1.0.0"

[packaging]
package = "raven-module-network"
license = "BSD-3-Clause"
provenance = "ravensrc/modules/network"
"#;

const EXTENSION_MANIFEST: &str = r#"
id = "vendor.vpn"
kind = "extension"
title = "VPN"
version = "1.2.0"
own_class = "vpn"
target_class = "network"
category = "network"
protocol = { min = { major = 1, minor = 0 }, max = { major = 1, minor = 0 } }
executable = "vpn-module"
service_identity = "vendor-vpn"
privileges = ["vpn.configure"]
provides = ["vendor.vpn.peers", "vendor.vpn.page"]
resources = ["vpn.config", "vpn.routes"]
"#;

#[test]
fn class_manifest_parses_and_validates() {
    let manifest = ModuleManifest::parse_toml(CLASS_MANIFEST).expect("parse class manifest");
    assert_eq!(manifest.id, "raven-module-network");
    assert_eq!(manifest.kind, ModuleKind::Class);
    assert_eq!(manifest.class.as_deref(), Some("network"));
    assert_eq!(manifest.mode.as_deref(), Some("net"));
    assert_eq!(manifest.navigation_order, 20);
    assert_eq!(manifest.service_args, vec!["--listen", "net"]);
    assert!(!manifest.disabled);
    let disabled = ModuleManifest::parse_toml(&CLASS_MANIFEST.replace(
        "version = \"1.0.0\"",
        "version = \"1.0.0\"\ndisabled = true",
    ))
    .expect("disabled manifest");
    assert!(disabled.disabled);
    assert_eq!(manifest.dependencies.len(), 1);
    assert_eq!(manifest.dependencies[0].id, "raven-module-system");
    assert_eq!(
        manifest
            .packaging
            .as_ref()
            .expect("packaging")
            .license
            .as_deref(),
        Some("BSD-3-Clause")
    );
    manifest.validate().expect("validate");
    assert_eq!(
        manifest
            .negotiate_protocol(&ProtocolRange::new(
                ProtocolVersion::new(1, 0),
                ProtocolVersion::new(1, 0)
            ))
            .expect("negotiate"),
        ProtocolVersion::new(1, 0)
    );
}

#[test]
fn extension_manifest_parses_and_validates() {
    let manifest = ModuleManifest::parse_toml(EXTENSION_MANIFEST).expect("parse extension");
    assert_eq!(manifest.kind, ModuleKind::Extension);
    assert_eq!(manifest.own_class.as_deref(), Some("vpn"));
    assert_eq!(manifest.target_class.as_deref(), Some("network"));
    assert_eq!(
        manifest.provides,
        vec!["vendor.vpn.peers", "vendor.vpn.page"]
    );
    assert_eq!(manifest.resources, vec!["vpn.config", "vpn.routes"]);
    manifest.validate().expect("validate extension");

    let category_only = EXTENSION_MANIFEST.replace(
        "target_class = \"network\"",
        "target_category = \"network\"",
    );
    let parsed = ModuleManifest::parse_toml(&category_only).expect("category target");
    assert!(parsed.target_class.is_none());
    assert_eq!(parsed.target_category.as_deref(), Some("network"));
}

#[test]
fn invalid_toml_and_unknown_fields_are_rejected_with_usage() {
    let syntax = ModuleManifest::parse_toml("id = [").expect_err("syntax");
    assert_eq!(syntax.code, ErrorCode::Usage);

    let unknown = format!("{CLASS_MANIFEST}\nunknown_field = true\n");
    let error = ModuleManifest::parse_toml(&unknown).expect_err("unknown field");
    assert_eq!(error.code, ErrorCode::Usage);

    let missing = CLASS_MANIFEST.replace("executable = \"network-module\"\n", "");
    let error = ModuleManifest::parse_toml(&missing).expect_err("missing required");
    assert_eq!(error.code, ErrorCode::Usage);
}

#[test]
fn class_and_extension_identity_rules_are_validated() {
    let mut manifest = ModuleManifest::parse_toml(CLASS_MANIFEST).expect("parse");
    manifest.class = None;
    assert_eq!(
        manifest.validate().expect_err("class missing class").code,
        ErrorCode::Usage
    );

    let mut manifest = ModuleManifest::parse_toml(CLASS_MANIFEST).expect("parse");
    manifest.target_class = Some("other".to_owned());
    assert_eq!(
        manifest.validate().expect_err("class target").code,
        ErrorCode::Usage
    );

    let mut manifest = ModuleManifest::parse_toml(EXTENSION_MANIFEST).expect("parse");
    manifest.class = Some("vpn".to_owned());
    assert_eq!(
        manifest.validate().expect_err("extension class").code,
        ErrorCode::Usage
    );

    let mut manifest = ModuleManifest::parse_toml(EXTENSION_MANIFEST).expect("parse");
    manifest.target_class = None;
    assert_eq!(
        manifest.validate().expect_err("extension no target").code,
        ErrorCode::Usage
    );

    let mut manifest = ModuleManifest::parse_toml(EXTENSION_MANIFEST).expect("parse");
    manifest.own_class = Some("network".to_owned());
    assert_eq!(
        manifest.validate().expect_err("own target collision").code,
        ErrorCode::Usage
    );

    let mut manifest = ModuleManifest::parse_toml(EXTENSION_MANIFEST).expect("parse");
    manifest.provides = vec!["other.capability".to_owned()];
    assert_eq!(
        manifest.validate().expect_err("unnamespaced provide").code,
        ErrorCode::Usage
    );

    let mut manifest = ModuleManifest::parse_toml(CLASS_MANIFEST).expect("parse");
    manifest.id = "../escape".to_owned();
    assert_eq!(
        manifest.validate().expect_err("bad id").code,
        ErrorCode::Usage
    );
}

#[test]
fn duplicate_and_empty_fields_and_bad_dependencies_are_rejected() {
    let mut manifest = ModuleManifest::parse_toml(CLASS_MANIFEST).expect("parse");
    manifest.privileges.push("network.read".to_owned());
    assert_eq!(
        manifest.validate().expect_err("duplicate privilege").code,
        ErrorCode::Usage
    );

    let mut manifest = ModuleManifest::parse_toml(CLASS_MANIFEST).expect("parse");
    manifest.dependencies.push(manifest.dependencies[0].clone());
    assert_eq!(
        manifest.validate().expect_err("duplicate dependency").code,
        ErrorCode::Usage
    );

    let mut manifest = ModuleManifest::parse_toml(CLASS_MANIFEST).expect("parse");
    manifest.dependencies[0].id = manifest.id.clone();
    assert_eq!(
        manifest.validate().expect_err("self dependency").code,
        ErrorCode::Usage
    );

    let mut manifest = ModuleManifest::parse_toml(CLASS_MANIFEST).expect("parse");
    manifest.title = String::new();
    assert_eq!(
        manifest.validate().expect_err("empty title").code,
        ErrorCode::Usage
    );

    let mut manifest = ModuleManifest::parse_toml(CLASS_MANIFEST).expect("parse");
    manifest.service_identity = String::new();
    assert_eq!(
        manifest.validate().expect_err("empty identity").code,
        ErrorCode::Usage
    );
}

#[test]
fn protocol_range_errors_and_incompatible_negotiation_fail_with_proto() {
    let bad_range = CLASS_MANIFEST.replace(
        "max = { major = 1, minor = 2 }",
        "max = { major = 2, minor = 0 }",
    );
    let error = ModuleManifest::parse_toml(&bad_range).expect_err("cross major range");
    assert_eq!(error.code, ErrorCode::Proto);

    let manifest = ModuleManifest::parse_toml(CLASS_MANIFEST).expect("parse");
    let incompatible = ProtocolRange::new(ProtocolVersion::new(2, 0), ProtocolVersion::new(2, 1));
    let error = manifest
        .negotiate_protocol(&incompatible)
        .expect_err("incompatible");
    assert_eq!(error.code, ErrorCode::Proto);

    let local = ProtocolRange::new(ProtocolVersion::new(1, 1), ProtocolVersion::new(1, 3));
    assert_eq!(
        manifest.negotiate_protocol(&local).expect("highest common"),
        ProtocolVersion::new(1, 2)
    );
}

#[test]
fn shipped_module_manifests_carry_static_navigation_metadata() {
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../userland/servers");
    let mut count = 0usize;
    for entry in std::fs::read_dir(&base).expect("servers dir") {
        let path = entry.expect("entry").path().join("module.toml");
        if !path.is_file() {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("module.toml");
        let manifest = ModuleManifest::parse_toml(&text)
            .unwrap_or_else(|error| panic!("{}: {}", path.display(), error.message));
        assert!(
            !manifest.pages.is_empty(),
            "{} needs static pages metadata",
            path.display()
        );
        assert!(
            !manifest.capability_meta.is_empty(),
            "{} needs static capability_meta",
            path.display()
        );
        manifest
            .negotiate_protocol(&ProtocolRange::CURRENT)
            .unwrap_or_else(|error| {
                panic!(
                    "{} does not negotiate current protocol: {}",
                    path.display(),
                    error.message
                )
            });
        count += 1;
    }
    assert!(
        count >= 11,
        "expected built-in module manifests, got {count}"
    );
}
