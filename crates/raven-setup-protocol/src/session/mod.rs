// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Sessions, state probes, views, validation, invocation, planning and apply.

mod apply;
mod invoke;
mod lifecycle;
mod plan;
mod refresh;
mod state;
mod validation;
mod view;

pub use apply::{ApplyParams, ApplyResult};
pub use invoke::{InvokeParams, InvokeResult};
pub use lifecycle::{OpenSessionParams, OpenSessionResult, SessionParams};
pub use plan::{PlanConfirmation, PlanDiffEntry, PlanParams, PlanResult, PlanStep};
pub use refresh::{ConflictDetails, RefreshParams, RefreshPolicy, RefreshResult};
pub use state::{ProbeParams, ProbeResult, StateCategory, StateDifference};
pub use validation::{ValidateParams, ValidationIssue, ValidationResult};
pub use view::{
    AccessibilityMetadata, ActionBinding, View, ViewNode, ViewNodeKind, ViewParams, ViewResult,
};
