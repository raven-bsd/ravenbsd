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
fn module_cli_metadata_maps_service_domain_verbs_positionals_and_mutations() {
    let mut template = FakeModule::new(
        "raven-module-services",
        "services",
        json!({}),
        Arc::new(Mutex::new(Vec::new())),
    );
    template.manifest.mode = Some("service".to_owned());
    template.descriptor.capabilities[0].schema = json!({
        "type": "object",
        "properties": {"name": {"type": "string"}},
        "required": ["name"],
        "additionalProperties": false
    });
    template.descriptor.capabilities[1].schema = json!({
        "type": "object",
        "properties": {
            "name": {"type": "string"},
            "action": {"type": "string"}
        },
        "required": ["name", "action"],
        "additionalProperties": false
    });
    template.descriptor.cli_commands = vec![
        crate::catalog::CliCommandDescriptor::new("status", "services.status")
            .positional(["name"]),
        crate::catalog::CliCommandDescriptor::new("restart", "services.set")
            .positional(["name"])
            .default_value("action", json!("restart")),
    ];
    let shared = template.shared.clone();
    let (mut plane, root, alice) = widget_plane("service-cli", template);

    let help = run(&mut plane, &alice, &args(&["service", "--help", "--json"]));
    assert_eq!(
        help.exit, 0,
        "stdout: {} stderr: {}",
        help.stdout, help.stderr
    );
    let value = envelope(&help);
    let commands = value["result"]["commands"].as_array().expect("commands");
    assert!(
        commands
            .iter()
            .any(|command| command["command"] == "service status")
    );
    assert!(
        commands
            .iter()
            .any(|command| command["command"] == "service restart")
    );

    let status = run(
        &mut plane,
        &alice,
        &args(&["service", "status", "sshd", "--json"]),
    );
    assert_eq!(status.exit, 0, "stderr: {}", status.stderr);
    assert_eq!(envelope(&status)["result"]["result"]["class"], "services");

    let dry = run(
        &mut plane,
        &alice,
        &args(&[
            "service",
            "restart",
            "sshd",
            "--dry-run",
            "--json",
        ]),
    );
    assert_eq!(dry.exit, 0, "stderr: {}", dry.stderr);
    assert_eq!(shared.lock().expect("state").state, json!({}));

    let applied = run(
        &mut plane,
        &alice,
        &args(&["service", "restart", "sshd", "--yes", "--json"]),
    );
    assert_eq!(applied.exit, 0, "stderr: {}", applied.stderr);
    assert_eq!(
        shared.lock().expect("state").state,
        json!({"name": "sshd", "action": "restart"})
    );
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
    let theme_path = plane.config().theme_path.clone();
    crate::control::test_appearance::install(&mut plane, theme_path);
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

#[test]
fn staged_process_module_appears_in_live_cli_discovery_and_description() {
    use std::os::unix::fs::PermissionsExt;

    let root = scratch("process-discovery");
    let module_dir = root.join("mods/live");
    std::fs::create_dir_all(&module_dir).expect("module dir");
    std::fs::write(
        module_dir.join("module.toml"),
        r#"id = "independent-live"
kind = "class"
title = "Live"
version = "1.0.0"
class = "live"
category = "system"
category_title = "System"
navigation_order = 10
mode = "live"
protocol = { min = { major = 1, minor = 0 }, max = { major = 1, minor = 0 } }
executable = "live-module"
service_identity = "svc-live"
capabilities = ["live.status"]
"#,
    )
    .expect("manifest");
    let script = r#"#!/bin/sh
while IFS= read -r line; do
    case "$line" in
        *'"method":"hello"'*)
            printf '%s\n' '{"ok":true,"result":{"protocol":{"major":1,"minor":0},"server":"independent-live"}}'
            ;;
        *'"method":"descriptor"'*)
            printf '%s\n' '{"ok":true,"result":{"id":"live","category":"system","navigation":{"category_title":"System","order":10},"title":"Live","module":"independent-live","version":"1.0.0","configuration":{"state_model":["observed"],"supports_confirmed_commit":false},"pages":[{"id":"main","title":"Main","order":10}],"capabilities":[]}}'
            ;;
        *)
            printf '%s\n' '{"ok":false,"error":{"code":"EUNSUPPORTED","message":"unsupported"}}'
            ;;
    esac
done
"#;
    let executable = module_dir.join("live-module");
    std::fs::write(&executable, script).expect("script");
    let mut permissions = std::fs::metadata(&executable).expect("meta").permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&executable, permissions).expect("chmod");

    let mut config = ControlConfig::new(root.join("journal"));
    config.modules_dir = Some(root.join("mods"));
    let mut plane =
        ControlPlane::with_clock(config, Box::new(ManualClock::new(1000))).expect("plane");
    plane.policy_mut().grant("alice", Grant::all("live"));
    let alice = Caller::new("alice");
    let help = run(&mut plane, &alice, &args(&["help", "--json"]));
    assert_eq!(help.exit, 0, "stderr: {}", help.stderr);
    let value = envelope(&help);
    assert!(
        value["result"]["commands"]
            .as_array()
            .expect("commands")
            .iter()
            .any(|item| item["command"] == "live")
    );
    let described = run(&mut plane, &alice, &args(&["describe", "live", "--json"]));
    assert_eq!(described.exit, 0, "stderr: {}", described.stderr);
    assert_eq!(
        envelope(&described)["result"]["module"],
        json!("independent-live")
    );
    let _ = std::fs::remove_dir_all(root);
}
