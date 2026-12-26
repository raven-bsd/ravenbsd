// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Transaction execution: planning, write-ahead journal, apply, compensation and coordination.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use crate::auth::{AuditRecord, Caller, Permission};
use crate::events::EventTopic;
use crate::journal::{JournalRecord, TransactionJournal};
use crate::session::ApplyResult;
use crate::transaction::{
    RecoveryStatus, RollbackInfo, StepStatus, TransactionListResult, TransactionReport,
    TransactionSemantics, TransactionState, TransactionStep, TransactionSummary,
};
use crate::wire::{ErrorCode, ProtocolError};

use super::clock::format_timestamp;
use super::plane::{ControlPlane, plan_hash};

struct Participant {
    class: String,
    module_id: String,
    draft: Value,
    steps: Vec<crate::session::PlanStep>,
    base_revision: String,
    confirmation_seconds: Option<u64>,
}

impl ControlPlane {
    /// Apply a one-use plan, journal every phase and optionally enter confirmed commit.
    pub fn apply(
        &mut self,
        caller: &Caller,
        session_id: &str,
        plan_id: &str,
        base_revision: &str,
        draft_revision: &str,
        _approval: Option<Value>,
    ) -> Result<ApplyResult, ProtocolError> {
        let session = self.session(session_id)?.clone();
        self.authorize(
            caller,
            "apply",
            Permission::Apply,
            Some(&session.class),
            None,
            Some(session_id),
        )?;
        let result =
            self.execute_plan_apply(caller, &session, plan_id, base_revision, draft_revision);
        match &result {
            Ok(_) => {}
            Err(error) => {
                self.audit_error(
                    caller,
                    "apply",
                    Some(&session.class),
                    Some(session_id),
                    None,
                    error,
                );
            }
        }
        result
    }

    fn execute_plan_apply(
        &mut self,
        caller: &Caller,
        session: &super::plane::SessionState,
        plan_id: &str,
        base_revision: &str,
        draft_revision: &str,
    ) -> Result<ApplyResult, ProtocolError> {
        let plan = self.plans.get(plan_id).cloned().ok_or_else(|| {
            ProtocolError::new(ErrorCode::Usage, format!("unknown plan `{plan_id}`"))
                .with_class(&session.class)
                .with_session(&session.id)
        })?;
        if plan.session_id != session.id {
            return Err(ProtocolError::new(
                ErrorCode::Stale,
                "plan does not belong to this session",
            )
            .with_class(&session.class)
            .with_session(&session.id));
        }
        if plan.consumed {
            return Err(ProtocolError::new(
                ErrorCode::PlanConsumed,
                "plan has already been consumed",
            )
            .with_class(&session.class)
            .with_session(&session.id)
            .with_details(json!({"plan_id": plan_id})));
        }
        if plan.base_revision != base_revision
            || plan.draft_revision != draft_revision
            || session.base_revision != base_revision
            || session.draft_revision != draft_revision
        {
            return Err(ProtocolError::new(
                ErrorCode::Stale,
                "plan revision binding does not match",
            )
            .with_class(&session.class)
            .with_session(&session.id)
            .with_details(json!({
                "expected_base": plan.base_revision,
                "expected_draft": plan.draft_revision,
                "current_base": base_revision,
                "current_draft": draft_revision,
            })));
        }
        let now = self.clock.now();
        if plan.expires_at < now {
            return Err(ProtocolError::new(ErrorCode::Stale, "plan has expired")
                .with_class(&session.class)
                .with_session(&session.id)
                .with_details(json!({"expires": plan.result.expires})));
        }
        let current = self.registry.probe_class(&session.class)?;
        if current.revision != session.base_revision {
            return Err(
                ProtocolError::new(ErrorCode::Stale, "class revision changed")
                    .with_class(&session.class)
                    .with_session(&session.id)
                    .with_details(json!({
                        "expected": session.base_revision,
                        "current": current.revision,
                    })),
            );
        }

        let confirmation_seconds =
            self.confirmation_window(&session.class, plan.confirmation.as_ref())?;
        if let Some(slot) = self.plans.get_mut(plan_id) {
            slot.consumed = true;
        }

        let transaction_id = self.next_token("t");
        let step_statuses = vec![StepStatus::Pending; plan.steps.len()];
        let mut tx = TransactionJournal {
            id: transaction_id.clone(),
            state: TransactionState::Validating,
            classes: vec![session.class.clone()],
            module_ids: vec![session.module_id.clone()],
            principal: caller.principal.clone(),
            agent: caller.agent,
            session: Some(session.id.clone()),
            base_revisions: BTreeMap::from([(
                session.class.clone(),
                session.base_revision.clone(),
            )]),
            draft_revision: Some(session.draft_revision.clone()),
            plan_id: Some(plan_id.to_owned()),
            plan_hash: plan_hash(&plan.result),
            steps: plan.steps.clone(),
            step_statuses,
            semantics: plan.semantics,
            confirmation_deadline: None,
            confirmation_seconds,
            prepared: BTreeMap::new(),
            rollback: None,
            new_revision: None,
            report: None,
            error: None,
            recovery_marker: false,
            created_at: now,
            updated_at: now,
        };
        // `prepare_class` only snapshots state; no durable record is needed until the
        // prepared snapshot exists. Persist one applying record before mutation and one
        // terminal record afterwards so recovery remains crash-safe without rewriting the
        // transaction journal through every intermediate state.
        let prepared =
            match self
                .registry
                .prepare_class(&session.class, &session.draft, &plan.steps)
            {
                Ok(prepared) => prepared,
                Err(error) => {
                    tx.state = TransactionState::Failed;
                    tx.error = Some(error.clone());
                    tx.report = Some(TransactionReport {
                        applied: false,
                        state: TransactionState::Failed,
                        revision: None,
                        steps: step_reports(&tx),
                        rollback: None,
                        recovery: None,
                    });
                    let _ = self.save_transaction(tx.clone(), now);
                    self.emit_event(EventTopic::TransactionUpdated, &transaction_id, "failed");
                    return Err(apply_failure(
                        &session.class,
                        &session.id,
                        &transaction_id,
                        "failed",
                        ErrorCode::Apply,
                        format!("prepare failed: {}", error.message),
                    ));
                }
            };
        tx.prepared
            .insert(session.module_id.clone(), prepared.clone());
        tx.state = TransactionState::Applying;
        tx = self.save_transaction(tx, now)?;
        let applied =
            self.registry
                .apply_class(&session.class, &session.draft, &plan.steps, &prepared);
        match applied {
            Ok(module_applied) if module_applied.applied => {}
            Ok(module_applied) => {
                tx.state = TransactionState::Failed;
                tx.error = Some(ProtocolError::new(
                    ErrorCode::Apply,
                    module_applied
                        .message
                        .unwrap_or_else(|| "module did not apply".to_owned()),
                ));
                tx.report = Some(TransactionReport {
                    applied: false,
                    state: TransactionState::Failed,
                    revision: None,
                    steps: step_reports(&tx),
                    rollback: None,
                    recovery: None,
                });
                let _ = self.save_transaction(tx, now);
                self.emit_event(EventTopic::TransactionUpdated, &transaction_id, "failed");
                return Err(apply_failure(
                    &session.class,
                    &session.id,
                    &transaction_id,
                    "failed",
                    ErrorCode::Apply,
                    "module did not apply".to_owned(),
                ));
            }
            Err(error) => {
                return self.compensate_failed_apply(
                    caller,
                    &session.class,
                    &session.id,
                    tx,
                    now,
                    error,
                );
            }
        }

        for status in &mut tx.step_statuses {
            *status = StepStatus::Applied;
        }
        let new_probe = match self.registry.probe_class(&session.class) {
            Ok(probe) => probe,
            Err(error) => {
                tx.state = TransactionState::RecoveryRequired;
                tx.recovery_marker = true;
                tx.error = Some(error.clone());
                tx.report = Some(TransactionReport {
                    applied: true,
                    state: TransactionState::RecoveryRequired,
                    revision: None,
                    steps: step_reports(&tx),
                    rollback: None,
                    recovery: Some(RecoveryStatus {
                        required: true,
                        message: Some("post-apply verification failed".to_owned()),
                    }),
                });
                let _ = self.save_transaction(tx, now);
                self.emit_event(
                    EventTopic::TransactionUpdated,
                    &transaction_id,
                    "recovery_required",
                );
                return Err(apply_failure(
                    &session.class,
                    &session.id,
                    &transaction_id,
                    "recovery_required",
                    ErrorCode::Recovery,
                    error.message,
                ));
            }
        };
        let new_revision = new_probe.revision.clone();
        tx.new_revision = Some(new_revision.clone());
        let rollback = rollback_info(&tx);
        tx.rollback = rollback.clone();

        if let Some(seconds) = confirmation_seconds {
            let deadline = now.saturating_add(seconds);
            tx.confirmation_deadline = Some(deadline);
            tx.state = TransactionState::AwaitingConfirmation;
            tx.report = Some(TransactionReport {
                applied: true,
                state: TransactionState::AwaitingConfirmation,
                revision: Some(new_revision.clone()),
                steps: step_reports(&tx),
                rollback: rollback.clone(),
                recovery: None,
            });
            let tx = self.save_transaction(tx, now)?;
            self.update_session_after_apply(&session.id, new_probe);
            self.emit_event(
                EventTopic::TransactionUpdated,
                &transaction_id,
                "awaiting_confirmation",
            );
            self.audit_transaction(caller, "apply", &tx, "awaiting_confirmation", None);
            Ok(ApplyResult {
                transaction_id,
                state: TransactionState::AwaitingConfirmation,
                deadline: Some(format_timestamp(deadline)),
                rollback,
                summary: Some("awaiting confirmation".to_owned()),
            })
        } else {
            tx.state = TransactionState::Committed;
            tx.report = Some(TransactionReport {
                applied: true,
                state: TransactionState::Committed,
                revision: Some(new_revision),
                steps: step_reports(&tx),
                rollback: rollback.clone(),
                recovery: None,
            });
            let tx = self.save_transaction(tx, now)?;
            self.update_session_after_apply(&session.id, new_probe);
            self.emit_event(EventTopic::TransactionUpdated, &transaction_id, "committed");
            self.audit_transaction(caller, "apply", &tx, "committed", None);
            Ok(ApplyResult {
                transaction_id,
                state: TransactionState::Committed,
                deadline: None,
                rollback,
                summary: Some("committed".to_owned()),
            })
        }
    }

    pub(super) fn compensate_failed_apply(
        &mut self,
        caller: &Caller,
        class: &str,
        session_id: &str,
        mut tx: TransactionJournal,
        now: u64,
        original_error: ProtocolError,
    ) -> Result<ApplyResult, ProtocolError> {
        tx.state = TransactionState::Compensating;
        tx = self.save_transaction(tx, now)?;
        let prepared = tx
            .prepared
            .get(&tx.module_ids[0])
            .cloned()
            .unwrap_or(Value::Null);
        let compensation = self.registry.compensate_class(class, &prepared);
        match compensation {
            Ok(()) => {
                for status in &mut tx.step_statuses {
                    *status = StepStatus::Compensated;
                }
                tx.state = TransactionState::RolledBack;
                let original_message = original_error.message.clone();
                tx.error = Some(original_error);
                tx.report = Some(TransactionReport {
                    applied: false,
                    state: TransactionState::RolledBack,
                    revision: None,
                    steps: step_reports(&tx),
                    rollback: None,
                    recovery: Some(RecoveryStatus {
                        required: false,
                        message: Some("applied failure compensated".to_owned()),
                    }),
                });
                let tx_id = tx.id.clone();
                let tx = self.save_transaction(tx, now)?;
                self.emit_event(EventTopic::TransactionUpdated, &tx_id, "rolled_back");
                self.audit_transaction(caller, "apply", &tx, "partial", tx.error.as_ref());
                Err(apply_failure(
                    class,
                    session_id,
                    &tx_id,
                    "rolled_back",
                    ErrorCode::Partial,
                    format!("{original_message}; compensation completed"),
                ))
            }
            Err(compensation_error) => {
                tx.state = TransactionState::RecoveryRequired;
                tx.recovery_marker = true;
                tx.error = Some(ProtocolError::new(
                    ErrorCode::Recovery,
                    format!(
                        "compensation failed: {}; original apply error: {}",
                        compensation_error.message, original_error.message
                    ),
                ));
                tx.report = Some(TransactionReport {
                    applied: false,
                    state: TransactionState::RecoveryRequired,
                    revision: None,
                    steps: step_reports(&tx),
                    rollback: None,
                    recovery: Some(RecoveryStatus {
                        required: true,
                        message: Some(tx.error.as_ref().expect("error").message.clone()),
                    }),
                });
                let tx_id = tx.id.clone();
                let tx = self.save_transaction(tx, now)?;
                let _ = tx;
                self.emit_event(EventTopic::TransactionUpdated, &tx_id, "recovery_required");
                Err(apply_failure(
                    class,
                    session_id,
                    &tx_id,
                    "recovery_required",
                    ErrorCode::Recovery,
                    "compensation failed; recovery required".to_owned(),
                ))
            }
        }
    }

    fn confirmation_window(
        &self,
        class: &str,
        confirmation: Option<&crate::session::PlanConfirmation>,
    ) -> Result<Option<u64>, ProtocolError> {
        let Some(confirmation) = confirmation else {
            return Ok(None);
        };
        if !confirmation.required {
            return Ok(None);
        }
        let descriptor = self.registry.active_descriptor_for_class(class)?;
        let supported: Vec<_> = descriptor
            .capabilities
            .iter()
            .filter_map(|capability| capability.confirmed_commit.as_ref())
            .filter(|confirmed| confirmed.supported)
            .collect();
        let Some(first) = supported.first() else {
            return Err(ProtocolError::new(
                ErrorCode::Unsupported,
                format!("class `{class}` has no backend verified rollback for confirmed commit"),
            )
            .with_class(class));
        };
        let mut min = first.min_seconds;
        let mut max = first.max_seconds;
        for confirmed in &supported {
            min = min.max(confirmed.min_seconds);
            max = max.min(confirmed.max_seconds);
        }
        if let Some(value) = confirmation.min_seconds {
            min = min.max(value);
        }
        if let Some(value) = confirmation.max_seconds {
            max = max.min(value);
        }
        if min > max {
            return Err(ProtocolError::new(
                ErrorCode::Usage,
                "confirmed-commit deadline bounds are inconsistent",
            ));
        }
        let seconds = self.config.confirmed_commit_seconds;
        if seconds < min || seconds > max {
            return Err(ProtocolError::new(
                ErrorCode::Usage,
                format!("configured confirmed-commit deadline {seconds}s is outside {min}..{max}s"),
            ));
        }
        Ok(Some(seconds))
    }

    pub(super) fn update_session_after_apply(
        &mut self,
        session_id: &str,
        probe: crate::session::ProbeResult,
    ) {
        let draft_revision = self.next_token("draft-opaque");
        if let Some(session) = self.sessions.get_mut(session_id) {
            session.base_revision = probe.revision.clone();
            session.base_probe = probe.clone();
            session.draft = probe.persistent;
            session.draft_revision = draft_revision;
        }
    }

    pub(super) fn save_transaction(
        &mut self,
        mut transaction: TransactionJournal,
        now: u64,
    ) -> Result<TransactionJournal, ProtocolError> {
        transaction.updated_at = now;
        self.journal
            .put(JournalRecord::Transaction(transaction.clone()))?;
        self.transactions
            .insert(transaction.id.clone(), transaction.clone());
        Ok(transaction)
    }

    pub(super) fn audit_transaction(
        &mut self,
        caller: &Caller,
        action: &str,
        tx: &TransactionJournal,
        outcome: &str,
        error: Option<&ProtocolError>,
    ) {
        let mut record = AuditRecord::new(&caller.principal, caller.agent, action);
        record.class = tx.classes.first().cloned();
        record.session = tx.session.clone();
        record.transaction_id = Some(tx.id.clone());
        record.outcome = outcome.to_owned();
        record.error_code = error.map(|error| error.code);
        self.audit.record(record);
    }

    pub(super) fn transaction_summary_from(tx: &TransactionJournal) -> TransactionSummary {
        TransactionSummary {
            transaction_id: tx.id.clone(),
            state: tx.state,
            classes: tx.classes.clone(),
            principal: tx.principal.clone(),
            session: tx.session.clone(),
            base_revision: tx.base_revisions.values().next().cloned(),
            new_revision: tx.new_revision.clone().or_else(|| {
                tx.report
                    .as_ref()
                    .and_then(|report| report.revision.clone())
            }),
            steps: step_reports(tx),
            semantics: tx.semantics,
            confirmation_deadline: tx.confirmation_deadline.map(format_timestamp),
            result: tx.report.clone(),
            rollback: tx.rollback.clone(),
            recovery: if tx.recovery_marker || tx.state == TransactionState::RecoveryRequired {
                Some(RecoveryStatus {
                    required: true,
                    message: tx.error.as_ref().map(|error| error.message.clone()),
                })
            } else {
                tx.report
                    .as_ref()
                    .and_then(|report| report.recovery.clone())
            },
        }
    }

    /// Get a transaction journal summary.
    pub fn transaction_get(
        &mut self,
        caller: &Caller,
        transaction_id: &str,
    ) -> Result<TransactionSummary, ProtocolError> {
        let tx = self
            .transactions
            .get(transaction_id)
            .cloned()
            .ok_or_else(|| {
                ProtocolError::new(
                    ErrorCode::Unavailable,
                    format!("transaction `{transaction_id}` is not available"),
                )
            })?;
        let class = tx.classes.first().cloned().unwrap_or_default();
        self.authorize(
            caller,
            "transaction_get",
            Permission::Observe,
            Some(&class),
            None,
            tx.session.as_deref(),
        )?;
        self.audit_ok(
            caller,
            "transaction_get",
            Some(&class),
            tx.session.as_deref(),
            None,
        );
        Ok(Self::transaction_summary_from(&tx))
    }

    /// List bounded transaction summaries.
    pub fn transaction_list(
        &mut self,
        caller: &Caller,
        filter: Option<&Value>,
    ) -> Result<TransactionListResult, ProtocolError> {
        self.policy
            .allow_any(caller, Permission::Observe)
            .inspect_err(|error| {
                self.audit_error(caller, "transaction_list", None, None, None, error);
            })?;
        let state_filter = filter
            .and_then(|filter| filter.get("state"))
            .and_then(Value::as_str);
        let transactions = self
            .transactions
            .values()
            .filter(|tx| state_filter.is_none_or(|wanted| state_name(tx.state) == wanted))
            .map(Self::transaction_summary_from)
            .collect();
        self.audit_ok(caller, "transaction_list", None, None, None);
        Ok(TransactionListResult { transactions })
    }

    /// Coordinate a multi-class transaction from several sessions (local coordination).
    pub fn apply_coordinated(
        &mut self,
        caller: &Caller,
        session_ids: &[String],
    ) -> Result<ApplyResult, ProtocolError> {
        if session_ids.is_empty() {
            return Err(ProtocolError::new(
                ErrorCode::Usage,
                "coordinated apply requires at least one session",
            ));
        }
        let mut participants = Vec::new();
        for session_id in session_ids {
            let session = self.session(session_id)?.clone();
            self.authorize(
                caller,
                "apply",
                Permission::Apply,
                Some(&session.class),
                None,
                Some(session_id),
            )?;
            let probe = self.registry.probe_class(&session.class)?;
            if probe.revision != session.base_revision {
                return Err(
                    ProtocolError::new(ErrorCode::Stale, "class revision changed")
                        .with_class(&session.class)
                        .with_session(session_id)
                        .with_details(json!({
                            "expected": session.base_revision,
                            "current": probe.revision,
                        })),
                );
            }
            let proposal = self
                .registry
                .plan_class(&session.class, &probe, &session.draft)?;
            let confirmation_seconds =
                self.confirmation_window(&session.class, proposal.confirmation.as_ref())?;
            participants.push(Participant {
                class: session.class,
                module_id: session.module_id,
                draft: session.draft,
                steps: proposal.steps,
                base_revision: session.base_revision,
                confirmation_seconds,
            });
        }
        self.execute_coordinated(caller, participants, session_ids)
    }

    fn execute_coordinated(
        &mut self,
        caller: &Caller,
        participants: Vec<Participant>,
        session_ids: &[String],
    ) -> Result<ApplyResult, ProtocolError> {
        let now = self.clock.now();
        let ordered = self.order_participants(&participants)?;
        let confirmation_seconds = participants
            .iter()
            .filter_map(|participant| participant.confirmation_seconds)
            .max();
        let mut steps = Vec::new();
        let mut classes = Vec::new();
        let mut module_ids = Vec::new();
        let mut base_revisions = BTreeMap::new();
        let mut semantics = TransactionSemantics::Atomic;
        for index in &ordered {
            let participant = &participants[*index];
            classes.push(participant.class.clone());
            module_ids.push(participant.module_id.clone());
            base_revisions.insert(participant.class.clone(), participant.base_revision.clone());
            for step in &participant.steps {
                let mut step = step.clone();
                if step.owner.is_empty() {
                    step.owner = participant.class.clone();
                }
                steps.push(step);
            }
            for step in &participant.steps {
                semantics = semantics.weakest(step.semantics);
            }
        }
        let mut tx = TransactionJournal {
            id: self.next_token("t"),
            state: TransactionState::Validating,
            classes: classes.clone(),
            module_ids: module_ids.clone(),
            principal: caller.principal.clone(),
            agent: caller.agent,
            session: Some(session_ids.join(",")),
            base_revisions,
            draft_revision: None,
            plan_id: None,
            plan_hash: plan_hash(&crate::session::PlanResult {
                plan_id: String::new(),
                base_revision: String::new(),
                draft_revision: String::new(),
                diff: Vec::new(),
                steps: steps.clone(),
                targets: Vec::new(),
                warnings: Vec::new(),
                semantics,
                confirmation: None,
                expires: String::new(),
            }),
            steps: steps.clone(),
            step_statuses: vec![StepStatus::Pending; steps.len()],
            semantics,
            confirmation_deadline: None,
            confirmation_seconds,
            prepared: BTreeMap::new(),
            rollback: None,
            new_revision: None,
            report: None,
            error: None,
            recovery_marker: false,
            created_at: now,
            updated_at: now,
        };
        tx = self.save_transaction(tx, now)?;
        tx.state = TransactionState::Preparing;
        tx = self.save_transaction(tx, now)?;
        for index in &ordered {
            let participant = &participants[*index];
            match self.registry.prepare_class(
                &participant.class,
                &participant.draft,
                &participant.steps,
            ) {
                Ok(prepared) => {
                    tx.prepared.insert(participant.module_id.clone(), prepared);
                }
                Err(error) => {
                    let tx_id = tx.id.clone();
                    tx.state = TransactionState::Failed;
                    tx.error = Some(error.clone());
                    let _ = self.save_transaction(tx, now);
                    return Err(apply_failure(
                        &participant.class,
                        &session_ids.join(","),
                        &tx_id,
                        "failed",
                        ErrorCode::Apply,
                        format!("prepare failed: {}", error.message),
                    ));
                }
            }
        }
        tx.state = TransactionState::Prepared;
        tx = self.save_transaction(tx, now)?;
        tx.state = TransactionState::Applying;
        tx = self.save_transaction(tx, now)?;
        let mut applied = Vec::new();
        let mut failure = None;
        for (step_index, index) in ordered.iter().enumerate() {
            let participant = &participants[*index];
            let prepared = tx
                .prepared
                .get(&participant.module_id)
                .cloned()
                .unwrap_or(Value::Null);
            match self.registry.apply_class(
                &participant.class,
                &participant.draft,
                &participant.steps,
                &prepared,
            ) {
                Ok(result) if result.applied => {
                    applied.push(step_index);
                    mark_steps_applied(&mut tx.step_statuses, &participants, &ordered, step_index);
                }
                Ok(result) => {
                    failure = Some(ProtocolError::new(
                        ErrorCode::Apply,
                        result
                            .message
                            .unwrap_or_else(|| "module did not apply".to_owned()),
                    ));
                    break;
                }
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            }
        }
        if let Some(error) = failure {
            tx.state = TransactionState::Compensating;
            tx = self.save_transaction(tx, now)?;
            let mut compensation_failed = false;
            for index in ordered.iter().rev() {
                let participant = &participants[*index];
                if let Some(prepared) = tx.prepared.get(&participant.module_id).cloned()
                    && self
                        .registry
                        .compensate_class(&participant.class, &prepared)
                        .is_err()
                {
                    compensation_failed = true;
                }
            }
            if compensation_failed {
                tx.state = TransactionState::RecoveryRequired;
                tx.recovery_marker = true;
                tx.error = Some(ProtocolError::new(
                    ErrorCode::Recovery,
                    "cross-module compensation failed",
                ));
                tx.report = Some(TransactionReport {
                    applied: false,
                    state: TransactionState::RecoveryRequired,
                    revision: None,
                    steps: step_reports(&tx),
                    rollback: None,
                    recovery: Some(RecoveryStatus {
                        required: true,
                        message: Some(error.message.clone()),
                    }),
                });
                let tx_id = tx.id.clone();
                let _ = self.save_transaction(tx, now);
                self.emit_event(EventTopic::TransactionUpdated, &tx_id, "recovery_required");
                return Err(apply_failure(
                    &classes[0],
                    &session_ids.join(","),
                    &tx_id,
                    "recovery_required",
                    ErrorCode::Recovery,
                    "cross-module compensation failed".to_owned(),
                ));
            }
            tx.state = TransactionState::RolledBack;
            tx.error = Some(error);
            tx.report = Some(TransactionReport {
                applied: false,
                state: TransactionState::RolledBack,
                revision: None,
                steps: step_reports(&tx),
                rollback: None,
                recovery: None,
            });
            let tx_id = tx.id.clone();
            let _ = self.save_transaction(tx, now);
            self.emit_event(EventTopic::TransactionUpdated, &tx_id, "rolled_back");
            return Err(apply_failure(
                &classes[0],
                &session_ids.join(","),
                &tx_id,
                "rolled_back",
                ErrorCode::Partial,
                "coordinated apply partially failed and was compensated".to_owned(),
            ));
        }
        for status in &mut tx.step_statuses {
            *status = StepStatus::Applied;
        }
        let mut revisions = Vec::new();
        for index in &ordered {
            let participant = &participants[*index];
            if let Ok(probe) = self.registry.probe_class(&participant.class) {
                revisions.push(probe.revision);
            }
        }
        let revision = revisions.first().cloned();
        tx.new_revision = revision.clone();
        tx.rollback = rollback_info(&tx);
        let rollback = tx.rollback.clone();
        if let Some(seconds) = confirmation_seconds {
            let deadline = now.saturating_add(seconds);
            tx.confirmation_deadline = Some(deadline);
            tx.state = TransactionState::AwaitingConfirmation;
            tx.report = Some(TransactionReport {
                applied: true,
                state: TransactionState::AwaitingConfirmation,
                revision: revision.clone(),
                steps: step_reports(&tx),
                rollback: rollback.clone(),
                recovery: None,
            });
            let tx_id = tx.id.clone();
            let tx = self.save_transaction(tx, now)?;
            for (session_id, participant) in session_ids.iter().zip(participants.iter()) {
                if let Ok(probe) = self.registry.probe_class(&participant.class) {
                    self.update_session_after_apply(session_id, probe);
                }
            }
            self.emit_event(
                EventTopic::TransactionUpdated,
                &tx_id,
                "awaiting_confirmation",
            );
            self.audit_transaction(caller, "apply", &tx, "awaiting_confirmation", None);
            return Ok(ApplyResult {
                transaction_id: tx_id,
                state: TransactionState::AwaitingConfirmation,
                deadline: Some(format_timestamp(deadline)),
                rollback,
                summary: Some("coordinated commit awaiting confirmation".to_owned()),
            });
        }
        tx.state = TransactionState::Committed;
        tx.report = Some(TransactionReport {
            applied: true,
            state: TransactionState::Committed,
            revision: revision.clone(),
            steps: step_reports(&tx),
            rollback: rollback.clone(),
            recovery: None,
        });
        let tx_id = tx.id.clone();
        let _ = self.save_transaction(tx, now);
        for (session_id, participant) in session_ids.iter().zip(participants.iter()) {
            if let Ok(probe) = self.registry.probe_class(&participant.class) {
                self.update_session_after_apply(session_id, probe);
            }
        }
        self.emit_event(EventTopic::TransactionUpdated, &tx_id, "committed");
        Ok(ApplyResult {
            transaction_id: tx_id,
            state: TransactionState::Committed,
            deadline: None,
            rollback,
            summary: Some("coordinated commit".to_owned()),
        })
    }

    fn order_participants(
        &self,
        participants: &[Participant],
    ) -> Result<Vec<usize>, ProtocolError> {
        let mut indegree = vec![0usize; participants.len()];
        let mut edges = vec![Vec::new(); participants.len()];
        for (index, participant) in participants.iter().enumerate() {
            if let Some(manifest) = self.registry.manifest(&participant.module_id) {
                for dependency in &manifest.dependencies {
                    if let Some(other) = participants
                        .iter()
                        .position(|candidate| candidate.module_id == dependency.id)
                        && other != index
                    {
                        edges[other].push(index);
                        indegree[index] += 1;
                    }
                }
            }
        }
        let mut ready: BTreeSet<(String, usize)> = participants
            .iter()
            .enumerate()
            .filter(|(index, _)| indegree[*index] == 0)
            .map(|(index, participant)| (participant.class.clone(), index))
            .collect();
        let mut order = Vec::new();
        while let Some((_, index)) = ready.pop_first() {
            order.push(index);
            for next in &edges[index] {
                indegree[*next] -= 1;
                if indegree[*next] == 0 {
                    ready.insert((participants[*next].class.clone(), *next));
                }
            }
        }
        if order.len() != participants.len() {
            return Err(ProtocolError::new(
                ErrorCode::Conflict,
                "circular cross-module dependency",
            ));
        }
        Ok(order)
    }
}

fn mark_steps_applied(
    statuses: &mut [StepStatus],
    participants: &[Participant],
    ordered: &[usize],
    applied_pos: usize,
) {
    let mut cursor = 0usize;
    for (position, index) in ordered.iter().enumerate() {
        let count = participants[*index].steps.len();
        if position == applied_pos {
            for status in &mut statuses[cursor..cursor + count] {
                *status = StepStatus::Applied;
            }
            break;
        }
        cursor += count;
    }
}

fn rollback_info(tx: &TransactionJournal) -> Option<RollbackInfo> {
    if tx.semantics == TransactionSemantics::Irreversible {
        Some(RollbackInfo {
            available: false,
            token: None,
            semantics: TransactionSemantics::Irreversible,
        })
    } else if tx.prepared.values().any(|value| !value.is_null()) {
        Some(RollbackInfo {
            available: true,
            token: Some(format!("rollback-{}", tx.id)),
            semantics: tx.semantics,
        })
    } else {
        None
    }
}

pub(super) fn step_reports(tx: &TransactionJournal) -> Vec<TransactionStep> {
    tx.steps
        .iter()
        .enumerate()
        .map(|(index, step)| TransactionStep {
            step_id: step.step_id.clone(),
            owner: step.owner.clone(),
            target: step.target.clone(),
            semantics: step.semantics,
            status: tx
                .step_statuses
                .get(index)
                .copied()
                .unwrap_or(StepStatus::Pending),
            message: None,
        })
        .collect()
}

fn apply_failure(
    class: &str,
    session_id: &str,
    transaction_id: &str,
    state: &str,
    code: ErrorCode,
    message: String,
) -> ProtocolError {
    ProtocolError::new(code, message)
        .with_class(class)
        .with_session(session_id)
        .with_details(json!({
            "transaction_id": transaction_id,
            "state": state,
        }))
}

fn state_name(state: TransactionState) -> &'static str {
    match state {
        TransactionState::Created => "created",
        TransactionState::Validating => "validating",
        TransactionState::Preparing => "preparing",
        TransactionState::Prepared => "prepared",
        TransactionState::Applying => "applying",
        TransactionState::AwaitingConfirmation => "awaiting_confirmation",
        TransactionState::Committed => "committed",
        TransactionState::Compensating => "compensating",
        TransactionState::RolledBack => "rolled_back",
        TransactionState::RecoveryRequired => "recovery_required",
        TransactionState::Failed => "failed",
        TransactionState::TerminalFailed => "terminal_failed",
    }
}

#[cfg(test)]
#[path = "transaction_ut.rs"]
mod tests;
