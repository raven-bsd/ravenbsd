// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::collections::BTreeMap;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use super::*;

fn round_trip<T>(value: &T)
where
    T: Serialize + DeserializeOwned + PartialEq + core::fmt::Debug,
{
    let serialized = serde_json::to_value(value).expect("serialize");
    let parsed: T = serde_json::from_value(serialized).expect("deserialize");
    assert_eq!(&parsed, value);
}

#[test]
fn catalog_matches_the_golden_discovery_model() {
    let golden = json!({
        "modules": [{
            "id": "raven-module-network",
            "kind": "class",
            "class": "network",
            "title": "Network",
            "category": "network",
            "navigation": {"category_title": "Network", "order": 20},
            "version": "1.0.0",
            "protocol": {"min": {"major": 1, "minor": 0}, "max": {"major": 1, "minor": 0}},
            "state": "discovered",
            "compatible": true,
            "extensions": []
        }],
        "extensions": [{
            "id": "vendor.vpn",
            "target_class": "network",
            "category": "network",
            "own_class": "vpn",
            "state": "discovered"
        }]
    });
    let catalog: Catalog = serde_json::from_value(golden.clone()).expect("catalog");
    assert_eq!(catalog.modules[0].kind, ModuleKind::Class);
    assert_eq!(catalog.modules[0].state, ModuleState::Discovered);
    assert_eq!(catalog.extensions[0].id, "vendor.vpn");
    assert_eq!(catalog.extensions[0].own_class.as_deref(), Some("vpn"));
    assert_eq!(serde_json::to_value(&catalog).expect("serialize"), golden);
}

#[test]
fn class_descriptor_matches_the_golden_describe_model() {
    let golden = json!({
        "id": "network",
        "category": "network",
        "navigation": {"category_title": "Network", "order": 20},
        "title": "Network",
        "module": "raven-module-network",
        "version": "1.0.0",
        "configuration": {
            "state_model": ["observed", "running", "persistent", "candidate"],
            "supports_confirmed_commit": true
        },
        "pages": [
            {"id": "interfaces", "title": "Interfaces", "order": 10},
            {"id": "wifi", "title": "Wi-Fi", "order": 20},
            {"id": "dns", "title": "DNS", "order": 30},
            {"id": "routing", "title": "Routing", "order": 40},
            {"id": "mptcp", "title": "MPTCP", "order": 50}
        ],
        "capabilities": [{
            "id": "interfaces.address",
            "kind": "mutation",
            "summary": "Set interface addressing",
            "schema": {"type": "object", "properties": {}},
            "semantics": "compensating",
            "confirmed_commit": {"supported": true, "min_seconds": 15, "max_seconds": 300}
        }]
    });
    let descriptor: ClassDescriptor = serde_json::from_value(golden.clone()).expect("descriptor");
    assert_eq!(descriptor.pages.len(), 5);
    assert_eq!(descriptor.capabilities[0].kind, CapabilityKind::Mutation);
    assert_eq!(
        descriptor.capabilities[0].semantics,
        Some(TransactionSemantics::Compensating)
    );
    assert_eq!(descriptor.configuration.state_model.len(), 4);
    assert_eq!(
        serde_json::to_value(&descriptor).expect("serialize"),
        golden
    );
}

#[test]
fn probe_matches_the_golden_state_model_and_ignores_unknown_optional_fields() {
    let golden = json!({
        "class": "network",
        "revision": "rev-opaque-14",
        "state_model": ["observed", "running", "persistent"],
        "observed": {},
        "running": {},
        "persistent": {},
        "differences": [
            {"path": "interfaces.eth0.mode", "running": "dhcp", "persistent": "static"}
        ],
        "updated_at": "2026-12-24T14:00:00Z"
    });
    let probe: ProbeResult = serde_json::from_value(golden.clone()).expect("probe");
    assert_eq!(probe.revision, "rev-opaque-14");
    assert_eq!(probe.state_model[0], StateCategory::Observed);
    assert_eq!(probe.differences[0].running, json!("dhcp"));
    round_trip(&probe);

    let mut with_optional = golden;
    with_optional["future_optional"] = json!({"ignored": true});
    let parsed: ProbeResult = serde_json::from_value(with_optional).expect("optional field");
    assert_eq!(parsed, probe);
}

#[test]
fn view_model_round_trips_and_preserves_additive_node_fields() {
    let mut extensions = BTreeMap::new();
    extensions.insert("future_widget_hint".to_owned(), json!({"collapsed": true}));
    let node = ViewNode {
        id: "addressing".to_owned(),
        kind: ViewNodeKind::Section,
        label: Some("Addressing".to_owned()),
        title: None,
        help: Some("Interface addressing".to_owned()),
        value: None,
        children: vec![ViewNode {
            id: "mode".to_owned(),
            kind: ViewNodeKind::Choice,
            label: Some("Mode".to_owned()),
            title: None,
            help: None,
            value: Some(json!("dhcp")),
            children: Vec::new(),
            action: None,
            fallback: Some(Box::new(ViewNode {
                id: "mode_fallback".to_owned(),
                kind: ViewNodeKind::Text,
                label: Some("Mode".to_owned()),
                title: None,
                help: None,
                value: Some(json!("dhcp")),
                children: Vec::new(),
                action: None,
                fallback: None,
                required: None,
                accessibility: None,
                extensions: BTreeMap::new(),
            })),
            required: Some(vec!["view.choice".to_owned()]),
            accessibility: Some(AccessibilityMetadata {
                label: Some("Interface mode".to_owned()),
                description: None,
                role: Some("radiogroup".to_owned()),
            }),
            extensions,
        }],
        action: Some(ActionBinding {
            capability: "interfaces.address".to_owned(),
            arguments: Some(json!({"interface": "eth0"})),
        }),
        fallback: None,
        required: None,
        accessibility: None,
        extensions: BTreeMap::new(),
    };
    let view = View {
        title: Some("Interfaces".to_owned()),
        nodes: vec![node],
    };
    let value = serde_json::to_value(&view).expect("serialize");
    assert_eq!(
        value["nodes"][0]["children"][0]["future_widget_hint"]["collapsed"],
        json!(true)
    );
    let parsed: View = serde_json::from_value(value).expect("deserialize");
    assert_eq!(parsed, view);

    let result = ViewResult {
        class: "network".to_owned(),
        page: "interfaces".to_owned(),
        revision: "rev-1".to_owned(),
        draft_revision: "draft-1".to_owned(),
        state: json!({}),
        view,
        validation: ValidationResult {
            valid: true,
            errors: Vec::new(),
            warnings: vec![ValidationIssue {
                path: Some("interfaces.eth0.mode".to_owned()),
                code: Some("W_EXTERNAL".to_owned()),
                message: "persistent differs from running".to_owned(),
            }],
            draft_revision: "draft-1".to_owned(),
        },
    };
    round_trip(&result);
}

#[test]
fn plan_result_matches_the_golden_plan_shape() {
    let step = PlanStep {
        step_id: "step-1".to_owned(),
        owner: "network".to_owned(),
        target: "eth0".to_owned(),
        action: "set".to_owned(),
        field: Some("mode".to_owned()),
        before: Some(json!("dhcp")),
        after: Some(json!("static")),
        sensitive: false,
        semantics: TransactionSemantics::Compensating,
        resources: vec!["network/eth0".to_owned()],
        depends_on: vec!["step-0".to_owned()],
    };
    let golden_step = json!({
        "step_id": "step-1",
        "owner": "network",
        "target": "eth0",
        "action": "set",
        "field": "mode",
        "before": "dhcp",
        "after": "static",
        "sensitive": false,
        "semantics": "compensating",
        "resources": ["network/eth0"],
        "depends_on": ["step-0"]
    });
    assert_eq!(serde_json::to_value(&step).expect("step"), golden_step);
    let parsed_step: PlanStep = serde_json::from_value(golden_step).expect("parse step");
    assert_eq!(parsed_step, step);

    let plan = PlanResult {
        plan_id: "p-8".to_owned(),
        base_revision: "rev-opaque-14".to_owned(),
        draft_revision: "draft-opaque-3".to_owned(),
        diff: vec![PlanDiffEntry {
            target: "eth0".to_owned(),
            action: "set".to_owned(),
            field: Some("mode".to_owned()),
            before: Some(json!("dhcp")),
            after: Some(json!("static")),
            sensitive: false,
        }],
        steps: vec![step],
        targets: vec!["eth0".to_owned()],
        warnings: vec!["disconnects management".to_owned()],
        semantics: TransactionSemantics::Compensating,
        confirmation: Some(PlanConfirmation {
            required: true,
            min_seconds: Some(15),
            max_seconds: Some(300),
        }),
        expires: "2026-12-24T14:05:00Z".to_owned(),
    };
    round_trip(&plan);
}

#[test]
fn transactions_operations_and_events_round_trip() {
    let step = TransactionStep {
        step_id: "step-1".to_owned(),
        owner: "network".to_owned(),
        target: "eth0".to_owned(),
        semantics: TransactionSemantics::Compensating,
        status: StepStatus::Applied,
        message: None,
    };
    let rollback = RollbackInfo {
        available: true,
        token: Some("r-8".to_owned()),
        semantics: TransactionSemantics::Compensating,
    };
    let report = TransactionReport {
        applied: true,
        state: TransactionState::AwaitingConfirmation,
        revision: Some("rev-opaque-15".to_owned()),
        steps: vec![step.clone()],
        rollback: Some(rollback.clone()),
        recovery: Some(RecoveryStatus {
            required: false,
            message: None,
        }),
    };
    let summary = TransactionSummary {
        transaction_id: "t-8".to_owned(),
        state: TransactionState::AwaitingConfirmation,
        classes: vec!["network".to_owned()],
        principal: "bo".to_owned(),
        session: Some("s-7".to_owned()),
        base_revision: Some("rev-opaque-14".to_owned()),
        new_revision: Some("rev-opaque-15".to_owned()),
        steps: vec![step],
        semantics: TransactionSemantics::Compensating,
        confirmation_deadline: Some("2026-12-24T14:05:00Z".to_owned()),
        result: Some(report),
        rollback: Some(rollback),
        recovery: None,
    };
    round_trip(&summary);

    let operation = OperationStatus {
        id: "op-1".to_owned(),
        kind: "storage.discover".to_owned(),
        owner: "s-7".to_owned(),
        transaction_id: None,
        state: OperationState::Running,
        progress: OperationProgress {
            done: 2,
            total: 5,
            unit: "devices".to_owned(),
            message: Some("scanning".to_owned()),
        },
        cancellable: false,
        cancellable_phases: vec!["applying".to_owned()],
        result: None,
        error: None,
        created: "2026-12-24T14:00:00Z".to_owned(),
        updated: "2026-12-24T14:00:01Z".to_owned(),
    };
    round_trip(&operation);

    let event = EventNotification {
        topic: EventTopic::RegistryChanged,
        id: "raven-module-network".to_owned(),
        state: "active".to_owned(),
        sequence: Some(1),
    };
    let value = serde_json::to_value(&event).expect("event");
    assert_eq!(value["topic"], json!("registry.changed"));
    let parsed: EventNotification = serde_json::from_value(value).expect("parse event");
    assert_eq!(parsed, event);
}

#[test]
fn semantics_weakest_is_the_weakest_step_guarantee() {
    assert_eq!(
        TransactionSemantics::Atomic.weakest(TransactionSemantics::Atomic),
        TransactionSemantics::Atomic
    );
    assert_eq!(
        TransactionSemantics::Atomic.weakest(TransactionSemantics::Compensating),
        TransactionSemantics::Compensating
    );
    assert_eq!(
        TransactionSemantics::Compensating.weakest(TransactionSemantics::Irreversible),
        TransactionSemantics::Irreversible
    );
    assert_eq!(
        TransactionSemantics::Irreversible.weakest(TransactionSemantics::Atomic),
        TransactionSemantics::Irreversible
    );
    assert_eq!(
        serde_json::to_value(TransactionSemantics::Irreversible).expect("semantics"),
        json!("irreversible")
    );
}
