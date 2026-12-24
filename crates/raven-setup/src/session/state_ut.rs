// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use super::{ProbeParams, ProbeResult, StateCategory};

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

    let mut with_optional = golden;
    with_optional["future_optional"] = json!({"ignored": true});
    let parsed: ProbeResult = serde_json::from_value(with_optional).expect("optional field");
    assert_eq!(parsed, probe);
    let params = ProbeParams {
        class: "network".to_owned(),
        session: Some("s-7".to_owned()),
    };
    assert_eq!(
        serde_json::to_value(&params).expect("params"),
        json!({"class": "network", "session": "s-7"})
    );
}
