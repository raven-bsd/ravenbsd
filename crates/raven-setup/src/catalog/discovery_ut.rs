// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use super::{Catalog, ModuleKind, ModuleState};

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

    let mut optional = golden;
    optional["future_optional"] = json!({"ignored": true});
    let parsed: Catalog = serde_json::from_value(optional).expect("optional field");
    assert_eq!(parsed, catalog);
}
