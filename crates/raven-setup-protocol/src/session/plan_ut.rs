// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use super::{PlanConfirmation, PlanDiffEntry, PlanParams, PlanResult, PlanStep};
use crate::transaction::TransactionSemantics;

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
    let value = serde_json::to_value(&plan).expect("plan");
    assert_eq!(
        serde_json::from_value::<PlanResult>(value).expect("parse plan"),
        plan
    );
    let params = PlanParams {
        session: "s-7".to_owned(),
    };
    assert_eq!(
        serde_json::to_value(&params).expect("params"),
        json!({"session": "s-7"})
    );
}
