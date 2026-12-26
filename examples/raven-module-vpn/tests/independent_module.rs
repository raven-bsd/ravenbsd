//! Integration tests for the independent VPN extension package.

// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::path::{Path, PathBuf};

use raven_setup::auth::{Caller, Grant, Permission};
use raven_setup::catalog::ModuleState;
use raven_setup::control::{ControlConfig, ControlPlane};
use raven_setup::events::EventTopic;

fn scratch(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "raven-independent-module-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("scratch");
    root
}

fn stage_payload(root: &Path, version: &str, with_conflicts: bool) {
    let modules = root.join("usr/lib/raven/modules");
    let vpn = modules.join("vendor.vpn");
    std::fs::create_dir_all(&vpn).expect("vpn payload");
    let manifest = include_str!("../module.toml")
        .replace("version = \"1.0.0\"", &format!("version = \"{version}\""));
    std::fs::write(vpn.join("module.toml"), manifest).expect("vpn manifest");
    std::fs::copy(env!("CARGO_BIN_EXE_vpn-module"), vpn.join("vpn-module"))
        .expect("copy executable");

    let network = modules.join("network");
    std::fs::create_dir_all(&network).expect("network dir");
    std::fs::write(
        network.join("module.toml"),
        r#"id = "raven-module-network"
kind = "class"
title = "Network"
version = "1.0.0"
class = "network"
category = "network"
category_title = "Network"
navigation_order = 20
mode = "network"
protocol = { min = { major = 1, minor = 0 }, max = { major = 1, minor = 1 } }
executable = "network-module"
service_identity = "raven-setup-network"
capabilities = ["network.status"]
"#,
    )
    .expect("network manifest");

    if with_conflicts {
        let conflict = modules.join("vendor.zz-conflict");
        std::fs::create_dir_all(&conflict).expect("conflict dir");
        std::fs::write(
            conflict.join("module.toml"),
            r#"id = "vendor.zz-conflict"
kind = "extension"
title = "Conflict"
version = "1.0.0"
own_class = "vpn"
target_class = "network"
category = "network"
protocol = { min = { major = 1, minor = 0 }, max = { major = 1, minor = 1 } }
executable = "vpn-module"
service_identity = "vendor-zz-conflict"
provides = ["vendor.zz-conflict.peers"]
"#,
        )
        .expect("conflict manifest");

        let bad = modules.join("vendor.bad");
        std::fs::create_dir_all(&bad).expect("bad dir");
        std::fs::write(
            bad.join("module.toml"),
            r#"id = "vendor.bad"
kind = "extension"
title = "Bad"
version = "1.0.0"
target_class = "network"
category = "network"
protocol = { min = { major = 1, minor = 0 }, max = { major = 1, minor = 1 } }
executable = "vpn-module"
service_identity = "vendor-bad"
provides = ["other.namespace"]
"#,
        )
        .expect("bad manifest");
    }
}

#[test]
fn staged_independent_extension_discovers_lazily_activates_owns_namespace_and_refreshes() {
    let root = scratch("lifecycle");
    stage_payload(&root, "1.0.0", true);
    let mut config = ControlConfig::new(root.join("journal"));
    config.modules_dir = Some(root.join("usr/lib/raven/modules"));
    let mut plane = ControlPlane::new(config).expect("control plane");
    let catalog = plane.catalog();
    assert_eq!(catalog.modules.len(), 1);
    assert_eq!(catalog.modules[0].class, "network");
    let network = catalog
        .modules
        .iter()
        .find(|module| module.class == "network")
        .expect("network");
    assert!(network.extensions.contains(&"vendor.vpn".to_owned()));
    assert!(
        catalog
            .extensions
            .iter()
            .any(|extension| extension.id == "vendor.zz-conflict"
                && extension.state == ModuleState::Incompatible)
    );
    let extension = catalog
        .extensions
        .iter()
        .find(|extension| extension.id == "vendor.vpn")
        .expect("vpn extension");
    assert_eq!(extension.own_class.as_deref(), Some("vpn"));
    assert_eq!(extension.target_class.as_deref(), Some("network"));
    assert_eq!(extension.state, ModuleState::Discovered);
    assert_eq!(
        plane.registry().module_state("vendor.vpn"),
        Some(ModuleState::Discovered),
        "catalog discovery must not spawn the process"
    );
    assert_eq!(
        plane.registry().module_state("vendor.zz-conflict"),
        Some(ModuleState::Incompatible)
    );
    assert!(
        plane
            .registry()
            .issues()
            .iter()
            .any(|issue| issue.message.contains("namespaced"))
    );

    // No implicit privilege grant from manifest declarations.
    let nobody = Caller::new("nobody");
    assert!(
        plane
            .policy()
            .allow(&nobody, Permission::Observe, Some("vpn"), None)
            .is_err()
    );
    assert!(
        plane
            .policy()
            .allow(
                &nobody,
                Permission::Invoke,
                Some("vpn"),
                Some("vendor.vpn.status")
            )
            .is_err()
    );
    let carol = Caller::new("carol");
    plane
        .policy_mut()
        .grant("carol", Grant::class("network", Permission::ALL));
    assert!(plane.open_session(&carol, "vpn").is_err());

    // Lazy activation runs the independent executable and negotiates protocol v1.0.
    plane.policy_mut().grant("alice", Grant::all("vpn"));
    let alice = Caller::new("alice");
    let descriptor = plane.describe(&alice, "vpn").expect("describe extension");
    assert_eq!(descriptor.id, "vpn");
    assert_eq!(descriptor.module, "vendor.vpn");
    assert!(
        descriptor
            .capabilities
            .iter()
            .all(|capability| capability.id.starts_with("vendor.vpn."))
    );
    assert_eq!(
        plane.registry().module_state("vendor.vpn"),
        Some(ModuleState::Active)
    );
    let session = plane.open_session(&alice, "vpn").expect("session");
    let status = plane
        .invoke(
            &alice,
            &session.session,
            "vendor.vpn.status",
            &serde_json::json!({}),
        )
        .expect("status");
    assert_eq!(status.result.expect("result")["profile"], "default");

    // Idle stop releases the process and a later request lazily restarts it.
    plane
        .close_session(&alice, &session.session)
        .expect("close session before idle stop");
    plane
        .deactivate(&alice, "vendor.vpn")
        .expect("deactivate idle extension");
    assert_eq!(
        plane.registry().module_state("vendor.vpn"),
        Some(ModuleState::Stopped)
    );
    plane.describe(&alice, "vpn").expect("lazy reactivation");
    assert_eq!(
        plane.registry().module_state("vendor.vpn"),
        Some(ModuleState::Active)
    );

    // Upgrade through the staged manifest refresh while active.
    let manifest_path = root.join("usr/lib/raven/modules/vendor.vpn/module.toml");
    let manifest = std::fs::read_to_string(&manifest_path)
        .expect("manifest")
        .replace("version = \"1.0.0\"", "version = \"1.1.0\"");
    std::fs::write(&manifest_path, manifest).expect("write upgraded manifest");
    plane.refresh_modules().expect("refresh upgrade");
    assert_eq!(
        plane
            .registry()
            .manifest("vendor.vpn")
            .expect("manifest")
            .version,
        "1.1.0"
    );
    assert_eq!(
        plane.registry().module_state("vendor.vpn"),
        Some(ModuleState::Active)
    );
    let events = plane
        .registry()
        .events()
        .iter()
        .filter(|event| event.topic == EventTopic::RegistryChanged)
        .map(|event| event.sequence.unwrap_or(0))
        .collect::<Vec<_>>();
    assert!(events.windows(2).all(|pair| pair[0] < pair[1]));

    // Removal invalidates sessions and removes the extension while target class remains.
    let session = plane
        .open_session(&alice, "vpn")
        .expect("session before removal");
    std::fs::remove_dir_all(root.join("usr/lib/raven/modules/vendor.vpn")).expect("remove payload");
    plane.refresh_modules().expect("refresh removal");
    assert_eq!(plane.registry().module_state("vendor.vpn"), None);
    assert!(plane.open_session(&alice, "vpn").is_err());
    assert!(
        plane
            .view(&alice, &session.session, "peers")
            .expect_err("session invalidated")
            .message
            .contains("not available")
    );
    assert!(
        plane
            .catalog()
            .modules
            .iter()
            .any(|module| module.class == "network")
    );
    assert!(
        plane
            .catalog()
            .extensions
            .iter()
            .all(|extension| extension.id != "vendor.vpn")
    );
    let _ = std::fs::remove_dir_all(&root);
}
