// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Startup recovery for non-terminal journaled transactions and operations.

use crate::events::EventTopic;
use crate::journal::JournalRecord;
use crate::operation::OperationState;
use crate::transaction::{RecoveryStatus, StepStatus, TransactionReport, TransactionState};
use crate::wire::{ErrorCode, ProtocolError};

use super::plane::ControlPlane;

impl ControlPlane {
    /// Scan the journal and recover non-terminal transactions/operations.
    pub fn recover(&mut self) -> Result<(), ProtocolError> {
        let now = self.clock.now();
        let interrupted_operations: Vec<String> = self
            .operations
            .values()
            .filter(|operation| {
                matches!(
                    operation.state,
                    OperationState::Queued
                        | OperationState::Running
                        | OperationState::WaitingConfirmation
                        | OperationState::Cancelling
                )
            })
            .map(|operation| operation.id.clone())
            .collect();
        for id in interrupted_operations {
            let Some(mut operation) = self.operations.get(&id).cloned() else {
                continue;
            };
            operation.state = OperationState::RecoveryRequired;
            operation.phase = format!("recovery_required:{}", operation.phase);
            operation.error = Some(ProtocolError::new(
                ErrorCode::Recovery,
                "operation was interrupted before completion",
            ));
            operation.updated_at = now;
            operation.sequence = operation.sequence.saturating_add(1);
            self.journal
                .put(JournalRecord::Operation(operation.clone()))?;
            self.operations.insert(id.clone(), operation);
            self.emit_event(EventTopic::OperationUpdated, &id, "recovery_required");
        }

        let transaction_ids: Vec<String> = self.transactions.keys().cloned().collect();
        for id in transaction_ids {
            let Some(tx) = self.transactions.get(&id).cloned() else {
                continue;
            };
            match tx.state {
                TransactionState::AwaitingConfirmation => {
                    let deadline = tx.confirmation_deadline;
                    if deadline.is_some_and(|deadline| deadline <= now) {
                        let _ = self.expire_transaction(&id, now);
                    } else {
                        let class = tx.classes.first().cloned().unwrap_or_default();
                        let has_rollback = tx
                            .rollback
                            .as_ref()
                            .is_some_and(|rollback| rollback.available && rollback.token.is_some());
                        let prepared_present = !tx.prepared.is_empty();
                        if !has_rollback
                            || !prepared_present
                            || self.registry.ensure_class_active(&class).is_err()
                        {
                            self.mark_recovery_required(
                                tx,
                                now,
                                "pending confirmed commit cannot be recovered".to_owned(),
                            )?;
                        }
                    }
                }
                TransactionState::Created
                | TransactionState::Validating
                | TransactionState::Preparing
                | TransactionState::Prepared
                | TransactionState::Applying
                | TransactionState::Compensating => {
                    self.recover_interrupted_transaction(tx, now)?;
                }
                TransactionState::Committed
                | TransactionState::RolledBack
                | TransactionState::RecoveryRequired
                | TransactionState::Failed
                | TransactionState::TerminalFailed => {}
            }
        }
        Ok(())
    }

    fn recover_interrupted_transaction(
        &mut self,
        tx: crate::journal::TransactionJournal,
        now: u64,
    ) -> Result<(), ProtocolError> {
        let class = tx.classes.first().cloned().unwrap_or_default();
        let mut failed = None;
        for module_id in tx.module_ids.iter().rev() {
            let class_for_module = self
                .registry
                .manifest(module_id)
                .and_then(|manifest| manifest.class.clone())
                .or_else(|| tx.classes.first().cloned())
                .unwrap_or_else(|| class.clone());
            let Some(prepared) = tx.prepared.get(module_id).cloned() else {
                failed = Some(format!("missing prepared token for `{module_id}`"));
                continue;
            };
            if let Err(error) = self.registry.ensure_class_active(&class_for_module) {
                failed = Some(format!(
                    "module unavailable during recovery: {}",
                    error.message
                ));
                continue;
            }
            if let Err(error) = self.registry.compensate_class(&class_for_module, &prepared) {
                failed = Some(format!(
                    "compensation failed during recovery: {}",
                    error.message
                ));
            }
        }
        if let Some(reason) = failed {
            self.mark_recovery_required(tx, now, reason)
        } else {
            let mut tx = tx;
            for status in &mut tx.step_statuses {
                *status = StepStatus::Compensated;
            }
            tx.state = TransactionState::RolledBack;
            tx.recovery_marker = false;
            tx.error = None;
            tx.report = Some(TransactionReport {
                applied: false,
                state: TransactionState::RolledBack,
                revision: None,
                steps: super::transaction::step_reports(&tx),
                rollback: None,
                recovery: Some(RecoveryStatus {
                    required: false,
                    message: Some("interrupted transaction compensated during recovery".to_owned()),
                }),
            });
            let id = tx.id.clone();
            let _ = self.save_transaction(tx, now)?;
            self.emit_event(EventTopic::TransactionUpdated, &id, "rolled_back");
            Ok(())
        }
    }

    fn mark_recovery_required(
        &mut self,
        mut tx: crate::journal::TransactionJournal,
        now: u64,
        reason: String,
    ) -> Result<(), ProtocolError> {
        tx.state = TransactionState::RecoveryRequired;
        tx.recovery_marker = true;
        tx.error = Some(ProtocolError::new(ErrorCode::Recovery, reason.clone()));
        tx.report = Some(TransactionReport {
            applied: false,
            state: TransactionState::RecoveryRequired,
            revision: None,
            steps: super::transaction::step_reports(&tx),
            rollback: tx.rollback.clone(),
            recovery: Some(RecoveryStatus {
                required: true,
                message: Some(reason),
            }),
        });
        let id = tx.id.clone();
        let _ = self.save_transaction(tx, now)?;
        self.emit_event(EventTopic::TransactionUpdated, &id, "recovery_required");
        Ok(())
    }
}
