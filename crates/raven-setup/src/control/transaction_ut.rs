// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::auth::{Caller, Grant};
use crate::control::test_support::{FakeModule, manifest};
use crate::control::{ControlConfig, ControlPlane, ManualClock};
use crate::journal::{JournalRecord, JournalStore, TransactionJournal};
use crate::transaction::{StepStatus, TransactionSemantics, TransactionState};
use crate::wire::ErrorCode;

fn scratch(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("raven-setup-tx-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    root
}

fn config(name: &str) -> ControlConfig {
    let root = scratch(name);
    let mut config = ControlConfig::new(root.join("journal"));
    config.theme_path = root.join("theme.toml");
    config
}

fn setup(name: &str, template: FakeModule) -> (ControlPlane, ManualClock, Caller) {
    let clock = ManualClock::new(1000);
    let mut plane = ControlPlane::with_clock(config(name), Box::new(clock.clone())).expect("plane");
    plane.policy_mut().grant("alice", Grant::all("widget"));
    plane
        .register_builtin_module(template.manifest.clone(), template.factory())
        .expect("register");
    (plane, clock, Caller::new("alice"))
}

fn applied_plan(
    plane: &mut ControlPlane,
    caller: &Caller,
) -> (String, crate::session::ApplyResult) {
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
    (session.session, applied)
}

#[test]
fn invalid_rollback_token_is_rejected_and_supported_rollback_restores_state() {
    let template = FakeModule::new(
        "raven-module-widget",
        "widget",
        json!({"value": "old"}),
        Arc::new(Mutex::new(Vec::new())),
    );
    let (mut plane, _clock, alice) = setup("rollback", template);
    let (_session, applied) = applied_plan(&mut plane, &alice);
    assert_eq!(applied.state, TransactionState::Committed);
    let rollback = applied.rollback.expect("rollback info");
    assert!(rollback.available);
    let token = rollback.token.expect("token");

    let error = plane
        .rollback(&alice, &applied.transaction_id, "wrong-token")
        .expect_err("invalid token");
    assert_eq!(error.code, ErrorCode::Denied);
    assert_eq!(
        plane
            .probe(&alice, "widget", None)
            .expect("probe")
            .persistent["value"],
        json!("new")
    );
    let result = plane
        .rollback(&alice, &applied.transaction_id, &token)
        .expect("rollback");
    assert_eq!(result.state, TransactionState::RolledBack);
    assert_eq!(
        plane
            .probe(&alice, "widget", None)
            .expect("probe")
            .persistent["value"],
        json!("old")
    );
    assert_eq!(
        plane
            .transaction_get(&alice, &applied.transaction_id)
            .expect("summary")
            .state,
        TransactionState::RolledBack
    );
}

#[test]
fn compensation_failure_is_recovery_required_never_success() {
    let template = FakeModule::new(
        "raven-module-widget",
        "widget",
        json!({"value": "old"}),
        Arc::new(Mutex::new(Vec::new())),
    )
    .fail_apply(true)
    .fail_compensate(true);
    let (mut plane, _clock, alice) = setup("compensation-failure", template);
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
        .expect_err("apply failed");
    assert_eq!(error.code, ErrorCode::Recovery);
    let transaction_id = error
        .details
        .as_ref()
        .and_then(|details| details.get("transaction_id"))
        .and_then(Value::as_str)
        .expect("transaction id")
        .to_owned();
    let summary = plane
        .transaction_get(&alice, &transaction_id)
        .expect("summary");
    assert_eq!(summary.state, TransactionState::RecoveryRequired);
    assert!(summary.recovery.as_ref().expect("recovery").required);
    assert!(!summary.result.as_ref().expect("report").applied);
    assert_eq!(
        plane
            .probe(&alice, "widget", None)
            .expect("probe")
            .persistent["value"],
        json!("old")
    );
}

#[test]
fn cross_module_coordination_orders_prepare_apply_and_reverse_compensation() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let alpha = FakeModule::new(
        "raven-module-alpha",
        "alpha",
        json!({"value": "a-old"}),
        log.clone(),
    );
    let beta_manifest = manifest("raven-module-beta", "beta", &["raven-module-alpha"]);
    let beta = FakeModule::with_manifest(beta_manifest, json!({"value": "b-old"}), log.clone());
    let clock = ManualClock::new(1000);
    let mut plane = ControlPlane::with_clock(config("cross-ok"), Box::new(clock)).expect("plane");
    plane.policy_mut().grant("alice", Grant::all("alpha"));
    plane.policy_mut().grant("alice", Grant::all("beta"));
    plane
        .register_builtin_module(alpha.manifest.clone(), alpha.clone().factory())
        .expect("alpha");
    plane
        .register_builtin_module(beta.manifest.clone(), beta.clone().factory())
        .expect("beta");
    let alice = Caller::new("alice");
    let session_a = plane.open_session(&alice, "alpha").expect("session a");
    let session_b = plane.open_session(&alice, "beta").expect("session b");
    plane
        .invoke(
            &alice,
            &session_a.session,
            "alpha.set",
            &json!({"value": "a-new"}),
        )
        .expect("invoke a");
    plane
        .invoke(
            &alice,
            &session_b.session,
            "beta.set",
            &json!({"value": "b-new"}),
        )
        .expect("invoke b");
    let result = plane
        .apply_coordinated(
            &alice,
            &[session_b.session.clone(), session_a.session.clone()],
        )
        .expect("coordinated apply");
    assert_eq!(result.state, TransactionState::Committed);
    let phases: Vec<String> = log
        .lock()
        .expect("log")
        .iter()
        .filter(|entry| !entry.starts_with("invoke:"))
        .cloned()
        .collect();
    assert_eq!(
        phases,
        vec![
            "prepare:alpha".to_owned(),
            "prepare:beta".to_owned(),
            "apply:alpha".to_owned(),
            "apply:beta".to_owned(),
        ]
    );
    assert_eq!(alpha.persistent()["value"], json!("a-new"));
    assert_eq!(beta.persistent()["value"], json!("b-new"));
    plane
        .plan(&alice, &session_a.session)
        .expect("session a refreshed after coordinated apply");
    plane
        .plan(&alice, &session_b.session)
        .expect("session b refreshed after coordinated apply");

    let log = Arc::new(Mutex::new(Vec::new()));
    let alpha = FakeModule::new(
        "raven-module-alpha",
        "alpha",
        json!({"value": "a-old"}),
        log.clone(),
    );
    let beta = FakeModule::with_manifest(
        manifest("raven-module-beta", "beta", &["raven-module-alpha"]),
        json!({"value": "b-old"}),
        log.clone(),
    )
    .fail_apply(true);
    let mut plane =
        ControlPlane::with_clock(config("cross-fail"), Box::new(ManualClock::new(1000)))
            .expect("plane");
    plane.policy_mut().grant("alice", Grant::all("alpha"));
    plane.policy_mut().grant("alice", Grant::all("beta"));
    plane
        .register_builtin_module(alpha.manifest.clone(), alpha.clone().factory())
        .expect("alpha");
    plane
        .register_builtin_module(beta.manifest.clone(), beta.clone().factory())
        .expect("beta");
    let session_a = plane.open_session(&alice, "alpha").expect("session a");
    let session_b = plane.open_session(&alice, "beta").expect("session b");
    plane
        .invoke(
            &alice,
            &session_a.session,
            "alpha.set",
            &json!({"value": "a-new"}),
        )
        .expect("invoke a");
    plane
        .invoke(
            &alice,
            &session_b.session,
            "beta.set",
            &json!({"value": "b-new"}),
        )
        .expect("invoke b");
    let error = plane
        .apply_coordinated(
            &alice,
            &[session_a.session.clone(), session_b.session.clone()],
        )
        .expect_err("partial");
    assert_eq!(error.code, ErrorCode::Partial);
    let phases: Vec<String> = log
        .lock()
        .expect("log")
        .iter()
        .filter(|entry| !entry.starts_with("invoke:"))
        .cloned()
        .collect();
    assert_eq!(
        phases,
        vec![
            "prepare:alpha".to_owned(),
            "prepare:beta".to_owned(),
            "apply:alpha".to_owned(),
            "apply:beta".to_owned(),
            "compensate:beta".to_owned(),
            "compensate:alpha".to_owned(),
        ]
    );
    assert_eq!(alpha.persistent()["value"], json!("a-old"));
    assert_eq!(beta.persistent()["value"], json!("b-old"));
    let tx_id = error
        .details
        .as_ref()
        .and_then(|details| details.get("transaction_id"))
        .and_then(Value::as_str)
        .expect("transaction id");
    assert_eq!(
        plane.transaction_get(&alice, tx_id).expect("summary").state,
        TransactionState::RolledBack
    );
}

fn manual_tx(
    id: &str,
    state: TransactionState,
    prepared: BTreeMap<String, Value>,
) -> JournalRecord {
    JournalRecord::Transaction(TransactionJournal {
        id: id.to_owned(),
        state,
        classes: vec!["appearance".to_owned()],
        module_ids: vec!["raven-module-appearance".to_owned()],
        principal: "alice".to_owned(),
        agent: false,
        session: None,
        base_revisions: BTreeMap::new(),
        draft_revision: None,
        plan_id: None,
        plan_hash: "hash".to_owned(),
        steps: Vec::new(),
        step_statuses: vec![StepStatus::Applied],
        semantics: TransactionSemantics::Compensating,
        confirmation_deadline: None,
        confirmation_seconds: None,
        prepared,
        rollback: None,
        new_revision: None,
        report: None,
        error: None,
        recovery_marker: false,
        created_at: 10,
        updated_at: 10,
    })
}

#[test]
fn restart_recovers_journal_boundaries_and_unknown_outcomes_require_recovery() {
    let root = scratch("recovery");
    let journal_dir = root.join("journal");
    let theme = root.join("theme.toml");
    std::fs::create_dir_all(theme.parent().expect("parent")).expect("root");
    let previous = "[theme]\nname = \"classic\"\n";
    std::fs::write(&theme, "[theme]\nname = \"mono\"\n").expect("applied effect");
    let mut store = JournalStore::open(&journal_dir).expect("journal");
    let prepared = BTreeMap::from([(
        "raven-module-appearance".to_owned(),
        json!({"existed": true, "content": previous}),
    )]);
    store
        .put(manual_tx(
            "tx-recover",
            TransactionState::Applying,
            prepared,
        ))
        .expect("put");
    drop(store);
    let mut config = ControlConfig::new(&journal_dir);
    config.theme_path = theme.clone();
    let mut plane =
        ControlPlane::open_unrecovered(config, Box::new(ManualClock::new(1000))).expect("plane");
    crate::control::test_appearance::install(&mut plane, theme.clone());
    plane.recover().expect("recover");
    plane.policy_mut().grant("alice", Grant::all("appearance"));
    let alice = Caller::new("alice");
    assert_eq!(
        std::fs::read_to_string(&theme).expect("theme"),
        previous,
        "recovery must compensate the applied effect"
    );
    assert_eq!(
        plane
            .transaction_get(&alice, "tx-recover")
            .expect("summary")
            .state,
        TransactionState::RolledBack
    );

    let root = scratch("unknown");
    let journal_dir = root.join("journal");
    let theme = root.join("theme.toml");
    let mut store = JournalStore::open(&journal_dir).expect("journal");
    store
        .put(manual_tx(
            "tx-unknown",
            TransactionState::Applying,
            BTreeMap::new(),
        ))
        .expect("put");
    drop(store);
    let mut config = ControlConfig::new(&journal_dir);
    config.theme_path = theme.clone();
    let mut plane =
        ControlPlane::open_unrecovered(config, Box::new(ManualClock::new(1000))).expect("plane");
    crate::control::test_appearance::install(&mut plane, theme);
    plane.recover().expect("recover");
    plane.policy_mut().grant("alice", Grant::all("appearance"));
    let summary = plane
        .transaction_get(&alice, "tx-unknown")
        .expect("summary");
    assert_eq!(summary.state, TransactionState::RecoveryRequired);
    assert!(summary.recovery.expect("recovery").required);
}

#[test]
fn committed_transactions_survive_restart() {
    let root = scratch("restart-commit");
    let journal_dir = root.join("journal");
    let theme = root.join("theme.toml");
    let mut config = ControlConfig::new(&journal_dir);
    config.theme_path = theme.clone();
    let mut plane =
        ControlPlane::with_clock(config.clone(), Box::new(ManualClock::new(1000))).expect("plane");
    crate::control::test_appearance::install(&mut plane, theme.clone());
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
    assert_eq!(applied.state, TransactionState::Committed);
    drop(plane);
    let mut reopened =
        ControlPlane::with_clock(config, Box::new(ManualClock::new(2000))).expect("reopen");
    crate::control::test_appearance::install(&mut reopened, theme.clone());
    reopened
        .policy_mut()
        .grant("alice", Grant::all("appearance"));
    let summary = reopened
        .transaction_get(&alice, &applied.transaction_id)
        .expect("summary");
    assert_eq!(summary.state, TransactionState::Committed);
    assert!(
        std::fs::read_to_string(&theme)
            .expect("theme")
            .contains("mono")
    );
    let _ = std::fs::remove_dir_all(&root);
}
