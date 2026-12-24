// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use super::{HelloParams, HelloResult};
use crate::wire::{FeatureSet, ProtocolRange, ProtocolVersion};

fn features(items: &[&str]) -> FeatureSet {
    items.iter().copied().collect()
}

#[test]
fn hello_advertises_ranges_and_features() {
    let params = HelloParams {
        protocol_range: ProtocolRange::new(ProtocolVersion::new(1, 0), ProtocolVersion::new(1, 2)),
        client_features: Some(features(&["view.table", "operation.async"])),
    };
    let value = serde_json::to_value(&params).expect("params");
    assert_eq!(
        value,
        json!({
            "protocol_range": {
                "min": {"major": 1, "minor": 0},
                "max": {"major": 1, "minor": 2}
            },
            "client_features": ["operation.async", "view.table"]
        })
    );
    assert_eq!(
        serde_json::from_value::<HelloParams>(value).expect("parse params"),
        params
    );

    let result = HelloResult {
        protocol: ProtocolVersion::new(1, 1),
        features: Some(features(&["confirmed_commit"])),
        server: "ravend 1.0.0".to_owned(),
    };
    let value = serde_json::to_value(&result).expect("result");
    assert_eq!(
        value,
        json!({
            "protocol": {"major": 1, "minor": 1},
            "features": ["confirmed_commit"],
            "server": "ravend 1.0.0"
        })
    );
    assert_eq!(
        serde_json::from_value::<HelloResult>(value).expect("parse result"),
        result
    );
}
