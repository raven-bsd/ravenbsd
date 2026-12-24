// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use super::{EventNotification, EventTopic, SubscribeParams, SubscribeResult, SubscriptionTopic};

#[test]
fn events_and_subscriptions_round_trip() {
    let event = EventNotification {
        topic: EventTopic::RegistryChanged,
        id: "raven-module-network".to_owned(),
        state: "active".to_owned(),
        sequence: Some(1),
    };
    let value = serde_json::to_value(&event).expect("event");
    assert_eq!(value["topic"], json!("registry.changed"));
    assert_eq!(
        serde_json::from_value::<EventNotification>(value).expect("parse event"),
        event
    );

    let subscribe = SubscribeParams {
        topics: vec![SubscriptionTopic::Registry, SubscriptionTopic::Transaction],
    };
    assert_eq!(
        serde_json::to_value(&subscribe).expect("subscribe"),
        json!({"topics": ["registry", "transaction"]})
    );
    let result = SubscribeResult {
        subscription_id: "sub-1".to_owned(),
    };
    assert_eq!(
        serde_json::to_value(&result).expect("subscribe result"),
        json!({"subscription_id": "sub-1"})
    );
}
