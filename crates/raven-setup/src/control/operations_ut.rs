// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::path::PathBuf;

use serde_json::json;

use crate::auth::{Caller, Grant, Permission};
use crate::control::{ControlConfig, ControlPlane, ManualClock};
use crate::events::EventTopic;
use crate::operation::OperationState;
use crate::wire::ErrorCode;

fn scratch(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("raven-setup-ops-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    root
}

fn config(name: &str) -> ControlConfig {
    let root = scratch(name);
    let mut config = ControlConfig::new(root.join("journal"));
    config.theme_path = root.join("theme.toml");
    config
}

fn operation_plane(name: &str) -> (ControlPlane, ManualClock, Caller) {
    let clock = ManualClock::new(1000);
    let mut plane = ControlPlane::with_clock(config(name), Box::new(clock.clone())).expect("plane");
    plane
        .policy_mut()
        .grant("alice", Grant::class("*", Permission::ALL));
    (plane, clock, Caller::new("alice"))
}

#[test]
fn reconnect_returns_same_operation_and_events_are_monotonic() {
    let (mut plane, _clock, alice) = operation_plane("reconnect");
    let started = plane
        .start_operation(&alice, "storage-scan", "s-1", vec!["scan".to_owned()])
        .expect("start");
    assert_eq!(started.state, OperationState::Running);
    let id = started.id.clone();
    let second = plane
        .update_operation(&id, "scan", 1, 3, "devices", Some("scanning"))
        .expect("update");
    assert_eq!(second.progress.done, 1);
    let third = plane
        .update_operation(&id, "scan", 3, 3, "devices", Some("finishing"))
        .expect("update");
    assert_eq!(third.progress.done, 3);
    let completed = plane
        .complete_operation(&id, json!({"devices": ["sda", "sdb"]}))
        .expect("complete");
    assert_eq!(completed.state, OperationState::Succeeded);
    assert_eq!(completed.result, Some(json!({"devices": ["sda", "sdb"]})));

    plane
        .policy_mut()
        .grant("bob", Grant::class("*", Permission::ALL));
    let bob = Caller::new("bob");
    let reconnected = plane.get_operation(&bob, &id).expect("reconnect");
    assert_eq!(reconnected.id, id);
    assert_eq!(reconnected.state, OperationState::Succeeded);
    assert_eq!(reconnected.result, Some(json!({"devices": ["sda", "sdb"]})));
    let listed = plane.list_operations(&bob, Some("s-1")).expect("list");
    assert_eq!(listed.operations.len(), 1);
    let events: Vec<u64> = plane
        .events()
        .iter()
        .filter(|event| event.topic == EventTopic::OperationUpdated && event.id == id)
        .filter_map(|event| event.sequence)
        .collect();
    assert!(events.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(events.len(), 4);
}

#[test]
fn frontend_disconnect_does_not_cancel_operation() {
    let (mut plane, _clock, alice) = operation_plane("disconnect");
    let theme_path = plane.config().theme_path.clone();
    crate::control::test_appearance::install(&mut plane, theme_path);
    let session = plane.open_session(&alice, "appearance").expect("session");
    let started = plane
        .start_operation(
            &alice,
            "storage-scan",
            &session.session,
            vec!["scan".to_owned()],
        )
        .expect("start");
    plane
        .close_session(&alice, &session.session)
        .expect("disconnect");
    let bob = Caller::new("bob");
    plane
        .policy_mut()
        .grant("bob", Grant::class("*", Permission::ALL));
    assert_eq!(
        plane
            .get_operation(&bob, &started.id)
            .expect("get from another frontend")
            .state,
        OperationState::Running
    );
    plane
        .complete_operation(&started.id, json!({"devices": ["sda"]}))
        .expect("complete");
    let reconnected = plane.get_operation(&bob, &started.id).expect("reconnect");
    assert_eq!(reconnected.id, started.id);
    assert_eq!(reconnected.result, Some(json!({"devices": ["sda"]})));
}

#[test]
fn non_cancellable_phase_refuses_and_cancellable_phase_terminates() {
    let (mut plane, _clock, alice) = operation_plane("cancel");
    let started = plane
        .start_operation(&alice, "apply", "s-2", vec!["scan".to_owned()])
        .expect("start");
    let id = started.id.clone();
    plane
        .update_operation(&id, "apply", 1, 2, "steps", None)
        .expect("phase apply");
    let refused = plane
        .cancel_operation(&alice, &id)
        .expect_err("not cancellable in apply");
    assert_eq!(refused.code, ErrorCode::Unsupported);
    assert_eq!(
        plane.get_operation(&alice, &id).expect("state").state,
        OperationState::Running
    );
    plane
        .update_operation(&id, "scan", 1, 2, "steps", None)
        .expect("phase scan");
    let cancelled = plane.cancel_operation(&alice, &id).expect("cancelled");
    assert_eq!(cancelled.state, OperationState::Cancelled);
    assert_eq!(cancelled.cancellation_phase.as_deref(), Some("scan"));
    assert_eq!(
        plane.get_operation(&alice, &id).expect("state").state,
        OperationState::Cancelled
    );
}

#[test]
fn terminal_operations_survive_restart_and_interrupted_ones_require_recovery() {
    let config = config("restart");
    let mut plane =
        ControlPlane::with_clock(config.clone(), Box::new(ManualClock::new(1000))).expect("plane");
    plane
        .policy_mut()
        .grant("alice", Grant::class("*", Permission::ALL));
    let alice = Caller::new("alice");
    let completed = plane
        .start_operation(&alice, "scan", "s-1", Vec::new())
        .expect("start");
    plane
        .complete_operation(&completed.id, json!({"ok": true}))
        .expect("complete");
    let running = plane
        .start_operation(&alice, "long", "s-1", Vec::new())
        .expect("start running");
    drop(plane);

    let mut reopened =
        ControlPlane::with_clock(config, Box::new(ManualClock::new(2000))).expect("reopen");
    reopened
        .policy_mut()
        .grant("alice", Grant::class("*", Permission::ALL));
    let old = reopened
        .get_operation(&alice, &completed.id)
        .expect("completed persisted");
    assert_eq!(old.state, OperationState::Succeeded);
    assert_eq!(old.result, Some(json!({"ok": true})));
    let interrupted = reopened
        .get_operation(&alice, &running.id)
        .expect("interrupted persisted");
    assert_eq!(interrupted.state, OperationState::RecoveryRequired);
    assert_eq!(interrupted.error.expect("error").code, ErrorCode::Recovery);
}
