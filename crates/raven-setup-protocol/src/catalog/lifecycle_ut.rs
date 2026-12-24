// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{HealthParams, HealthResult, LifecycleResult, ModuleHealth, ModuleParams};
use crate::catalog::ModuleState;

#[test]
fn lifecycle_and_health_messages_round_trip() {
    let params = ModuleParams {
        module: "raven-module-network".to_owned(),
    };
    assert_eq!(
        serde_json::to_value(&params).expect("params"),
        serde_json::json!({"module": "raven-module-network"})
    );
    let result = LifecycleResult {
        module: "raven-module-network".to_owned(),
        state: ModuleState::Active,
    };
    assert_eq!(
        serde_json::from_value::<LifecycleResult>(
            serde_json::to_value(&result).expect("serialize")
        )
        .expect("deserialize"),
        result
    );
    let health_params = HealthParams { module: None };
    assert_eq!(
        serde_json::to_value(&health_params).expect("health params"),
        serde_json::json!({})
    );
    let health = HealthResult {
        modules: vec![ModuleHealth {
            module: Some("raven-module-network".to_owned()),
            state: "active".to_owned(),
            reason: None,
        }],
    };
    assert_eq!(
        serde_json::from_value::<HealthResult>(serde_json::to_value(&health).expect("serialize"))
            .expect("deserialize"),
        health
    );
}
