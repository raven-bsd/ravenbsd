// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use crate::catalog::ModuleState;
use crate::registry::Registry;
use crate::wire::ProtocolRange;

fn scratch(name: &str) -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("raven-setup-process-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("scratch");
    root
}

#[test]
fn discovered_executable_module_activates_and_probes_over_json_lines() {
    let root = scratch("module");
    let module_dir = root.join("test");
    std::fs::create_dir_all(&module_dir).expect("module dir");
    let manifest = r#"id = "raven-module-test"
kind = "class"
title = "Test"
version = "1.0.0"
class = "test"
category = "system"
category_title = "System"
protocol = { min = { major = 1, minor = 0 }, max = { major = 1, minor = 1 } }
executable = "module"
service_identity = "svc-test"
capabilities = ["test.status"]
"#;
    std::fs::write(module_dir.join("module.toml"), manifest).expect("manifest");
    let script = r#"#!/usr/bin/sh
while IFS= read -r line; do
    case "$line" in
        *'"method":"hello"'*)
            printf '%s\n' '{"ok":true,"result":{"protocol":{"major":1,"minor":1},"server":"raven-module-test"}}'
            ;;
        *'"method":"descriptor"'*)
            printf '%s\n' '{"ok":true,"result":{"id":"test","category":"system","navigation":{"category_title":"System","order":10},"title":"Test","module":"raven-module-test","version":"1.0.0","configuration":{"state_model":["observed","persistent"],"supports_confirmed_commit":false},"pages":[],"capabilities":[]}}'
            ;;
        *'"method":"probe"'*)
            printf '%s\n' '{"ok":true,"result":{"class":"test","revision":"rev-1","state_model":["observed","persistent"],"observed":{"value":"old"},"running":{"value":"old"},"persistent":{"value":"old"},"differences":[],"updated_at":"1970-01-01T00:00:00Z"}}'
            ;;
        *)
            printf '%s\n' '{"ok":false,"error":{"code":"EUNSUPPORTED","message":"unsupported"}}'
            ;;
    esac
done
"#;
    let executable = module_dir.join("module");
    std::fs::write(&executable, script).expect("script");
    let mut permissions = std::fs::metadata(&executable).expect("meta").permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&executable, permissions).expect("chmod");

    let mut registry = Registry::new(ProtocolRange::CURRENT).expect("registry");
    registry.discover_dir(&root).expect("discover");
    assert_eq!(
        registry.module_state("raven-module-test"),
        Some(ModuleState::Discovered)
    );
    registry
        .activate("raven-module-test")
        .expect("activate process module");
    assert_eq!(
        registry.module_state("raven-module-test"),
        Some(ModuleState::Active)
    );
    let probe = registry.probe_class("test").expect("probe");
    assert_eq!(probe.revision, "rev-1");
    assert_eq!(probe.persistent["value"], "old");
    registry
        .deactivate("raven-module-test")
        .expect("deactivate");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn missing_or_invalid_module_executable_fails_activation_cleanly() {
    let root = scratch("missing");
    let module_dir = root.join("test");
    std::fs::create_dir_all(&module_dir).expect("module dir");
    std::fs::write(
        module_dir.join("module.toml"),
        r#"id = "raven-module-test"
kind = "class"
title = "Test"
version = "1.0.0"
class = "test"
category = "system"
category_title = "System"
protocol = { min = { major = 1, minor = 0 }, max = { major = 1, minor = 1 } }
executable = "missing"
service_identity = "svc-test"
"#,
    )
    .expect("manifest");
    let mut registry = Registry::new(ProtocolRange::CURRENT).expect("registry");
    registry.discover_dir(&root).expect("discover");
    let error = registry
        .activate("raven-module-test")
        .expect_err("missing executable");
    assert_eq!(error.code, crate::wire::ErrorCode::Unavailable);
    assert_eq!(
        registry.module_state("raven-module-test"),
        Some(ModuleState::Failed)
    );
    let _ = std::fs::remove_dir_all(&root);
}
