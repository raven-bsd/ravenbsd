// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Typed parameters and results for every protocol method in `protocol.md` section 3.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::features::FeatureSet;
use crate::model::{
    CapabilityKind, ConfirmedCommitDescriptor, ModuleState, OperationStatus, SubscriptionTopic,
    TransactionSemantics, TransactionState, TransactionSummary,
};
use crate::version::{ProtocolRange, ProtocolVersion};

/// Empty parameter or result object (`{}`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Empty {}

/// Parameters of `hello`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloParams {
    /// Protocol range offered by the sender.
    pub protocol_range: ProtocolRange,
    /// Presentation/protocol features supported by a frontend.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_features: Option<FeatureSet>,
}

/// Result of `hello`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloResult {
    /// Selected highest common protocol version.
    pub protocol: ProtocolVersion,
    /// Optional protocol features advertised by the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub features: Option<FeatureSet>,
    /// Server identifier/version description.
    pub server: String,
}

/// Parameters of `describe`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DescribeParams {
    /// Class id to describe.
    pub class: String,
}

/// Action metadata returned by `schema`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CapabilityAction {
    /// Query, mutation or operation.
    pub kind: CapabilityKind,
    /// Short human-readable summary.
    pub summary: String,
    /// Mutation semantics, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semantics: Option<TransactionSemantics>,
    /// Confirmed-commit metadata, when supported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_commit: Option<ConfirmedCommitDescriptor>,
}

/// Parameters of `schema`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaParams {
    /// Capability id whose schema is requested.
    pub capability: String,
}

/// Result of `schema`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SchemaResult {
    /// Capability id.
    pub capability: String,
    /// Exact JSON Schema of the capability arguments.
    pub schema: Value,
    /// Optional action metadata for frontends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<CapabilityAction>,
}

/// Parameters of `activate` and `deactivate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleParams {
    /// Module id.
    pub module: String,
}

/// Result of lifecycle activation/deactivation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LifecycleResult {
    /// Module id.
    pub module: String,
    /// Resulting module state.
    pub state: ModuleState,
}

/// Parameters of `health`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthParams {
    /// Optional module id; absent requests all modules without activation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
}

/// Health of one module or the registry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleHealth {
    /// Module id, or `None` for control-plane health.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    /// Lifecycle state.
    pub state: String,
    /// Optional diagnostic reason without secrets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Result of `health`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResult {
    /// Health entries.
    pub modules: Vec<ModuleHealth>,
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

/// Parameters of `open_session`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenSessionParams {
    /// Class id.
    pub class: String,
}

/// Parameters of `close_session`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionParams {
    /// Session id.
    pub session: String,
}

/// Parameters of `probe`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeParams {
    /// Class id.
    pub class: String,
    /// Optional session id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// Parameters of `view`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewParams {
    /// Session id.
    pub session: String,
    /// Page id.
    pub page: String,
}

/// Parameters of `invoke`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InvokeParams {
    /// Session id.
    pub session: String,
    /// Capability id.
    pub capability: String,
    /// Arguments validated against the capability JSON Schema.
    #[serde(default)]
    pub arguments: Value,
}

/// Parameters of `validate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidateParams {
    /// Session id.
    pub session: String,
}

/// Parameters of `plan`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanParams {
    /// Session id.
    pub session: String,
}

/// Parameters of `refresh`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefreshParams {
    /// Session id.
    pub session: String,
    /// Optional merge/replace policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<crate::model::RefreshPolicy>,
}

/// Parameters of `apply`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApplyParams {
    /// Session id.
    pub session: String,
    /// Plan id.
    pub plan_id: String,
    /// Base class revision the plan is bound to.
    pub base_revision: String,
    /// Draft revision the plan is bound to.
    pub draft_revision: String,
    /// Optional approval token/policy metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<Value>,
}

/// Parameters of `transaction_get`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionGetParams {
    /// Transaction id.
    pub transaction_id: String,
}

/// Parameters of `transaction_list`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TransactionListParams {
    /// Optional filter object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<Value>,
}

/// Result of `transaction_list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionListResult {
    /// Bounded transaction summaries for an authorised caller.
    pub transactions: Vec<TransactionSummary>,
}

/// Parameters of `confirm`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfirmParams {
    /// Transaction id.
    pub transaction_id: String,
}

/// Parameters of `rollback`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackParams {
    /// Transaction id.
    pub transaction_id: String,
    /// Opaque rollback token bound to transaction and principal.
    pub token: String,
}

/// Result of `rollback`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackResult {
    /// Id of the rollback transaction or operation.
    pub id: String,
    /// Resulting state.
    pub state: TransactionState,
}

/// Parameters of `operation_get`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationGetParams {
    /// Operation id.
    pub operation_id: String,
}

/// Parameters of `operation_list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationListParams {
    /// Optional owner filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
}

/// Result of `operation_list`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OperationListResult {
    /// Bounded operation records.
    pub operations: Vec<OperationStatus>,
}

/// Parameters of `operation_cancel`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationCancelParams {
    /// Operation id.
    pub operation_id: String,
}

#[cfg(test)]
#[path = "messages_ut.rs"]
mod tests;
