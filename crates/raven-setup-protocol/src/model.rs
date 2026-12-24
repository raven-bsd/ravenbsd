// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Discovery, status, view, plan, transaction and operation model objects.
//!
//! Field names match the wire examples and nouns in `protocol.md` sections 2 and 3. Frontends
//! render these semantic objects; no terminal, toolkit or ANSI types appear here.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::ProtocolError;
use crate::version::ProtocolRange;

fn empty_object() -> Value {
    Value::Object(serde_json::Map::new())
}

/// Whether an installed module owns a class or extends another class/category.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModuleKind {
    /// Module owning one configuration class.
    Class,
    /// Module contributing namespaced resources under a target class or category.
    Extension,
}

/// Module lifecycle state reported by discovery and health.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModuleState {
    /// Manifest discovered; module process not started.
    Discovered,
    /// Module process is starting and negotiating its handshake.
    Activating,
    /// Module is active and usable.
    Active,
    /// Module is active with reduced capability or a health warning.
    Degraded,
    /// Manifest or protocol is incompatible with this control plane.
    Incompatible,
    /// Module failed to activate or crashed.
    Failed,
    /// Module is stopping and draining sessions or transactions.
    Stopping,
    /// Module process is stopped.
    Stopped,
}

/// State category supported by a class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateCategory {
    /// State reported by the authoritative service.
    Observed,
    /// Configuration currently effective in the running system.
    Running,
    /// Configuration retained across reboot.
    Persistent,
    /// Proposed session draft.
    Candidate,
}

/// Presentation/navigation metadata for a module or class.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Navigation {
    /// Category title shown by navigation frontends.
    pub category_title: String,
    /// Numeric ordering hint within the category.
    pub order: i32,
}

/// Manifest-only module summary returned by `catalog`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleSummary {
    /// Globally unique module id.
    pub id: String,
    /// Module kind.
    pub kind: ModuleKind,
    /// Owned class id.
    pub class: String,
    /// Display title.
    pub title: String,
    /// Navigation category id.
    pub category: String,
    /// Navigation metadata.
    pub navigation: Navigation,
    /// Module package version.
    pub version: String,
    /// Supported protocol range.
    pub protocol: ProtocolRange,
    /// Current lifecycle state.
    pub state: ModuleState,
    /// Whether manifest and protocol are compatible with this control plane.
    pub compatible: bool,
    /// IDs of extensions attached to this module's class.
    pub extensions: Vec<String>,
}

/// Manifest-only extension summary returned by `catalog`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionSummary {
    /// Globally unique namespaced extension id.
    pub id: String,
    /// Target class attachment, when the extension attaches to a class.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_class: Option<String>,
    /// Target category attachment, when the extension attaches to a category.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_category: Option<String>,
    /// Navigation category id.
    pub category: String,
    /// Class owned by the extension, when it owns state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_class: Option<String>,
    /// Current lifecycle state.
    pub state: ModuleState,
}

/// Manifest-only discovery result returned by `catalog`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Catalog {
    /// Installed class modules.
    pub modules: Vec<ModuleSummary>,
    /// Installed extensions.
    pub extensions: Vec<ExtensionSummary>,
}

/// State support declaration of a class.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigurationDescriptor {
    /// State categories supported by the class.
    pub state_model: Vec<StateCategory>,
    /// Whether any capability can guarantee confirmed commit.
    pub supports_confirmed_commit: bool,
}

/// A semantic page in a class descriptor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageDescriptor {
    /// Stable page id within the class.
    pub id: String,
    /// Display title.
    pub title: String,
    /// Ordering hint within the class.
    pub order: i32,
}

/// Confirmed-commit metadata advertised by a capability.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfirmedCommitDescriptor {
    /// Whether the capability claims a verified durable rollback path.
    pub supported: bool,
    /// Minimum accepted confirmation deadline in seconds.
    pub min_seconds: u64,
    /// Maximum accepted confirmation deadline in seconds.
    pub max_seconds: u64,
}

/// Capability kind in a class descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityKind {
    /// Side-effect-free immediate query.
    Query,
    /// Candidate-draft mutation applied through plan/apply.
    Mutation,
    /// Long-running side-effect-free operation started by `invoke`.
    Operation,
}

/// Semantics guarantee of a plan step or transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransactionSemantics {
    /// Backend guarantees all steps atomic.
    Atomic,
    /// Steps may be undone by verified compensation.
    Compensating,
    /// At least one step cannot be undone.
    Irreversible,
}

impl TransactionSemantics {
    /// Return the weakest guarantee among `self` and `other`.
    pub const fn weakest(self, other: Self) -> Self {
        match (self, other) {
            (Self::Irreversible, _) | (_, Self::Irreversible) => Self::Irreversible,
            (Self::Compensating, _) | (_, Self::Compensating) => Self::Compensating,
            (Self::Atomic, Self::Atomic) => Self::Atomic,
        }
    }
}

/// One typed capability of a class descriptor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CapabilityDescriptor {
    /// Stable capability id, namespaced for extensions.
    pub id: String,
    /// Query, mutation or operation.
    pub kind: CapabilityKind,
    /// Short human-readable summary.
    pub summary: String,
    /// JSON Schema of the capability arguments.
    pub schema: Value,
    /// Mutation semantics, when the capability is a mutation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semantics: Option<TransactionSemantics>,
    /// Confirmed-commit metadata, when supported by the capability.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_commit: Option<ConfirmedCommitDescriptor>,
}

/// Full descriptor of one class, returned after lazy module activation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClassDescriptor {
    /// Class id.
    pub id: String,
    /// Navigation category id.
    pub category: String,
    /// Navigation metadata.
    pub navigation: Navigation,
    /// Display title.
    pub title: String,
    /// Owning module id.
    pub module: String,
    /// Module package version.
    pub version: String,
    /// State-model declaration.
    pub configuration: ConfigurationDescriptor,
    /// Pages exposed by this class.
    pub pages: Vec<PageDescriptor>,
    /// Capabilities exposed by this class.
    pub capabilities: Vec<CapabilityDescriptor>,
}

/// Declarative semantic node kind. The vocabulary is additive in minor versions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewNodeKind {
    /// Grouping section.
    Section,
    /// Form container.
    Form,
    /// Single-line text field.
    Text,
    /// Write-only secret field.
    Secret,
    /// Boolean field.
    Boolean,
    /// Choice or enum field.
    Choice,
    /// Numeric field.
    Numeric,
    /// Multi-line text field.
    Multiline,
    /// List container.
    List,
    /// Table container.
    Table,
    /// Hierarchical navigation tree.
    HierarchicalNavigation,
    /// Conditional branch (`if`/then/else).
    Conditional,
    /// Read-only value display.
    ReadOnly,
    /// Help text.
    Help,
    /// Validation feedback.
    Validation,
    /// Confirmation prompt.
    Confirmation,
    /// Progress display.
    Progress,
    /// Dialog node.
    Dialogs,
    /// Wizard or page-stack node.
    Wizard,
    /// Summary node.
    Summary,
    /// Action bar container.
    ActionBar,
    /// Action referencing a capability and argument binding.
    Action,
}

/// Accessibility metadata attached to a semantic view node.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessibilityMetadata {
    /// Accessible label/name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Accessible description/help.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Semantic role hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

/// Reference from a view action to a typed capability invocation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionBinding {
    /// Capability id to invoke.
    pub capability: String,
    /// Argument binding supplied by the frontend.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Value>,
}

/// One declarative semantic view node.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ViewNode {
    /// Stable node id.
    pub id: String,
    /// Semantic node kind.
    pub kind: ViewNodeKind,
    /// Optional display label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Optional node title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional help text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    /// Optional current value or leaf content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    /// Child nodes for containers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<ViewNode>,
    /// Capability action binding for action nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<ActionBinding>,
    /// Safe fallback node when an optional feature is unsupported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<Box<ViewNode>>,
    /// Required presentation features for this node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<Vec<String>>,
    /// Optional accessibility metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accessibility: Option<AccessibilityMetadata>,
    /// Additive minor-version fields preserved by round trips.
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extensions: BTreeMap<String, Value>,
}

/// A declarative page view.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct View {
    /// Optional view title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Top-level semantic nodes.
    #[serde(default)]
    pub nodes: Vec<ViewNode>,
}

/// One running-versus-persistent difference reported by `probe`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StateDifference {
    /// Dotted configuration path.
    pub path: String,
    /// Running value.
    pub running: Value,
    /// Persistent value.
    pub persistent: Value,
}

/// Result of `probe`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProbeResult {
    /// Class id.
    pub class: String,
    /// Opaque authoritative class revision.
    pub revision: String,
    /// State categories supported by the class.
    pub state_model: Vec<StateCategory>,
    /// Observed state.
    #[serde(default = "empty_object")]
    pub observed: Value,
    /// Running state.
    #[serde(default = "empty_object")]
    pub running: Value,
    /// Persistent state.
    #[serde(default = "empty_object")]
    pub persistent: Value,
    /// Explicit running-versus-persistent differences.
    #[serde(default)]
    pub differences: Vec<StateDifference>,
    /// RFC 3339 observation timestamp.
    pub updated_at: String,
}

/// Result of `open_session`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OpenSessionResult {
    /// Opaque session id.
    pub session: String,
    /// Opaque authoritative class revision bound to the session.
    pub revision: String,
    /// Opaque draft revision.
    pub draft_revision: String,
    /// Initial state combined for the session.
    pub state: Value,
    /// Optional initial view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<View>,
}

/// One validation error or warning.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationIssue {
    /// Dotted path or field reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Stable issue code, when the module supplies one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// Human-readable message.
    pub message: String,
}

/// Result of `validate` and validation summary in a view.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationResult {
    /// Whether the draft is valid.
    pub valid: bool,
    /// Validation errors.
    #[serde(default)]
    pub errors: Vec<ValidationIssue>,
    /// Validation warnings.
    #[serde(default)]
    pub warnings: Vec<ValidationIssue>,
    /// Opaque draft revision validated.
    pub draft_revision: String,
}

/// Result of `view`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ViewResult {
    /// Class id.
    pub class: String,
    /// Page id.
    pub page: String,
    /// Opaque authoritative class revision.
    pub revision: String,
    /// Opaque draft revision.
    pub draft_revision: String,
    /// Combined state for the page.
    pub state: Value,
    /// Declarative view.
    pub view: View,
    /// Validation summary.
    pub validation: ValidationResult,
}

/// Result shape for `invoke`; exactly one category of fields is populated by the module.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InvokeResult {
    /// Query result, for query capabilities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// Updated draft revision, for mutation capabilities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_revision: Option<String>,
    /// Optional validation summary after a mutation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation: Option<ValidationResult>,
    /// Optional updated view after a mutation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<View>,
    /// Operation id, for operation capabilities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
}

impl InvokeResult {
    /// Construct a query result.
    pub fn query(result: Value) -> Self {
        Self {
            result: Some(result),
            draft_revision: None,
            validation: None,
            view: None,
            operation_id: None,
        }
    }

    /// Construct a mutation result.
    pub fn mutation(draft_revision: impl Into<String>) -> Self {
        Self {
            result: None,
            draft_revision: Some(draft_revision.into()),
            validation: None,
            view: None,
            operation_id: None,
        }
    }

    /// Construct an operation-start result.
    pub fn operation(operation_id: impl Into<String>) -> Self {
        Self {
            result: None,
            draft_revision: None,
            validation: None,
            view: None,
            operation_id: Some(operation_id.into()),
        }
    }
}

/// One change entry in a plan diff.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlanDiffEntry {
    /// Target resource or field path.
    pub target: String,
    /// Action name.
    pub action: String,
    /// Field name, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// Value before the change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Value>,
    /// Value after the change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Value>,
    /// Whether the value is secret and redacted in output.
    #[serde(default)]
    pub sensitive: bool,
}

/// One executable plan step with owner, target and semantics.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlanStep {
    /// Stable step id within the plan.
    pub step_id: String,
    /// Owning class/module id.
    pub owner: String,
    /// Target resource or field path.
    pub target: String,
    /// Action name.
    pub action: String,
    /// Field name, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// Value before the change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Value>,
    /// Value after the change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Value>,
    /// Whether the value is secret and redacted in output.
    #[serde(default)]
    pub sensitive: bool,
    /// Step semantics guarantee.
    pub semantics: TransactionSemantics,
    /// Resource keys owned by the step.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<String>,
    /// Step ids or owner/resource dependencies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
}

/// Plan-level confirmation requirement.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanConfirmation {
    /// Whether apply enters confirmed-commit confirmation.
    pub required: bool,
    /// Minimum deadline in seconds, when confirmation is required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_seconds: Option<u64>,
    /// Maximum deadline in seconds, when confirmation is required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_seconds: Option<u64>,
}

/// Result of `plan`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlanResult {
    /// Opaque one-use plan id.
    pub plan_id: String,
    /// Opaque base class revision the plan was built from.
    pub base_revision: String,
    /// Opaque draft revision the plan was built from.
    pub draft_revision: String,
    /// Human-facing semantic diff entries.
    #[serde(default)]
    pub diff: Vec<PlanDiffEntry>,
    /// Executable steps with owners and semantics.
    #[serde(default)]
    pub steps: Vec<PlanStep>,
    /// Resource/class targets.
    #[serde(default)]
    pub targets: Vec<String>,
    /// Non-blocking warnings.
    #[serde(default)]
    pub warnings: Vec<String>,
    /// Overall semantics, the weakest guarantee of all steps.
    pub semantics: TransactionSemantics,
    /// Confirmation requirement, when any step needs confirmed commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<PlanConfirmation>,
    /// RFC 3339 expiry timestamp.
    pub expires: String,
}

/// Draft refresh policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefreshPolicy {
    /// Replace the draft with the observed state.
    Replace,
    /// Merge unchanged draft fields with observed state.
    Merge,
}

/// Conflict details returned when a draft or plan is stale.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictDetails {
    /// Opaque revision expected by the caller.
    pub expected: String,
    /// Opaque current authoritative revision.
    pub current: String,
    /// Optional human-readable explanation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Result of `refresh`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RefreshResult {
    /// Opaque current class revision.
    pub revision: String,
    /// Opaque resulting draft revision.
    pub draft_revision: String,
    /// Conflict details when the stale draft could not be merged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<ConflictDetails>,
    /// Optional updated view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<View>,
}

/// Lifecycle state of a journaled transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransactionState {
    /// Transaction record created.
    Created,
    /// Schema, authorisation and preconditions are being checked.
    Validating,
    /// Resources, locks and snapshots are being prepared.
    Preparing,
    /// All participants prepared; no visible mutation yet.
    Prepared,
    /// Steps are being applied.
    Applying,
    /// Effects applied and waiting for explicit confirmation.
    AwaitingConfirmation,
    /// All steps verified and committed.
    Committed,
    /// Applied steps are being compensated in reverse order.
    Compensating,
    /// Previous observable state was restored and verified.
    RolledBack,
    /// State cannot be resolved without operator recovery.
    RecoveryRequired,
    /// Failure with no externally visible effect.
    Failed,
    /// Unrecoverable or irreversible failure with actual state recorded.
    TerminalFailed,
}

/// Per-step outcome status in transaction summaries and reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    /// Step is recorded but not yet prepared.
    Pending,
    /// Step resources and snapshots are prepared.
    Prepared,
    /// Step is currently applying.
    Applying,
    /// Step was applied and verified.
    Applied,
    /// Step was skipped.
    Skipped,
    /// Step failed before or during application.
    Failed,
    /// Step compensation is running.
    Compensating,
    /// Step compensation completed and verified.
    Compensated,
    /// Step compensation failed and requires recovery.
    CompensationFailed,
    /// Step outcome requires recovery verification.
    RecoveryRequired,
}

/// Recovery status attached to a transaction report or summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryStatus {
    /// Whether operator recovery is required.
    pub required: bool,
    /// Optional diagnostic message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Rollback availability and bound opaque token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackInfo {
    /// Whether rollback is currently available.
    pub available: bool,
    /// Opaque rollback token, only issued when rollback is available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// Semantics of the rollback/compensation operation.
    pub semantics: TransactionSemantics,
}

/// Result of `apply`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApplyResult {
    /// Opaque transaction id.
    pub transaction_id: String,
    /// Current transaction state.
    pub state: TransactionState,
    /// Confirmation deadline, when awaiting confirmation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<String>,
    /// Rollback availability, when defined.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback: Option<RollbackInfo>,
    /// Optional short summary for display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// One transaction step outcome in a summary or report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionStep {
    /// Stable step id.
    pub step_id: String,
    /// Owning class/module id.
    pub owner: String,
    /// Target resource or field path.
    pub target: String,
    /// Step semantics.
    pub semantics: TransactionSemantics,
    /// Actual step status.
    pub status: StepStatus,
    /// Optional diagnostic message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Final transaction report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionReport {
    /// Whether all steps applied and verified.
    pub applied: bool,
    /// Final transaction state.
    pub state: TransactionState,
    /// New opaque class revision, when a state change was verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// Actual step outcomes.
    #[serde(default)]
    pub steps: Vec<TransactionStep>,
    /// Rollback availability and token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback: Option<RollbackInfo>,
    /// Recovery status, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<RecoveryStatus>,
}

/// Journal summary returned by `transaction_get` and listed by `transaction_list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionSummary {
    /// Opaque transaction id.
    pub transaction_id: String,
    /// Current transaction state.
    pub state: TransactionState,
    /// Owning classes/modules.
    pub classes: Vec<String>,
    /// Authenticated principal that started the transaction.
    pub principal: String,
    /// Originating session id, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Base class revision, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_revision: Option<String>,
    /// New class revision, once verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_revision: Option<String>,
    /// Step statuses.
    #[serde(default)]
    pub steps: Vec<TransactionStep>,
    /// Overall transaction semantics.
    pub semantics: TransactionSemantics,
    /// Confirmation deadline, when awaiting confirmation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation_deadline: Option<String>,
    /// Final report, once available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<TransactionReport>,
    /// Rollback availability and token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback: Option<RollbackInfo>,
    /// Recovery status, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<RecoveryStatus>,
}

/// Lifecycle state of a durable asynchronous operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationState {
    /// Accepted and queued.
    Queued,
    /// Actively executing.
    Running,
    /// Waiting for a transaction confirmation.
    WaitingConfirmation,
    /// Cancellation has been requested.
    Cancelling,
    /// Cancelled before completion.
    Cancelled,
    /// Completed successfully.
    Succeeded,
    /// Completed with failure.
    Failed,
    /// Rolled back after completion.
    RolledBack,
    /// Interrupted and requires recovery.
    RecoveryRequired,
}

/// Monotonic operation progress.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationProgress {
    /// Completed work units.
    pub done: u64,
    /// Total work units.
    pub total: u64,
    /// Unit name reported by the owner.
    pub unit: String,
    /// Optional human-readable phase message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Durable asynchronous operation record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OperationStatus {
    /// Unique operation id.
    pub id: String,
    /// Operation kind.
    pub kind: String,
    /// Owner principal/session description.
    pub owner: String,
    /// Originating transaction id, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transaction_id: Option<String>,
    /// Current lifecycle state.
    pub state: OperationState,
    /// Current progress.
    pub progress: OperationProgress,
    /// Whether cancellation can currently be requested.
    pub cancellable: bool,
    /// Phases in which cancellation is not accepted.
    #[serde(default)]
    pub cancellable_phases: Vec<String>,
    /// Result payload, once succeeded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// Failure payload, once failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ProtocolError>,
    /// RFC 3339 creation timestamp.
    pub created: String,
    /// RFC 3339 last-update timestamp.
    pub updated: String,
}

/// Result of `operation_cancel`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationCancelResult {
    /// Operation id.
    pub operation_id: String,
    /// State after the cancellation request.
    pub state: OperationState,
    /// Cancellation phase entered, when accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancellation_phase: Option<String>,
}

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
#[path = "model_ut.rs"]
mod tests;
