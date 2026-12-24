// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Subscription requests and stable-id/state-only event notifications.

use serde::{Deserialize, Serialize};

/// Event topics accepted by `subscribe`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionTopic {
    /// Registry module/extension changes.
    Registry,
    /// Asynchronous operation updates.
    Operation,
    /// Transaction state updates.
    Transaction,
    /// Session state updates.
    Session,
}

/// Parameters of `subscribe`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscribeParams {
    /// Topics to subscribe to.
    pub topics: Vec<SubscriptionTopic>,
}

/// Result of `subscribe`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscribeResult {
    /// Opaque subscription id.
    pub subscription_id: String,
}

/// Event names emitted on a subscription.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EventTopic {
    /// Module or extension registry changed.
    #[serde(rename = "registry.changed")]
    RegistryChanged,
    /// Operation state or progress changed.
    #[serde(rename = "operation.updated")]
    OperationUpdated,
    /// Transaction state changed.
    #[serde(rename = "transaction.updated")]
    TransactionUpdated,
}

/// Stable-id/state-only event notification.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventNotification {
    /// Event topic.
    pub topic: EventTopic,
    /// Stable id of the changed registry item, operation or transaction.
    pub id: String,
    /// Stable state string.
    pub state: String,
    /// Monotonic event sequence, when supplied by the control plane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence: Option<u64>,
}

#[cfg(test)]
#[path = "notification_ut.rs"]
mod tests;
