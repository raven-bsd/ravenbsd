// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Durable asynchronous operations: progress, events, cancellation and reconnect.

use serde_json::Value;

use crate::auth::{Caller, Permission};
use crate::events::EventTopic;
use crate::journal::{JournalRecord, OperationJournal};
use crate::operation::{
    OperationCancelResult, OperationListResult, OperationProgress, OperationState, OperationStatus,
};
use crate::wire::{ErrorCode, ProtocolError};

use super::clock::format_timestamp;
use super::plane::ControlPlane;

impl ControlPlane {
    /// Start a durable asynchronous operation owned by the control plane/module.
    pub fn start_operation(
        &mut self,
        caller: &Caller,
        kind: &str,
        owner: &str,
        cancellable_phases: Vec<String>,
    ) -> Result<OperationStatus, ProtocolError> {
        self.policy
            .allow_any(caller, Permission::ControlOperation)
            .inspect_err(|error| {
                self.audit_error(caller, "operation_start", None, None, None, error);
            })?;
        let now = self.clock.now();
        let id = self.next_token("op");
        let operation = OperationJournal {
            id: id.clone(),
            kind: kind.to_owned(),
            owner: owner.to_owned(),
            principal: caller.principal.clone(),
            agent: caller.agent,
            transaction_id: None,
            state: OperationState::Running,
            phase: "running".to_owned(),
            progress: OperationProgress {
                done: 0,
                total: 0,
                unit: "steps".to_owned(),
                message: Some("running".to_owned()),
            },
            cancellable: true,
            cancellable_phases,
            cancellation_phase: None,
            result: None,
            error: None,
            sequence: 1,
            created_at: now,
            updated_at: now,
        };
        self.persist_operation(operation.clone())?;
        self.emit_event(EventTopic::OperationUpdated, &id, "running");
        self.audit_ok(caller, "operation_start", None, None, None);
        Ok(status_from(&operation))
    }

    /// Report monotonic progress for an operation phase.
    pub fn update_operation(
        &mut self,
        operation_id: &str,
        phase: &str,
        done: u64,
        total: u64,
        unit: &str,
        message: Option<&str>,
    ) -> Result<OperationStatus, ProtocolError> {
        let mut operation = self.operation_or_unavailable(operation_id)?;
        if is_terminal_operation(operation.state) {
            return Err(ProtocolError::new(
                ErrorCode::Conflict,
                format!("operation `{operation_id}` is already terminal"),
            ));
        }
        operation.phase = phase.to_owned();
        operation.state = OperationState::Running;
        operation.progress = OperationProgress {
            done,
            total,
            unit: unit.to_owned(),
            message: message.map(str::to_owned),
        };
        operation.updated_at = self.clock.now();
        operation.sequence = operation.sequence.saturating_add(1);
        self.persist_operation(operation.clone())?;
        self.emit_event(EventTopic::OperationUpdated, operation_id, "running");
        Ok(status_from(&operation))
    }

    /// Complete an operation with its durable result.
    pub fn complete_operation(
        &mut self,
        operation_id: &str,
        result: Value,
    ) -> Result<OperationStatus, ProtocolError> {
        let mut operation = self.operation_or_unavailable(operation_id)?;
        if is_terminal_operation(operation.state) {
            return Err(ProtocolError::new(
                ErrorCode::Conflict,
                format!("operation `{operation_id}` is already terminal"),
            ));
        }
        operation.state = OperationState::Succeeded;
        operation.phase = "done".to_owned();
        operation.progress.done = operation.progress.total.max(operation.progress.done);
        operation.progress.message = Some("done".to_owned());
        operation.result = Some(result);
        operation.updated_at = self.clock.now();
        operation.sequence = operation.sequence.saturating_add(1);
        self.persist_operation(operation.clone())?;
        self.emit_event(EventTopic::OperationUpdated, operation_id, "succeeded");
        Ok(status_from(&operation))
    }

    /// Fail an operation with a typed error.
    pub fn fail_operation(
        &mut self,
        operation_id: &str,
        error: ProtocolError,
    ) -> Result<OperationStatus, ProtocolError> {
        let mut operation = self.operation_or_unavailable(operation_id)?;
        if is_terminal_operation(operation.state) {
            return Err(ProtocolError::new(
                ErrorCode::Conflict,
                format!("operation `{operation_id}` is already terminal"),
            ));
        }
        operation.state = OperationState::Failed;
        operation.phase = "failed".to_owned();
        operation.error = Some(error);
        operation.updated_at = self.clock.now();
        operation.sequence = operation.sequence.saturating_add(1);
        self.persist_operation(operation.clone())?;
        self.emit_event(EventTopic::OperationUpdated, operation_id, "failed");
        Ok(status_from(&operation))
    }

    /// Request cancellation; non-cancellable phases/operations refuse honestly.
    pub fn cancel_operation(
        &mut self,
        caller: &Caller,
        operation_id: &str,
    ) -> Result<OperationCancelResult, ProtocolError> {
        self.policy
            .allow_any(caller, Permission::ControlOperation)
            .inspect_err(|error| {
                self.audit_error(caller, "operation_cancel", None, None, None, error);
            })?;
        let mut operation = match self.operation_or_unavailable(operation_id) {
            Ok(operation) => operation,
            Err(error) => {
                self.audit_error(caller, "operation_cancel", None, None, None, &error);
                return Err(error);
            }
        };
        if is_terminal_operation(operation.state) {
            let error = ProtocolError::new(
                ErrorCode::Conflict,
                format!("operation `{operation_id}` is already terminal"),
            );
            self.audit_error(caller, "operation_cancel", None, None, None, &error);
            return Err(error);
        }
        let phase = operation.phase.clone();
        if !operation.cancellable || !operation.cancellable_phases.contains(&phase) {
            let error = ProtocolError::new(
                ErrorCode::Unsupported,
                format!("cancellation is not accepted in phase `{phase}`"),
            )
            .with_details(serde_json::json!({
                "operation_id": operation_id,
                "phase": phase,
            }));
            self.audit_error(caller, "operation_cancel", None, None, None, &error);
            return Err(error);
        }
        operation.state = OperationState::Cancelled;
        operation.cancellation_phase = Some(phase);
        operation.phase = "cancelled".to_owned();
        operation.progress.message = Some("cancelled".to_owned());
        operation.updated_at = self.clock.now();
        operation.sequence = operation.sequence.saturating_add(1);
        let result = OperationCancelResult {
            operation_id: operation_id.to_owned(),
            state: OperationState::Cancelled,
            cancellation_phase: operation.cancellation_phase.clone(),
        };
        self.persist_operation(operation.clone())?;
        self.emit_event(EventTopic::OperationUpdated, operation_id, "cancelled");
        self.audit_ok(caller, "operation_cancel", None, None, None);
        Ok(result)
    }

    /// Retrieve operation state/result by id (reconnect from any authorised frontend).
    pub fn get_operation(
        &mut self,
        caller: &Caller,
        operation_id: &str,
    ) -> Result<OperationStatus, ProtocolError> {
        self.policy
            .allow_any(caller, Permission::ControlOperation)
            .inspect_err(|error| {
                self.audit_error(caller, "operation_get", None, None, None, error);
            })?;
        let operation = self.operation_or_unavailable(operation_id)?;
        Ok(status_from(&operation))
    }

    /// List operation records, optionally filtered by owner.
    pub fn list_operations(
        &mut self,
        caller: &Caller,
        owner: Option<&str>,
    ) -> Result<OperationListResult, ProtocolError> {
        self.policy
            .allow_any(caller, Permission::ControlOperation)
            .inspect_err(|error| {
                self.audit_error(caller, "operation_list", None, None, None, error);
            })?;
        let operations = self
            .operations
            .values()
            .filter(|operation| owner.is_none_or(|owner| operation.owner == owner))
            .map(status_from)
            .collect();
        Ok(OperationListResult { operations })
    }

    fn persist_operation(&mut self, operation: OperationJournal) -> Result<(), ProtocolError> {
        self.journal
            .put(JournalRecord::Operation(operation.clone()))?;
        self.operations.insert(operation.id.clone(), operation);
        Ok(())
    }

    fn operation_or_unavailable(
        &self,
        operation_id: &str,
    ) -> Result<OperationJournal, ProtocolError> {
        self.operations.get(operation_id).cloned().ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("operation `{operation_id}` is not available"),
            )
        })
    }
}

fn is_terminal_operation(state: OperationState) -> bool {
    matches!(
        state,
        OperationState::Cancelled
            | OperationState::Succeeded
            | OperationState::Failed
            | OperationState::RolledBack
    )
}

fn status_from(operation: &OperationJournal) -> OperationStatus {
    OperationStatus {
        id: operation.id.clone(),
        kind: operation.kind.clone(),
        owner: operation.owner.clone(),
        transaction_id: operation.transaction_id.clone(),
        state: operation.state,
        progress: operation.progress.clone(),
        cancellable: operation.cancellable,
        cancellable_phases: operation.cancellable_phases.clone(),
        result: operation.result.clone(),
        error: operation.error.clone(),
        created: format_timestamp(operation.created_at),
        updated: format_timestamp(operation.updated_at),
    }
}

#[cfg(test)]
#[path = "operations_ut.rs"]
mod tests;
