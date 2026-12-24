// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde_json::json;

use super::{LiveUsersBackend, UsersModule};
use raven_setup::registry::SetupModule;
use raven_setup::wire::ErrorCode;

fn temp_root(name: &str) -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("raven-module-users-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("etc/raven")).expect("dirs");
    std::fs::create_dir_all(root.join("bin")).expect("bin");
    std::fs::write(root.join("etc/passwd"), "root:x:0:0:root:/root:/bin/rsh\n").expect("passwd");
    std::fs::write(root.join("etc/group"), "root:x:0:\n").expect("group");
    std::fs::write(root.join("etc/shadow"), "root:!:0:0:99999:7:-1:-1:0\n").expect("shadow");
    let shell = root.join("bin/rsh");
    std::fs::write(&shell, "#!/bin/sh\n").expect("shell");
    let mut perms = std::fs::metadata(&shell).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&shell, perms).expect("chmod");
    root
}

fn snapshot_files(root: &Path) -> Vec<(String, Option<String>)> {
    [
        "etc/passwd",
        "etc/group",
        "etc/shadow",
        "etc/raven/autologin.toml",
    ]
    .iter()
    .map(|relative| {
        (
            (*relative).to_owned(),
            std::fs::read_to_string(root.join(relative)).ok(),
        )
    })
    .collect()
}

#[test]
fn loads_accounts_and_exposes_list_and_action_capabilities() {
    let root = temp_root("load");
    let mut module = UsersModule::new(LiveUsersBackend::at(&root));
    let descriptor = module.descriptor().expect("descriptor");
    assert_eq!(descriptor.id, "users");
    assert_eq!(descriptor.pages[0].id, "users");
    let probe = module.probe().expect("probe");
    assert_eq!(probe.persistent["users"][0]["name"], "root");
    assert_eq!(probe.persistent["groups"][0]["name"], "root");
    assert_eq!(probe.persistent["autologin"]["enabled"], false);
    assert!(probe.observed.get("shadow").is_none());
    let mut draft = probe.persistent.clone();
    let list = module
        .invoke(&mut draft, "users.list", &json!({}))
        .expect("list");
    assert_eq!(list.result.expect("result")["users"][0]["uid"], 0);
    let view = module.view(&probe.persistent, "users").expect("view");
    assert!(
        view.nodes[0]
            .children
            .iter()
            .any(|node| node.id == "user_0")
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn add_edit_delete_validation_apply_and_compensation_roundtrip() {
    let root = temp_root("roundtrip");
    let mut module = UsersModule::new(LiveUsersBackend::at(&root));
    let before_files = snapshot_files(&root);
    let base = module.probe().expect("probe");
    let before_revision = base.revision.clone();
    let mut draft = base.persistent.clone();
    module
        .invoke(
            &mut draft,
            "users.action",
            &json!({
                "operation": "add",
                "name": "alice",
                "password": "super-secret",
                "autologin": true
            }),
        )
        .expect("invoke add");
    assert!(module.validate(&draft).expect("validate").valid);
    let plan = module.plan(&base, &draft).expect("plan");
    let plan_text = serde_json::to_string(&plan).expect("json");
    assert!(!plan_text.contains("super-secret"));
    assert_eq!(plan.steps.len(), 1);
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module.apply(&draft, &plan.steps, &prepared).expect("apply");
    let passwd = std::fs::read_to_string(root.join("etc/passwd")).expect("passwd");
    assert!(passwd.contains("alice:x:1000:1000::/home/alice:/bin/rsh"));
    let shadow = std::fs::read_to_string(root.join("etc/shadow")).expect("shadow");
    assert!(shadow.contains("alice:$6$"));
    assert!(!shadow.contains("super-secret"));
    assert!(root.join("home/alice").is_dir());
    let autologin =
        std::fs::read_to_string(root.join("etc/raven/autologin.toml")).expect("autologin");
    assert!(autologin.contains("alice"));
    let after = module.probe().expect("after");
    assert_ne!(after.revision, before_revision);
    module.compensate(&prepared).expect("compensate");
    assert_eq!(snapshot_files(&root), before_files);

    let mut duplicate = after.persistent.clone();
    let error = module
        .invoke(
            &mut duplicate,
            "users.action",
            &json!({"operation": "delete", "name": "root"}),
        )
        .expect_err("root delete rejected");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = module
        .invoke(
            &mut duplicate,
            "users.action",
            &json!({"operation": "add", "name": "bad/name", "password": "x"}),
        )
        .expect_err("invalid name");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = module
        .invoke(
            &mut duplicate,
            "users.action",
            &json!({"operation": "add", "name": "bob"}),
        )
        .expect_err("missing password");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = module
        .invoke(
            &mut duplicate,
            "users.action",
            &json!({"operation": "add", "name": "bob", "password": "x", "extra": 1}),
        )
        .expect_err("unknown field");
    assert_eq!(error.code, ErrorCode::Validation);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn external_change_updates_revision_and_missing_database_is_reported() {
    let root = temp_root("external");
    let module = UsersModule::new(LiveUsersBackend::at(&root));
    let first = module.probe().expect("probe").revision;
    std::fs::write(
        root.join("etc/passwd"),
        "root:x:0:0:changed:/root:/bin/rsh\n",
    )
    .expect("external edit");
    let second = module.probe().expect("probe").revision;
    assert_ne!(first, second);
    let missing = temp_root("missing");
    std::fs::remove_file(missing.join("etc/passwd")).expect("remove");
    let module = UsersModule::new(LiveUsersBackend::at(&missing));
    let error = module.probe().expect_err("missing passwd");
    assert_eq!(error.code, ErrorCode::Unavailable);
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&missing);
}

#[test]
fn busy_account_lock_is_reported() {
    let root = temp_root("busy");
    std::fs::write(root.join("etc/.pwd.lock"), "other-writer\n").expect("lock");
    let mut module = UsersModule::new(LiveUsersBackend::at(&root));
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(
            &mut draft,
            "users.action",
            &json!({"operation": "add", "name": "locked", "password": "x"}),
        )
        .expect("stage");
    let plan = module.plan(&base, &draft).expect("plan");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    let error = module
        .apply(&draft, &plan.steps, &prepared)
        .expect_err("busy lock");
    assert_eq!(error.code, ErrorCode::Busy);
    let _ = std::fs::remove_dir_all(&root);
}
