// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::json;

use crate::auth::{Caller, Grant};
use crate::control::test_support::FakeModule;
use crate::control::{ControlConfig, ControlPlane, ManualClock};
use crate::transaction::TransactionState;
use crate::wire::ErrorCode;

fn scratch(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "raven-setup-confirmed-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    root
}

fn config(name: &str) -> ControlConfig {
    let root = scratch(name);
    let mut config = ControlConfig::new(root.join("journal"));
    config.theme_path = root.join("theme.toml");
    config.confirmed_commit_seconds = 30;
    config
}

fn template(log: Arc<Mutex<Vec<String>>>) -> FakeModule {
    FakeModule::new(
        "raven-module-widget",
        "widget",
        json!({"value": "old"}),
        log,
    )
    .confirmation_required(true)
    .confirmed_supported(true)
}

fn apply_awaiting(plane: &mut ControlPlane, caller: &Caller) -> (String, String) {
    let session = plane.open_session(caller, "widget").expect("session");
    plane
        .invoke(
            caller,
            &session.session,
            "widget.set",
            &json!({"value": "new"}),
        )
        .expect("invoke");
    let plan = plane.plan(caller, &session.session).expect("plan");
    let applied = plane
        .apply(
            caller,
            &session.session,
            &plan.plan_id,
            &plan.base_revision,
            &plan.draft_revision,
            None,
        )
        .expect("apply");
    assert_eq!(applied.state, TransactionState::AwaitingConfirmation);
    assert!(applied.deadline.is_some());
    let token = applied
        .rollback
        .expect("rollback")
        .token
        .expect("rollback token");
    (applied.transaction_id, token)
}

#[test]
fn explicit_confirm_from_another_frontend_commits_before_deadline() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let template = template(log.clone());
    let clock = ManualClock::new(1000);
    let mut plane =
        ControlPlane::with_clock(config("confirm"), Box::new(clock.clone())).expect("plane");
    plane.policy_mut().grant("alice", Grant::all("widget"));
    plane
        .register_builtin_module(template.manifest.clone(), template.factory())
        .expect("register");
    let alice = Caller::new("alice");
    let session = plane.open_session(&alice, "widget").expect("session");
    plane
        .invoke(
            &alice,
            &session.session,
            "widget.set",
            &json!({"value": "new"}),
        )
        .expect("invoke");
    let plan = plane.plan(&alice, &session.session).expect("plan");
    assert!(plan.confirmation.as_ref().expect("confirmation").required);
    let applied = plane
        .apply(
            &alice,
            &session.session,
            &plan.plan_id,
            &plan.base_revision,
            &plan.draft_revision,
            None,
        )
        .expect("apply");
    assert_eq!(applied.state, TransactionState::AwaitingConfirmation);
    assert!(applied.rollback.as_ref().expect("rollback").available);
    assert!(
        applied
            .deadline
            .as_deref()
            .expect("deadline")
            .ends_with('Z')
    );
    plane
        .close_session(&alice, &session.session)
        .expect("disconnect");

    plane.policy_mut().grant("bob", Grant::all("widget"));
    let bob = Caller::new("bob");
    clock.advance(10);
    let confirmed = plane
        .confirm(&bob, &applied.transaction_id)
        .expect("confirm");
    assert_eq!(confirmed.state, TransactionState::Committed);
    assert_eq!(
        plane
            .probe(&alice, "widget", None)
            .expect("probe")
            .persistent["value"],
        json!("new")
    );
    clock.advance(30);
    assert!(plane.tick().expect("tick").is_empty());
    assert_eq!(
        plane
            .confirm(&alice, &applied.transaction_id)
            .expect_err("already committed")
            .code,
        ErrorCode::Conflict
    );
    assert!(
        !log.lock()
            .expect("log")
            .iter()
            .any(|entry| entry.starts_with("compensate"))
    );
}

#[test]
fn timeout_rollback_restores_previous_state() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let template = template(log.clone());
    let clock = ManualClock::new(1000);
    let mut plane =
        ControlPlane::with_clock(config("timeout"), Box::new(clock.clone())).expect("plane");
    plane.policy_mut().grant("alice", Grant::all("widget"));
    plane
        .register_builtin_module(template.manifest.clone(), template.factory())
        .expect("register");
    let alice = Caller::new("alice");
    let (transaction_id, _token) = apply_awaiting(&mut plane, &alice);
    assert_eq!(
        plane
            .probe(&alice, "widget", None)
            .expect("probe")
            .persistent["value"],
        json!("new")
    );
    clock.advance(31);
    let expired = plane.tick().expect("tick");
    assert_eq!(expired, vec![transaction_id.clone()]);
    let summary = plane
        .transaction_get(&alice, &transaction_id)
        .expect("summary");
    assert_eq!(summary.state, TransactionState::RolledBack);
    assert_eq!(
        plane
            .probe(&alice, "widget", None)
            .expect("probe")
            .persistent["value"],
        json!("old")
    );
    assert!(
        log.lock()
            .expect("log")
            .iter()
            .any(|entry| entry == "compensate:widget")
    );
    assert!(plane.tick().expect("tick again").is_empty());
}

#[test]
fn pending_confirmed_commit_survives_restart_with_deadline() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let template = template(log);
    let cfg = config("restart");
    let clock = ManualClock::new(1000);
    let mut plane = ControlPlane::with_clock(cfg.clone(), Box::new(clock)).expect("plane");
    plane.policy_mut().grant("alice", Grant::all("widget"));
    plane
        .register_builtin_module(template.manifest.clone(), template.clone().factory())
        .expect("register");
    let alice = Caller::new("alice");
    let (transaction_id, _token) = apply_awaiting(&mut plane, &alice);
    drop(plane);

    let clock = ManualClock::new(1010);
    let mut restarted =
        ControlPlane::open_unrecovered(cfg, Box::new(clock.clone())).expect("reopen");
    restarted
        .register_builtin_module(template.manifest.clone(), template.clone().factory())
        .expect("reregister");
    restarted.policy_mut().grant("alice", Grant::all("widget"));
    restarted.recover().expect("recover");
    let summary = restarted
        .transaction_get(&alice, &transaction_id)
        .expect("summary");
    assert_eq!(summary.state, TransactionState::AwaitingConfirmation);
    let confirmed = restarted
        .confirm(&alice, &transaction_id)
        .expect("confirm after restart");
    assert_eq!(confirmed.state, TransactionState::Committed);

    let log = Arc::new(Mutex::new(Vec::new()));
    let template = template_with_log(log);
    let cfg = config("restart-expired");
    let mut plane =
        ControlPlane::with_clock(cfg.clone(), Box::new(ManualClock::new(1000))).expect("plane");
    plane.policy_mut().grant("alice", Grant::all("widget"));
    plane
        .register_builtin_module(template.manifest.clone(), template.clone().factory())
        .expect("register");
    let (transaction_id, _token) = apply_awaiting(&mut plane, &alice);
    drop(plane);
    let clock = ManualClock::new(1040);
    let mut restarted = ControlPlane::open_unrecovered(cfg, Box::new(clock)).expect("reopen");
    restarted
        .register_builtin_module(template.manifest.clone(), template.clone().factory())
        .expect("reregister");
    restarted.policy_mut().grant("alice", Grant::all("widget"));
    restarted.recover().expect("recover");
    assert_eq!(
        restarted
            .transaction_get(&alice, &transaction_id)
            .expect("summary")
            .state,
        TransactionState::RolledBack
    );
    assert_eq!(
        restarted
            .probe(&alice, "widget", None)
            .expect("probe")
            .persistent["value"],
        json!("old")
    );
}

fn template_with_log(log: Arc<Mutex<Vec<String>>>) -> FakeModule {
    FakeModule::new(
        "raven-module-widget",
        "widget",
        json!({"value": "old"}),
        log,
    )
    .confirmation_required(true)
    .confirmed_supported(true)
}

#[test]
fn backend_without_confirmed_commit_support_is_refused() {
    let template = FakeModule::new(
        "raven-module-widget",
        "widget",
        json!({"value": "old"}),
        Arc::new(Mutex::new(Vec::new())),
    )
    .confirmation_required(true)
    .confirmed_supported(false);
    let mut plane =
        ControlPlane::with_clock(config("unsupported"), Box::new(ManualClock::new(1000)))
            .expect("plane");
    plane.policy_mut().grant("alice", Grant::all("widget"));
    plane
        .register_builtin_module(template.manifest.clone(), template.factory())
        .expect("register");
    let alice = Caller::new("alice");
    let session = plane.open_session(&alice, "widget").expect("session");
    plane
        .invoke(
            &alice,
            &session.session,
            "widget.set",
            &json!({"value": "new"}),
        )
        .expect("invoke");
    let plan = plane.plan(&alice, &session.session).expect("plan");
    let error = plane
        .apply(
            &alice,
            &session.session,
            &plan.plan_id,
            &plan.base_revision,
            &plan.draft_revision,
            None,
        )
        .expect_err("unsupported confirmed commit");
    assert_eq!(error.code, ErrorCode::Unsupported);
    assert_eq!(
        plane
            .probe(&alice, "widget", None)
            .expect("probe")
            .persistent["value"],
        json!("old")
    );
}
