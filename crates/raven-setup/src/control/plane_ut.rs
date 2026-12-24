// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::{ControlConfig, ControlPlane};
use crate::auth::{Caller, Grant};
use crate::control::ManualClock;
use crate::control::test_support::FakeModule;
use crate::registry::ModuleFactory;
use crate::session::RefreshPolicy;
use crate::transaction::TransactionState;
use crate::wire::ErrorCode;

fn scratch(name: &str) -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("raven-setup-plane-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    root
}

fn config(name: &str) -> ControlConfig {
    let root = scratch(name);
    let mut config = ControlConfig::new(root.join("journal"));
    config.theme_path = root.join("theme.toml");
    config
}

fn plane_with_module(
    name: &str,
    template: FakeModule,
) -> (ControlPlane, ManualClock, Caller, Arc<Mutex<Vec<String>>>) {
    let clock = ManualClock::new(1000);
    let mut plane =
        ControlPlane::with_clock(config(name), Box::new(clock.clone())).expect("control plane");
    plane.policy_mut().grant("alice", Grant::all("widget"));
    let log = template.log.clone();
    let manifest = template.manifest.clone();
    let factory: Box<dyn ModuleFactory> = template.factory();
    plane
        .register_builtin_module(manifest, factory)
        .expect("register module");
    (plane, clock, Caller::new("alice"), log)
}

fn normal_template(name: &str, initial: Value) -> FakeModule {
    let log = Arc::new(Mutex::new(Vec::new()));
    let _ = name;
    FakeModule::new("raven-module-widget", "widget", initial, log)
}

#[test]
fn denied_requests_do_not_dispatch_and_manifest_privileges_grant_nothing() {
    let template = normal_template("denied", json!({"value": "old"}));
    let (mut plane, _clock, alice, log) = plane_with_module("denied", template);
    let session = plane.open_session(&alice, "widget").expect("session");
    let bob = Caller::new("bob");
    let error = plane
        .invoke(
            &bob,
            &session.session,
            "widget.set",
            &json!({"value": "hacked", "principal": "root", "agent": true}),
        )
        .expect_err("bob denied");
    assert_eq!(error.code, ErrorCode::Denied);
    assert!(
        log.lock().expect("log").is_empty(),
        "denied request must not dispatch"
    );
    let audit = plane.audit_records().last().expect("audit");
    assert_eq!(audit.principal, "bob");
    assert_eq!(audit.outcome, "error");
    assert_eq!(audit.error_code, Some(ErrorCode::Denied));

    let agent = Caller::agent("alice");
    assert_eq!(
        plane
            .open_session(&agent, "widget")
            .expect_err("agent disabled")
            .code,
        ErrorCode::AgentDisabled
    );
}

#[test]
fn caller_identity_comes_from_transport_not_request_arguments() {
    let template = normal_template("identity", json!({"value": "old"}));
    let (mut plane, _clock, alice, log) = plane_with_module("identity", template);
    let session = plane.open_session(&alice, "widget").expect("session");
    plane
        .invoke(
            &alice,
            &session.session,
            "widget.set",
            &json!({"value": "new", "principal": "root", "agent": true}),
        )
        .expect("invoke");
    assert_eq!(log.lock().expect("log").len(), 1);
    let audit = plane.audit_records().last().expect("audit");
    assert_eq!(audit.principal, "alice");
    assert!(!audit.agent);
    assert_eq!(audit.outcome, "ok");
}

#[test]
fn secrets_are_redacted_in_plans_journal_and_audit() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let template = FakeModule::new(
        "raven-module-widget",
        "widget",
        json!({"value": "old"}),
        log,
    )
    .sensitive_plan(true);
    let (mut plane, _clock, alice, _log) = plane_with_module("secrets", template);
    let session = plane.open_session(&alice, "widget").expect("session");
    plane
        .invoke(
            &alice,
            &session.session,
            "widget.set",
            &json!({"value": "new", "password": "topsecret"}),
        )
        .expect("invoke");
    let plan = plane.plan(&alice, &session.session).expect("plan");
    let plan_text = serde_json::to_string(&plan).expect("plan json");
    assert!(!plan_text.contains("topsecret"));
    assert_eq!(plan.steps[0].before, Some(json!("<redacted>")));
    assert_eq!(plan.steps[0].after, Some(json!("<redacted>")));
    plane
        .apply(
            &alice,
            &session.session,
            &plan.plan_id,
            &plan.base_revision,
            &plan.draft_revision,
            None,
        )
        .expect("apply");
    let journal_dir = plane.config().journal_dir.clone();
    for entry in std::fs::read_dir(&journal_dir).expect("journal dir") {
        let path = entry.expect("entry").path();
        if path.is_file() {
            let text = std::fs::read_to_string(path).expect("journal file");
            assert!(!text.contains("topsecret"));
        }
    }
    let audit_text = serde_json::to_string(plane.audit_records()).expect("audit json");
    assert!(!audit_text.contains("topsecret"));
}

#[test]
fn dry_run_does_not_mutate_and_replay_is_rejected() {
    let template = normal_template("replay", json!({"value": "old"}));
    let (mut plane, _clock, alice, _log) = plane_with_module("replay", template);
    let opened = plane.open_session(&alice, "widget").expect("session");
    assert!(opened.revision.starts_with("rev-"));
    assert!(opened.draft_revision.starts_with("draft-opaque-"));
    let invoked = plane
        .invoke(
            &alice,
            &opened.session,
            "widget.set",
            &json!({"value": "new"}),
        )
        .expect("invoke");
    let draft_revision = invoked.draft_revision.expect("draft revision");
    assert_ne!(draft_revision, opened.draft_revision);
    assert!(
        plane
            .validate(&alice, &opened.session)
            .expect("validate")
            .valid
    );
    let plan = plane.plan(&alice, &opened.session).expect("plan");
    assert_eq!(plan.steps.len(), 1);
    assert_eq!(
        plan.semantics,
        crate::transaction::TransactionSemantics::Compensating
    );
    assert_eq!(plan.base_revision, opened.revision);
    assert_eq!(plan.draft_revision, draft_revision);

    let before = plane.probe(&alice, "widget", None).expect("probe");
    assert_eq!(before.persistent["value"], json!("old"));
    assert_eq!(before.revision, opened.revision);

    let applied = plane
        .apply(
            &alice,
            &opened.session,
            &plan.plan_id,
            &plan.base_revision,
            &plan.draft_revision,
            None,
        )
        .expect("apply");
    assert_eq!(applied.state, TransactionState::Committed);
    let after = plane.probe(&alice, "widget", None).expect("probe");
    assert_eq!(after.persistent["value"], json!("new"));
    assert_ne!(after.revision, opened.revision);

    let replay = plane
        .apply(
            &alice,
            &opened.session,
            &plan.plan_id,
            &plan.base_revision,
            &plan.draft_revision,
            None,
        )
        .expect_err("replay");
    assert_eq!(replay.code, ErrorCode::PlanConsumed);
}

#[test]
fn external_change_invalidates_plans_and_concurrent_apply_is_rejected() {
    let template = normal_template("stale", json!({"value": "old"}));
    let (mut plane, _clock, alice, _log) = plane_with_module("stale", template.clone());
    let session = plane.open_session(&alice, "widget").expect("session");
    plane
        .invoke(
            &alice,
            &session.session,
            "widget.set",
            &json!({"value": "planned"}),
        )
        .expect("invoke");
    let plan = plane.plan(&alice, &session.session).expect("plan");
    template.force_external_change(json!({"value": "external"}), "rev-external");
    let error = plane
        .apply(
            &alice,
            &session.session,
            &plan.plan_id,
            &plan.base_revision,
            &plan.draft_revision,
            None,
        )
        .expect_err("stale apply");
    assert_eq!(error.code, ErrorCode::Stale);
    assert_eq!(
        plane
            .plan(&alice, &session.session)
            .expect_err("stale plan")
            .code,
        ErrorCode::Stale
    );
    let refreshed = plane
        .refresh(&alice, &session.session, Some(RefreshPolicy::Replace))
        .expect("refresh");
    assert_eq!(refreshed.revision, "rev-external");
    assert_ne!(refreshed.draft_revision, session.draft_revision);

    let first = plane.open_session(&alice, "widget").expect("first");
    let second = plane.open_session(&alice, "widget").expect("second");
    plane
        .invoke(
            &alice,
            &first.session,
            "widget.set",
            &json!({"value": "one"}),
        )
        .expect("invoke first");
    plane
        .invoke(
            &alice,
            &second.session,
            "widget.set",
            &json!({"value": "two"}),
        )
        .expect("invoke second");
    let plan_a = plane.plan(&alice, &first.session).expect("plan a");
    let plan_b = plane.plan(&alice, &second.session).expect("plan b");
    plane
        .apply(
            &alice,
            &first.session,
            &plan_a.plan_id,
            &plan_a.base_revision,
            &plan_a.draft_revision,
            None,
        )
        .expect("apply a");
    let conflict = plane
        .apply(
            &alice,
            &second.session,
            &plan_b.plan_id,
            &plan_b.base_revision,
            &plan_b.draft_revision,
            None,
        )
        .expect_err("stale plan b");
    assert_eq!(conflict.code, ErrorCode::Stale);
    assert_eq!(
        plane
            .probe(&alice, "widget", None)
            .expect("probe")
            .persistent["value"],
        json!("one")
    );
}

#[test]
fn appearance_external_theme_edit_invalidates_plan() {
    let config = config("appearance-stale");
    let theme_path = config.theme_path.clone();
    let mut plane =
        ControlPlane::with_clock(config, Box::new(ManualClock::new(1000))).expect("plane");
    crate::control::test_appearance::install(&mut plane, theme_path.clone());
    plane.policy_mut().grant("alice", Grant::all("appearance"));
    let alice = Caller::new("alice");
    let session = plane.open_session(&alice, "appearance").expect("session");
    plane
        .invoke(
            &alice,
            &session.session,
            "themes.set",
            &json!({"name": "mono"}),
        )
        .expect("invoke");
    let plan = plane.plan(&alice, &session.session).expect("plan");
    std::fs::create_dir_all(theme_path.parent().expect("root")).expect("dir");
    std::fs::write(&theme_path, "[theme]\nname = \"classic\"\n").expect("external edit");
    let error = plane
        .apply(
            &alice,
            &session.session,
            &plan.plan_id,
            &plan.base_revision,
            &plan.draft_revision,
            None,
        )
        .expect_err("stale appearance plan");
    assert_eq!(error.code, ErrorCode::Stale);
    let _ = std::fs::remove_dir_all(theme_path.parent().expect("root"));
}
