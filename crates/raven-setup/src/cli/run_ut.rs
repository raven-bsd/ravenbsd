// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::{CliOutput, run};
use crate::auth::{Caller, Grant};
use crate::control::test_support::FakeModule;
use crate::control::{ControlConfig, ControlPlane, ManualClock};

fn scratch(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("raven-setup-cli-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    root
}

fn plane(name: &str) -> (ControlPlane, PathBuf) {
    let root = scratch(name);
    let mut config = ControlConfig::new(root.join("journal"));
    config.theme_path = root.join("theme.toml");
    let plane = ControlPlane::with_clock(config, Box::new(ManualClock::new(1000))).expect("plane");
    (plane, root)
}

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

fn envelope(output: &CliOutput) -> Value {
    serde_json::from_str(output.stdout.trim()).expect("json envelope")
}

fn widget_plane(name: &str, template: FakeModule) -> (ControlPlane, PathBuf, Caller) {
    let (mut plane, root) = plane(name);
    plane.policy_mut().grant("alice", Grant::all("*"));
    plane
        .register_builtin_module(template.manifest.clone(), template.factory())
        .expect("register");
    (plane, root, Caller::new("alice"))
}

#[test]
fn new_descriptor_creates_commands_without_code_changes() {
    let template = FakeModule::new(
        "raven-module-widget",
        "widget",
        json!({"value": "old"}),
        Arc::new(Mutex::new(Vec::new())),
    );
    let (mut plane, root, alice) = widget_plane("dynamic", template);
    let help = run(&mut plane, &alice, &args(&["help", "--json"]));
    assert_eq!(help.exit, 0);
    let value = envelope(&help);
    let commands = value["result"]["commands"].as_array().expect("commands");
    assert!(commands.iter().any(|item| item["command"] == "widget"));

    let query = run(
        &mut plane,
        &alice,
        &args(&["widget", "widget.status", "--json"]),
    );
    assert_eq!(query.exit, 0, "stderr: {}", query.stderr);
    let value = envelope(&query);
    assert_eq!(value["ok"], true);
    assert_eq!(value["result"]["result"]["class"], json!("widget"));

    let completion = run(&mut plane, &alice, &args(&["completion", "--json"]));
    assert_eq!(completion.exit, 0);
    let value = envelope(&completion);
    let words = value["result"]["completions"].as_array().expect("words");
    assert!(words.iter().any(|word| word == "widget"));
    assert!(words.iter().any(|word| word == "widget.status"));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn dry_run_and_denial_map_to_documented_exit_statuses() {
    let template = FakeModule::new(
        "raven-module-widget",
        "widget",
        json!({"value": "old"}),
        Arc::new(Mutex::new(Vec::new())),
    );
    let (mut plane, root, alice) = widget_plane("dry-run", template);
    let dry = run(
        &mut plane,
        &alice,
        &args(&[
            "widget",
            "widget.set",
            "--value",
            "new",
            "--dry-run",
            "--json",
        ]),
    );
    assert_eq!(dry.exit, 0, "stderr: {}", dry.stderr);
    let value = envelope(&dry);
    assert!(value["result"]["plan_id"].is_string());
    assert_eq!(
        plane
            .registry()
            .capability("widget.status")
            .expect("active")
            .0,
        "widget"
    );
    let session = plane.open_session(&alice, "widget").expect("session");
    assert_eq!(
        plane
            .probe(&alice, "widget", Some(&session.session))
            .expect("probe")
            .persistent["value"],
        json!("old")
    );

    let bob = Caller::new("bob");
    let denied = run(
        &mut plane,
        &bob,
        &args(&["widget", "widget.status", "--json"]),
    );
    assert_eq!(denied.exit, 3);
    let value = envelope(&denied);
    assert_eq!(value["error"]["code"], json!("EDENIED"));

    let applied = run(
        &mut plane,
        &alice,
        &args(&["widget", "widget.set", "--value", "new", "--yes", "--json"]),
    );
    assert_eq!(applied.exit, 0, "stderr: {}", applied.stderr);
    let value = envelope(&applied);
    assert_eq!(value["result"]["state"], json!("committed"));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn stale_and_partial_outcomes_map_to_exit_statuses() {
    let template = FakeModule::new(
        "raven-module-widget",
        "widget",
        json!({"value": "old"}),
        Arc::new(Mutex::new(Vec::new())),
    )
    .bump_revision_on_invoke(true);
    let (mut plane, root, alice) = widget_plane("stale", template);
    let stale = run(
        &mut plane,
        &alice,
        &args(&[
            "widget",
            "widget.set",
            "--value",
            "new",
            "--dry-run",
            "--json",
        ]),
    );
    assert_eq!(stale.exit, 4);
    let value = envelope(&stale);
    assert_eq!(value["error"]["code"], json!("ESTALE"));
    let _ = std::fs::remove_dir_all(root);

    let template = FakeModule::new(
        "raven-module-widget",
        "widget",
        json!({"value": "old"}),
        Arc::new(Mutex::new(Vec::new())),
    )
    .fail_apply(true);
    let (mut plane, root, alice) = widget_plane("partial", template);
    let partial = run(
        &mut plane,
        &alice,
        &args(&["widget", "widget.set", "--value", "new", "--yes", "--json"]),
    );
    assert_eq!(partial.exit, 1);
    let value = envelope(&partial);
    assert_eq!(value["error"]["code"], json!("EPARTIAL"));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn appearance_cli_invocation_dry_run_apply_and_rollback() {
    let (mut plane, root) = plane("appearance");
    plane.policy_mut().grant("alice", Grant::all("appearance"));
    let alice = Caller::new("alice");
    let current = run(
        &mut plane,
        &alice,
        &args(&["appearance", "themes.current", "--json"]),
    );
    assert_eq!(current.exit, 0, "stderr: {}", current.stderr);
    let value = envelope(&current);
    assert_eq!(value["result"]["result"]["name"], json!("raven-violet"));

    let dry = run(
        &mut plane,
        &alice,
        &args(&[
            "appearance",
            "themes.set",
            "--name",
            "mono",
            "--dry-run",
            "--json",
        ]),
    );
    assert_eq!(dry.exit, 0, "stderr: {}", dry.stderr);
    assert!(!plane.config().theme_path.exists());

    let applied = run(
        &mut plane,
        &alice,
        &args(&[
            "appearance",
            "themes.set",
            "--name",
            "mono",
            "--yes",
            "--json",
        ]),
    );
    assert_eq!(applied.exit, 0, "stderr: {}", applied.stderr);
    let value = envelope(&applied);
    let transaction_id = value["result"]["transaction_id"]
        .as_str()
        .expect("transaction id")
        .to_owned();
    assert_eq!(value["result"]["state"], json!("committed"));
    assert!(
        std::fs::read_to_string(&plane.config().theme_path)
            .expect("theme")
            .contains("mono")
    );

    let status = run(
        &mut plane,
        &alice,
        &args(&["transaction", "status", &transaction_id, "--json"]),
    );
    assert_eq!(status.exit, 0, "stderr: {}", status.stderr);
    assert_eq!(envelope(&status)["result"]["state"], json!("committed"));

    let rollback = run(
        &mut plane,
        &alice,
        &args(&["transaction", "rollback", &transaction_id, "--json"]),
    );
    assert_eq!(rollback.exit, 0, "stderr: {}", rollback.stderr);
    assert_eq!(envelope(&rollback)["result"]["state"], json!("rolled_back"));
    assert!(!plane.config().theme_path.exists());

    let invalid = run(
        &mut plane,
        &alice,
        &args(&[
            "appearance",
            "themes.set",
            "--variant",
            "light",
            "--yes",
            "--json",
        ]),
    );
    assert_eq!(invalid.exit, 2);
    let value = envelope(&invalid);
    assert_eq!(value["error"]["code"], json!("EVALIDATION"));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn operation_cli_commands_map_status_and_cancel() {
    let (mut plane, root) = plane("operations");
    plane
        .policy_mut()
        .grant("alice", Grant::class("*", crate::auth::Permission::ALL));
    let alice = Caller::new("alice");
    let started = plane
        .start_operation(&alice, "scan", "s-1", vec!["scan".to_owned()])
        .expect("start");
    plane
        .update_operation(&started.id, "apply", 1, 2, "steps", None)
        .expect("phase");
    let refused = run(
        &mut plane,
        &alice,
        &args(&["operation", "cancel", &started.id, "--json"]),
    );
    assert_eq!(refused.exit, 5);
    assert_eq!(envelope(&refused)["error"]["code"], json!("EUNSUPPORTED"));

    let wait = run(
        &mut plane,
        &alice,
        &args(&["operation", "wait", &started.id, "--json"]),
    );
    assert_eq!(wait.exit, 4);

    plane
        .update_operation(&started.id, "scan", 1, 2, "steps", None)
        .expect("phase scan");
    let cancelled = run(
        &mut plane,
        &alice,
        &args(&["operation", "cancel", &started.id, "--json"]),
    );
    assert_eq!(cancelled.exit, 0, "stderr: {}", cancelled.stderr);
    assert_eq!(envelope(&cancelled)["result"]["state"], json!("cancelled"));
    let done = run(
        &mut plane,
        &alice,
        &args(&["operation", "status", &started.id, "--json"]),
    );
    assert_eq!(done.exit, 0);
    assert_eq!(envelope(&done)["result"]["state"], json!("cancelled"));
    let _ = std::fs::remove_dir_all(root);
}
