// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Confirmed commit: confirm/rollback, durable deadlines and watchdog ticking.

use serde_json::json;

use crate::auth::{Caller, Permission};
use crate::events::EventTopic;
use crate::journal::TransactionJournal;
use crate::transaction::{
    RecoveryStatus, RollbackResult, StepStatus, TransactionReport, TransactionState,
    TransactionSummary,
};
use crate::wire::{ErrorCode, ProtocolError};

use super::plane::ControlPlane;

impl ControlPlane {
    /// Confirm an awaiting-confirmation transaction before its deadline.
    pub fn confirm(
        &mut self,
        caller: &Caller,
        transaction_id: &str,
    ) -> Result<TransactionSummary, ProtocolError> {
        let tx = self.transaction_or_unavailable(transaction_id)?;
        let class = tx.classes.first().cloned().unwrap_or_default();
        self.authorize(
            caller,
            "confirm",
            Permission::Confirm,
            Some(&class),
            None,
            tx.session.as_deref(),
        )?;
        if tx.state != TransactionState::AwaitingConfirmation {
            let error = ProtocolError::new(
                ErrorCode::Conflict,
                format!("transaction `{transaction_id}` is not awaiting confirmation"),
            )
            .with_class(&class);
            self.audit_error(
                caller,
                "confirm",
                Some(&class),
                tx.session.as_deref(),
                None,
                &error,
            );
            return Err(error);
        }
        let now = self.clock.now();
        if tx
            .confirmation_deadline
            .is_some_and(|deadline| now >= deadline)
        {
            let _ = self.run_rollback(transaction_id, now);
            let error = ProtocolError::new(
                ErrorCode::Pending,
                "confirmation deadline expired; transaction rolled back",
            )
            .with_class(&class)
            .with_details(json!({"transaction_id": transaction_id}));
            self.audit_error(
                caller,
                "confirm",
                Some(&class),
                tx.session.as_deref(),
                None,
                &error,
            );
            return Err(error);
        }
        let mut updated = tx;
        updated.state = TransactionState::Committed;
        updated.confirmation_deadline = None;
        updated.error = None;
        if let Some(report) = &mut updated.report {
            report.state = TransactionState::Committed;
        }
        let updated = self.save_transaction(updated, now)?;
        self.emit_event(EventTopic::TransactionUpdated, transaction_id, "committed");
        self.audit_transaction(caller, "confirm", &updated, "committed", None);
        Ok(Self::transaction_summary_from(&updated))
    }

    /// Explicitly roll back a committed or awaiting-confirmation transaction with its issued token.
    pub fn rollback(
        &mut self,
        caller: &Caller,
        transaction_id: &str,
        token: &str,
    ) -> Result<RollbackResult, ProtocolError> {
        let tx = self.transaction_or_unavailable(transaction_id)?;
        let class = tx.classes.first().cloned().unwrap_or_default();
        self.authorize(
            caller,
            "rollback",
            Permission::Rollback,
            Some(&class),
            None,
            tx.session.as_deref(),
        )?;
        let valid_token = tx
            .rollback
            .as_ref()
            .is_some_and(|rollback| rollback.available && rollback.token.as_deref() == Some(token));
        if !valid_token {
            let error = ProtocolError::new(ErrorCode::Denied, "invalid rollback token")
                .with_class(&class)
                .with_details(json!({"transaction_id": transaction_id}));
            self.audit_error(
                caller,
                "rollback",
                Some(&class),
                tx.session.as_deref(),
                None,
                &error,
            );
            return Err(error);
        }
        match tx.state {
            TransactionState::RolledBack => {
                return Ok(RollbackResult {
                    id: transaction_id.to_owned(),
                    state: TransactionState::RolledBack,
                });
            }
            TransactionState::AwaitingConfirmation | TransactionState::Committed => {}
            _ => {
                let error = ProtocolError::new(
                    ErrorCode::Unsupported,
                    format!(
                        "transaction `{transaction_id}` cannot be rolled back from `{:?}`",
                        tx.state
                    ),
                )
                .with_class(&class);
                self.audit_error(
                    caller,
                    "rollback",
                    Some(&class),
                    tx.session.as_deref(),
                    None,
                    &error,
                );
                return Err(error);
            }
        }
        let now = self.clock.now();
        let state = self.run_rollback(transaction_id, now)?;
        self.audit_transaction(caller, "rollback", &tx, "rolled_back", None);
        Ok(RollbackResult {
            id: transaction_id.to_owned(),
            state,
        })
    }

    /// Durable watchdog tick: roll back awaiting-confirmation transactions whose deadline elapsed.
    pub fn tick(&mut self) -> Result<Vec<String>, ProtocolError> {
        let now = self.clock.now();
        let expired: Vec<String> = self
            .transactions
            .values()
            .filter(|tx| {
                tx.state == TransactionState::AwaitingConfirmation
                    && tx
                        .confirmation_deadline
                        .is_some_and(|deadline| deadline <= now)
            })
            .map(|tx| tx.id.clone())
            .collect();
        let mut handled = Vec::new();
        for id in expired {
            let _ = self.run_rollback(&id, now);
            handled.push(id);
        }
        Ok(handled)
    }

    pub(super) fn expire_transaction(
        &mut self,
        transaction_id: &str,
        now: u64,
    ) -> Result<TransactionState, ProtocolError> {
        let tx = self.transaction_or_unavailable(transaction_id)?;
        if tx.state != TransactionState::AwaitingConfirmation {
            return Ok(tx.state);
        }
        self.run_rollback(transaction_id, now)
    }

    fn run_rollback(
        &mut self,
        transaction_id: &str,
        now: u64,
    ) -> Result<TransactionState, ProtocolError> {
        let mut tx = self.transaction_or_unavailable(transaction_id)?;
        let class = tx.classes.first().cloned().unwrap_or_default();
        tx.state = TransactionState::Compensating;
        tx = self.save_transaction(tx, now)?;
        let module_ids: Vec<String> = tx.module_ids.iter().rev().cloned().collect();
        let mut failed = None;
        for module_id in module_ids {
            let class_for_module = self
                .registry
                .manifest(&module_id)
                .and_then(|manifest| manifest.class.clone())
                .or_else(|| tx.classes.first().cloned())
                .unwrap_or_else(|| class.clone());
            let Some(prepared) = tx.prepared.get(&module_id).cloned() else {
                failed = Some(format!("missing prepared token for `{module_id}`"));
                continue;
            };
            if let Err(error) = self.registry.ensure_class_active(&class_for_module) {
                failed = Some(format!("module activation failed: {}", error.message));
                continue;
            }
            if let Err(error) = self.registry.compensate_class(&class_for_module, &prepared) {
                failed = Some(format!("compensation failed: {}", error.message));
            }
        }
        if let Some(reason) = failed {
            tx.state = TransactionState::RecoveryRequired;
            tx.recovery_marker = true;
            tx.error = Some(ProtocolError::new(
                ErrorCode::Recovery,
                format!("rollback failed: {reason}"),
            ));
            tx.report = Some(TransactionReport {
                applied: false,
                state: TransactionState::RecoveryRequired,
                revision: None,
                steps: super::transaction::step_reports(&tx),
                rollback: None,
                recovery: Some(RecoveryStatus {
                    required: true,
                    message: Some(reason),
                }),
            });
            let tx_id = tx.id.clone();
            let _ = self.save_transaction(tx, now);
            self.emit_event(EventTopic::TransactionUpdated, &tx_id, "recovery_required");
            return Err(ProtocolError::new(
                ErrorCode::Recovery,
                format!("rollback of `{tx_id}` requires recovery"),
            )
            .with_class(&class)
            .with_details(json!({"transaction_id": tx_id, "state": "recovery_required"})));
        }
        for status in &mut tx.step_statuses {
            *status = StepStatus::Compensated;
        }
        tx.state = TransactionState::RolledBack;
        tx.confirmation_deadline = None;
        tx.error = None;
        tx.recovery_marker = false;
        tx.report = Some(TransactionReport {
            applied: false,
            state: TransactionState::RolledBack,
            revision: None,
            steps: super::transaction::step_reports(&tx),
            rollback: None,
            recovery: None,
        });
        let tx_id = tx.id.clone();
        let _ = self.save_transaction(tx, now);
        self.emit_event(EventTopic::TransactionUpdated, &tx_id, "rolled_back");
        Ok(TransactionState::RolledBack)
    }

    fn transaction_or_unavailable(&self, id: &str) -> Result<TransactionJournal, ProtocolError> {
        self.transactions.get(id).cloned().ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("transaction `{id}` is not available"),
            )
        })
    }
}

#[cfg(test)]
#[path = "confirmed_ut.rs"]
mod tests;
