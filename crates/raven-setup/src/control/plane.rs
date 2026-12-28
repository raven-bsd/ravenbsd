// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Control plane: discovery facade, sessions, candidate drafts, plans and authorisation.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::auth::{
    AuditLog, AuditRecord, Caller, Permission, Policy, redact_error, redact_sensitive,
};
use crate::catalog::{
    CapabilityAction, CapabilityKind, Catalog, ClassDescriptor, HealthResult, LifecycleResult,
    ModuleKind, ModuleState, SchemaResult,
};
use crate::events::{EventNotification, EventTopic};
use crate::journal::{JournalRecord, JournalStore};
use crate::registry::{ModuleFactory, Registry};
use crate::session::{
    InvokeResult, OpenSessionResult, PlanConfirmation, PlanDiffEntry, PlanResult, PlanStep,
    ProbeResult, RefreshPolicy, RefreshResult, ValidationResult, ViewResult,
};
use crate::wire::{Empty, ErrorCode, ProtocolError, ProtocolRange};

use super::clock::{Clock, SystemClock, format_timestamp};

/// Control-plane configuration. All storage paths are explicit for host tests.
#[derive(Clone, Debug)]
pub struct ControlConfig {
    /// Optional installed-module manifest directory (`<dir>/<module>/module.toml`).
    pub modules_dir: Option<PathBuf>,
    /// Durable journal directory.
    pub journal_dir: PathBuf,
    /// Theme file managed by the preset appearance module.
    pub theme_path: PathBuf,
    /// Default confirmed-commit deadline in seconds.
    pub confirmed_commit_seconds: u64,
    /// Journal retention window in seconds.
    pub retention_seconds: u64,
    /// Whether optional agent callers are enabled.
    pub allow_agent: bool,
}

impl ControlConfig {
    /// Construct a configuration with explicit journal storage and safe defaults.
    pub fn new(journal_dir: impl Into<PathBuf>) -> Self {
        Self {
            modules_dir: None,
            journal_dir: journal_dir.into(),
            theme_path: PathBuf::from("/etc/raven/theme.toml"),
            confirmed_commit_seconds: 60,
            retention_seconds: 30 * 24 * 60 * 60,
            allow_agent: false,
        }
    }
}

#[derive(Clone)]
pub(super) struct SessionState {
    previewing: bool,
    pub(super) id: String,
    pub(super) class: String,
    pub(super) module_id: String,
    pub(super) base_revision: String,
    pub(super) base_probe: ProbeResult,
    pub(super) draft: Value,
    pub(super) draft_revision: String,
}

#[derive(Clone)]
pub(super) struct PlanState {
    pub(super) session_id: String,
    pub(super) base_revision: String,
    pub(super) draft_revision: String,
    pub(super) steps: Vec<PlanStep>,
    pub(super) semantics: crate::transaction::TransactionSemantics,
    pub(super) confirmation: Option<PlanConfirmation>,
    pub(super) expires_at: u64,
    pub(super) consumed: bool,
    pub(super) result: PlanResult,
}

/// Frontend-neutral control plane hosting registry, policy, journal, sessions and transactions.
pub struct ControlPlane {
    pub(super) registry: Registry,
    pub(super) policy: Policy,
    pub(super) audit: AuditLog,
    pub(super) journal: JournalStore,
    pub(super) sessions: BTreeMap<String, SessionState>,
    pub(super) plans: BTreeMap<String, PlanState>,
    pub(super) transactions: BTreeMap<String, crate::journal::TransactionJournal>,
    pub(super) operations: BTreeMap<String, crate::journal::OperationJournal>,
    pub(super) clock: Box<dyn Clock>,
    pub(super) config: ControlConfig,
    pub(super) events: Vec<EventNotification>,
    pub(super) event_sequence: u64,
    pub(super) next_id: u64,
}

impl ControlPlane {
    /// Open the control plane with a real wall clock.
    pub fn new(config: ControlConfig) -> Result<Self, ProtocolError> {
        Self::with_clock(config, Box::new(SystemClock))
    }

    /// Open the control plane with an injected clock (deterministic watchdogs/tests).
    pub fn with_clock(config: ControlConfig, clock: Box<dyn Clock>) -> Result<Self, ProtocolError> {
        let mut plane = Self::open_raw(config, clock)?;
        plane.recover()?;
        Ok(plane)
    }

    /// Open the control plane and load the journal without running startup recovery yet.
    /// Call [`ControlPlane::recover`] after registering any non-built-in module factories.
    pub fn open_unrecovered(
        config: ControlConfig,
        clock: Box<dyn Clock>,
    ) -> Result<Self, ProtocolError> {
        Self::open_raw(config, clock)
    }

    fn open_raw(config: ControlConfig, clock: Box<dyn Clock>) -> Result<Self, ProtocolError> {
        let mut registry = Registry::new(ProtocolRange::CURRENT)?;
        registry.set_module_env(BTreeMap::from([(
            "RAVEN_SETUP_THEME_PATH".to_owned(),
            config.theme_path.to_string_lossy().into_owned(),
        )]));
        if let Some(dir) = &config.modules_dir {
            registry.discover_dir(dir)?;
        }
        let journal = JournalStore::open(&config.journal_dir)?;
        let records: Vec<JournalRecord> = journal.records().cloned().collect();
        let mut plane = Self {
            registry,
            policy: Policy::new().with_agent_enabled(config.allow_agent),
            audit: AuditLog::new(),
            journal,
            sessions: BTreeMap::new(),
            plans: BTreeMap::new(),
            transactions: BTreeMap::new(),
            operations: BTreeMap::new(),
            clock,
            config,
            events: Vec::new(),
            event_sequence: 0,
            next_id: 0,
        };
        for record in records {
            match record {
                JournalRecord::Transaction(transaction) => {
                    plane
                        .transactions
                        .insert(transaction.id.clone(), transaction);
                }
                JournalRecord::Operation(operation) => {
                    plane.operations.insert(operation.id.clone(), operation);
                }
            }
        }
        Ok(plane)
    }

    /// Attach a manual clock after construction.
    pub fn set_clock(&mut self, clock: Box<dyn Clock>) {
        self.clock = clock;
    }

    /// Access policy for granting capabilities.
    pub fn policy_mut(&mut self) -> &mut Policy {
        &mut self.policy
    }

    /// Read policy.
    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    /// Audit log records.
    pub fn audit_records(&self) -> &[AuditRecord] {
        self.audit.records()
    }

    /// Registry read access.
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// Current configuration.
    pub fn config(&self) -> &ControlConfig {
        &self.config
    }

    /// Registry and control-plane events.
    pub fn events(&self) -> &[EventNotification] {
        &self.events
    }

    /// Register an in-process module backend and manifest.
    pub fn register_builtin_module(
        &mut self,
        manifest: crate::sdk::ModuleManifest,
        factory: Box<dyn ModuleFactory>,
    ) -> Result<(), ProtocolError> {
        self.registry.register_builtin(manifest, factory)
    }

    /// Register a factory for a module manifest discovered from disk.
    pub fn register_factory(
        &mut self,
        module_id: impl Into<String>,
        factory: Box<dyn ModuleFactory>,
    ) {
        self.registry.register_factory(module_id, factory);
    }

    /// Re-scan installed manifests and invalidate sessions for unavailable classes.
    pub fn refresh_modules(&mut self) -> Result<(), ProtocolError> {
        self.registry.refresh()?;
        self.invalidate_stale_sessions();
        self.recover()
    }

    /// Manifest-only catalog.
    pub fn catalog(&self) -> Catalog {
        self.registry.catalog()
    }

    /// Registry/module health.
    pub fn health(&self) -> HealthResult {
        HealthResult {
            modules: self.registry.health(),
        }
    }

    /// Describe a class (lazy activation).
    pub fn describe(
        &mut self,
        caller: &Caller,
        class: &str,
    ) -> Result<ClassDescriptor, ProtocolError> {
        self.authorize(
            caller,
            "describe",
            Permission::Observe,
            Some(class),
            None,
            None,
        )?;
        match self.registry.describe_class(class) {
            Ok(descriptor) => {
                self.audit_ok(caller, "describe", Some(class), None, None);
                Ok(descriptor)
            }
            Err(error) => {
                self.audit_error(caller, "describe", Some(class), None, None, &error);
                Err(error)
            }
        }
    }

    /// Return capability JSON Schema and action metadata.
    pub fn schema(
        &mut self,
        caller: &Caller,
        capability: &str,
    ) -> Result<SchemaResult, ProtocolError> {
        let (class, descriptor) = self.registry.capability(capability).ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("capability `{capability}` is not available"),
            )
        })?;
        self.authorize(
            caller,
            "schema",
            Permission::Observe,
            Some(&class),
            Some(capability),
            None,
        )?;
        let result = SchemaResult {
            capability: descriptor.id.clone(),
            schema: descriptor.schema.clone(),
            action: Some(CapabilityAction {
                kind: descriptor.kind,
                summary: descriptor.summary.clone(),
                semantics: descriptor.semantics,
                confirmed_commit: descriptor.confirmed_commit.clone(),
            }),
        };
        self.audit_ok(caller, "schema", Some(&class), None, Some(capability));
        Ok(result)
    }

    /// Explicitly activate a module.
    pub fn activate(
        &mut self,
        caller: &Caller,
        module: &str,
    ) -> Result<LifecycleResult, ProtocolError> {
        let class = self.authorize_module(caller, "activate", module, Permission::ManageModule)?;
        match self.registry.activate(module) {
            Ok(state) => {
                self.audit_ok(caller, "activate", class.as_deref(), None, None);
                Ok(LifecycleResult {
                    module: module.to_owned(),
                    state,
                })
            }
            Err(error) => {
                self.audit_error(caller, "activate", class.as_deref(), None, None, &error);
                Err(error)
            }
        }
    }

    /// Explicitly deactivate an idle module.
    pub fn deactivate(
        &mut self,
        caller: &Caller,
        module: &str,
    ) -> Result<LifecycleResult, ProtocolError> {
        let class =
            self.authorize_module(caller, "deactivate", module, Permission::ManageModule)?;
        if let Some(class) = &class {
            if self
                .sessions
                .values()
                .any(|session| &session.class == class)
            {
                let error = ProtocolError::new(
                    ErrorCode::Conflict,
                    format!("module `{module}` has active sessions"),
                );
                self.audit_error(caller, "deactivate", Some(class), None, None, &error);
                return Err(error);
            }
            if self.transactions.values().any(|transaction| {
                !transaction_terminal(transaction.state)
                    && transaction.module_ids.iter().any(|id| id == module)
            }) {
                let error = ProtocolError::new(
                    ErrorCode::Conflict,
                    format!("module `{module}` has active transactions"),
                );
                self.audit_error(caller, "deactivate", Some(class), None, None, &error);
                return Err(error);
            }
        }
        match self.registry.deactivate(module) {
            Ok(state) => {
                self.audit_ok(caller, "deactivate", class.as_deref(), None, None);
                Ok(LifecycleResult {
                    module: module.to_owned(),
                    state,
                })
            }
            Err(error) => {
                self.audit_error(caller, "deactivate", class.as_deref(), None, None, &error);
                Err(error)
            }
        }
    }

    /// Mark a module crashed, invalidating its sessions.
    pub fn crash_module(&mut self, module: &str) -> Result<(), ProtocolError> {
        self.registry.crash(module)?;
        self.invalidate_stale_sessions();
        Ok(())
    }

    /// Open a revision-bound session for one class.
    pub fn open_session(
        &mut self,
        caller: &Caller,
        class: &str,
    ) -> Result<OpenSessionResult, ProtocolError> {
        self.authorize(
            caller,
            "open_session",
            Permission::Observe,
            Some(class),
            None,
            None,
        )?;
        let result = (|| -> Result<OpenSessionResult, ProtocolError> {
            let module_id = self
                .registry
                .module_id_for_class(class)
                .ok_or_else(|| {
                    ProtocolError::new(
                        ErrorCode::Unavailable,
                        format!("class `{class}` is not installed"),
                    )
                })?
                .to_owned();
            let descriptor = self.registry.describe_class(class)?;
            let probe = self.registry.probe_class(class)?;
            let draft = probe.persistent.clone();
            let session_id = self.next_token("s");
            let draft_revision = self.next_token("draft-opaque");
            let view = if let Some(page) = descriptor.pages.first() {
                Some(self.registry.view_class(class, &draft, &page.id)?)
            } else {
                None
            };
            let session = SessionState {
                previewing: false,
                id: session_id.clone(),
                class: class.to_owned(),
                module_id,
                base_revision: probe.revision.clone(),
                base_probe: probe.clone(),
                draft: draft.clone(),
                draft_revision: draft_revision.clone(),
            };
            self.sessions.insert(session_id.clone(), session);
            Ok(OpenSessionResult {
                session: session_id,
                revision: probe.revision,
                draft_revision,
                state: draft,
                view,
            })
        })();
        match &result {
            Ok(_) => self.audit_ok(caller, "open_session", Some(class), None, None),
            Err(error) => self.audit_error(caller, "open_session", Some(class), None, None, error),
        }
        result
    }

    /// Open a session and render one requested page in a single probe/view/validate pass.
    pub fn open_session_view(
        &mut self,
        caller: &Caller,
        class: &str,
        page: &str,
    ) -> Result<(OpenSessionResult, ViewResult), ProtocolError> {
        self.authorize(
            caller,
            "open_session",
            Permission::Observe,
            Some(class),
            None,
            None,
        )?;
        let result = (|| -> Result<(OpenSessionResult, ViewResult), ProtocolError> {
            let module_id = self
                .registry
                .module_id_for_class(class)
                .ok_or_else(|| {
                    ProtocolError::new(
                        ErrorCode::Unavailable,
                        format!("class `{class}` is not installed"),
                    )
                })?
                .to_owned();
            let _descriptor = self.registry.describe_class(class)?;
            let probe = self.registry.probe_class(class)?;
            let draft = probe.persistent.clone();
            let session_id = self.next_token("s");
            let draft_revision = self.next_token("draft-opaque");
            let mut view = self.registry.view_class(class, &draft, page)?;
            // A live control starts at its running value, even if an external
            // controller changed it since the last persistent apply.
            fn has_preview(nodes: &[crate::session::ViewNode]) -> bool {
                nodes.iter().any(|n| {
                    n.extensions
                        .contains_key(crate::sdk::view::PREVIEW_EXTENSION)
                        || has_preview(&n.children)
                })
            }
            let draft = if draft != probe.running && has_preview(&view.nodes) {
                view = self.registry.view_class(class, &probe.running, page)?;
                probe.running.clone()
            } else {
                draft
            };
            let mut validation = self.registry.validate_class(class, &draft)?;
            validation.draft_revision = draft_revision.clone();
            let session = SessionState {
                previewing: false,
                id: session_id.clone(),
                class: class.to_owned(),
                module_id,
                base_revision: probe.revision.clone(),
                base_probe: probe.clone(),
                draft: draft.clone(),
                draft_revision: draft_revision.clone(),
            };
            self.sessions.insert(session_id.clone(), session);
            let opened = OpenSessionResult {
                session: session_id,
                revision: probe.revision.clone(),
                draft_revision: draft_revision.clone(),
                state: draft.clone(),
                view: Some(view.clone()),
            };
            let result = ViewResult {
                class: class.to_owned(),
                page: page.to_owned(),
                revision: probe.revision,
                draft_revision,
                state: draft,
                view,
                validation,
            };
            Ok((opened, result))
        })();
        match &result {
            Ok(_) => self.audit_ok(caller, "open_session", Some(class), None, None),
            Err(error) => self.audit_error(caller, "open_session", Some(class), None, None, error),
        }
        result
    }

    /// Preview one validated mutation without altering the draft, plan or persistent state.
    pub fn preview(
        &mut self,
        caller: &Caller,
        session_id: &str,
        capability: &str,
        arguments: &Value,
    ) -> Result<(), ProtocolError> {
        let class = self.session(session_id)?.class.clone();
        let (owner, descriptor) = self.registry.capability(capability).ok_or_else(|| {
            ProtocolError::new(ErrorCode::Unavailable, "preview capability unavailable")
        })?;
        if owner != class || descriptor.kind != CapabilityKind::Mutation {
            return Err(ProtocolError::new(
                ErrorCode::Usage,
                "preview requires a mutation in the active class",
            ));
        }
        for permission in [Permission::Invoke, Permission::Apply] {
            self.authorize(
                caller,
                "preview",
                permission,
                Some(&class),
                Some(capability),
                Some(session_id),
            )?;
        }
        crate::sdk::validate_arguments(&descriptor.schema, arguments)?;
        let result = self
            .registry
            .preview_class(&class, session_id, Some((capability, arguments)));
        match &result {
            Ok(()) => {
                self.session_mut(session_id)?.previewing = true;
                self.audit_ok(
                    caller,
                    "preview",
                    Some(&class),
                    Some(session_id),
                    Some(capability),
                );
            }
            Err(error) => self.audit_error(
                caller,
                "preview",
                Some(&class),
                Some(session_id),
                Some(capability),
                error,
            ),
        }
        result
    }

    fn release_preview(&mut self, session: &SessionState) -> Result<(), ProtocolError> {
        if session.previewing {
            self.registry
                .preview_class(&session.class, &session.id, None)?;
            self.session_mut(&session.id)?.previewing = false;
        }
        Ok(())
    }

    /// Close a session and release its unstarted plans.
    pub fn close_session(
        &mut self,
        caller: &Caller,
        session_id: &str,
    ) -> Result<Empty, ProtocolError> {
        let session = self.session(session_id)?.clone();
        self.authorize(
            caller,
            "close_session",
            Permission::Observe,
            Some(&session.class),
            None,
            Some(session_id),
        )?;
        self.release_preview(&session)?;
        self.sessions.remove(session_id);
        self.plans.retain(|_, plan| plan.session_id != session_id);
        self.audit_ok(
            caller,
            "close_session",
            Some(&session.class),
            Some(session_id),
            None,
        );
        Ok(Empty {})
    }

    /// Observe class state and opaque revision.
    pub fn probe(
        &mut self,
        caller: &Caller,
        class: &str,
        session_id: Option<&str>,
    ) -> Result<ProbeResult, ProtocolError> {
        self.authorize(
            caller,
            "probe",
            Permission::Observe,
            Some(class),
            None,
            session_id,
        )?;
        let result = self.registry.probe_class(class);
        match &result {
            Ok(_) => self.audit_ok(caller, "probe", Some(class), session_id, None),
            Err(error) => self.audit_error(caller, "probe", Some(class), session_id, None, error),
        }
        result
    }

    /// Render a declarative page view with validation.
    pub fn view(
        &mut self,
        caller: &Caller,
        session_id: &str,
        page: &str,
    ) -> Result<ViewResult, ProtocolError> {
        let session = self.session(session_id)?.clone();
        self.authorize(
            caller,
            "view",
            Permission::Observe,
            Some(&session.class),
            None,
            Some(session_id),
        )?;
        let result = (|| -> Result<ViewResult, ProtocolError> {
            let current = self.registry.probe_class(&session.class)?;
            let view = self
                .registry
                .view_class(&session.class, &session.draft, page)?;
            let mut validation = self
                .registry
                .validate_class(&session.class, &session.draft)?;
            validation.draft_revision = session.draft_revision.clone();
            Ok(ViewResult {
                class: session.class.clone(),
                page: page.to_owned(),
                revision: current.revision,
                draft_revision: session.draft_revision.clone(),
                state: session.draft.clone(),
                view,
                validation,
            })
        })();
        match &result {
            Ok(_) => self.audit_ok(caller, "view", Some(&session.class), Some(session_id), None),
            Err(error) => self.audit_error(
                caller,
                "view",
                Some(&session.class),
                Some(session_id),
                None,
                error,
            ),
        }
        result
    }

    /// Invoke one capability against a session draft.
    pub fn invoke(
        &mut self,
        caller: &Caller,
        session_id: &str,
        capability: &str,
        arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError> {
        let session = self.session(session_id)?.clone();
        let (owner, descriptor) = self.registry.capability(capability).ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("capability `{capability}` is not available"),
            )
        })?;
        if owner != session.class {
            let error = ProtocolError::new(
                ErrorCode::Unavailable,
                format!(
                    "capability `{capability}` belongs to class `{owner}`, not `{}`",
                    session.class
                ),
            );
            self.audit_error(
                caller,
                "invoke",
                Some(&session.class),
                Some(session_id),
                Some(capability),
                &error,
            );
            return Err(error);
        }
        let permission = match descriptor.kind {
            CapabilityKind::Query => Permission::Observe,
            CapabilityKind::Mutation | CapabilityKind::Operation => Permission::Invoke,
        };
        self.authorize(
            caller,
            "invoke",
            permission,
            Some(&session.class),
            Some(capability),
            Some(session_id),
        )?;
        let result = (|| -> Result<InvokeResult, ProtocolError> {
            let mut draft = session.draft.clone();
            let mut result =
                self.registry
                    .invoke_class(&session.class, &mut draft, capability, arguments)?;
            if descriptor.kind == CapabilityKind::Mutation {
                let draft_revision = self.next_token("draft-opaque");
                let mut validation = self.registry.validate_class(&session.class, &draft)?;
                validation.draft_revision = draft_revision.clone();
                result.draft_revision = Some(draft_revision.clone());
                result.validation = Some(validation);
                let state = self.session_mut(session_id)?;
                state.draft = draft;
                state.draft_revision = draft_revision;
            }
            Ok(result)
        })();
        match &result {
            Ok(_) => self.audit_ok(
                caller,
                "invoke",
                Some(&session.class),
                Some(session_id),
                Some(capability),
            ),
            Err(error) => self.audit_error(
                caller,
                "invoke",
                Some(&session.class),
                Some(session_id),
                Some(capability),
                error,
            ),
        }
        result
    }

    /// Validate a session draft without mutating it.
    pub fn validate(
        &mut self,
        caller: &Caller,
        session_id: &str,
    ) -> Result<ValidationResult, ProtocolError> {
        let session = self.session(session_id)?.clone();
        self.authorize(
            caller,
            "validate",
            Permission::Plan,
            Some(&session.class),
            None,
            Some(session_id),
        )?;
        let result = (|| -> Result<ValidationResult, ProtocolError> {
            let mut validation = self
                .registry
                .validate_class(&session.class, &session.draft)?;
            validation.draft_revision = session.draft_revision.clone();
            Ok(validation)
        })();
        match &result {
            Ok(_) => self.audit_ok(
                caller,
                "validate",
                Some(&session.class),
                Some(session_id),
                None,
            ),
            Err(error) => self.audit_error(
                caller,
                "validate",
                Some(&session.class),
                Some(session_id),
                None,
                error,
            ),
        }
        result
    }

    /// Produce a side-effect-free one-use plan bound to base and draft revisions.
    pub fn plan(&mut self, caller: &Caller, session_id: &str) -> Result<PlanResult, ProtocolError> {
        let session = self.session(session_id)?.clone();
        self.authorize(
            caller,
            "plan",
            Permission::Plan,
            Some(&session.class),
            None,
            Some(session_id),
        )?;
        let result = (|| -> Result<PlanResult, ProtocolError> {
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
            let steps = proposal.steps.iter().map(sanitize_step).collect::<Vec<_>>();
            let diff = proposal.diff.iter().map(sanitize_diff).collect::<Vec<_>>();
            let now = self.clock.now();
            let expires_at = now.saturating_add(300);
            let plan_id = self.next_token("p");
            let result = PlanResult {
                plan_id: plan_id.clone(),
                base_revision: session.base_revision.clone(),
                draft_revision: session.draft_revision.clone(),
                diff,
                steps: steps.clone(),
                targets: proposal.targets,
                warnings: proposal.warnings,
                semantics: proposal.semantics,
                confirmation: proposal.confirmation.clone(),
                expires: format_timestamp(expires_at),
            };
            let plan = PlanState {
                session_id: session_id.to_owned(),
                base_revision: session.base_revision.clone(),
                draft_revision: session.draft_revision.clone(),
                steps,
                semantics: proposal.semantics,
                confirmation: proposal.confirmation,
                expires_at,
                consumed: false,
                result: result.clone(),
            };
            self.plans.insert(plan_id, plan);
            Ok(result)
        })();
        match &result {
            Ok(_) => self.audit_ok(caller, "plan", Some(&session.class), Some(session_id), None),
            Err(error) => self.audit_error(
                caller,
                "plan",
                Some(&session.class),
                Some(session_id),
                None,
                error,
            ),
        }
        result
    }

    /// Re-probe and refresh a stale draft according to the explicit policy.
    pub fn refresh(
        &mut self,
        caller: &Caller,
        session_id: &str,
        policy: Option<RefreshPolicy>,
    ) -> Result<RefreshResult, ProtocolError> {
        let session = self.session(session_id)?.clone();
        self.authorize(
            caller,
            "refresh",
            Permission::Plan,
            Some(&session.class),
            None,
            Some(session_id),
        )?;
        let result = (|| -> Result<RefreshResult, ProtocolError> {
            let probe = self.registry.probe_class(&session.class)?;
            let new_draft_revision = if probe.revision != session.base_revision {
                Some(self.next_token("draft-opaque"))
            } else {
                None
            };
            let state = self.session_mut(session_id)?;
            if let Some(draft_revision) = new_draft_revision {
                state.base_revision = probe.revision.clone();
                state.base_probe = probe.clone();
                match policy.unwrap_or(RefreshPolicy::Replace) {
                    RefreshPolicy::Replace => state.draft = probe.persistent.clone(),
                    RefreshPolicy::Merge => {
                        if let (Some(current), Some(observed)) =
                            (state.draft.as_object_mut(), probe.persistent.as_object())
                        {
                            for (key, value) in observed {
                                current.entry(key.clone()).or_insert_with(|| value.clone());
                            }
                        } else {
                            state.draft = probe.persistent.clone();
                        }
                    }
                }
                state.draft_revision = draft_revision;
            }
            Ok(RefreshResult {
                revision: state.base_revision.clone(),
                draft_revision: state.draft_revision.clone(),
                conflict: None,
                view: None,
            })
        })();
        match &result {
            Ok(_) => self.audit_ok(
                caller,
                "refresh",
                Some(&session.class),
                Some(session_id),
                None,
            ),
            Err(error) => self.audit_error(
                caller,
                "refresh",
                Some(&session.class),
                Some(session_id),
                None,
                error,
            ),
        }
        result
    }

    /// Replace a session's candidate draft with a clean baseline snapshot.
    pub fn reset_session_draft(
        &mut self,
        caller: &Caller,
        session_id: &str,
        draft: Value,
    ) -> Result<(), ProtocolError> {
        let session = self.session(session_id)?.clone();
        self.authorize(
            caller,
            "reset_session_draft",
            Permission::Invoke,
            Some(&session.class),
            None,
            Some(session_id),
        )?;
        self.release_preview(&session)?;
        let draft_revision = self.next_token("draft-opaque");
        if let Some(session) = self.sessions.get_mut(session_id) {
            session.draft = draft;
            session.draft_revision = draft_revision;
        }
        self.plans.retain(|_, plan| plan.session_id != session_id);
        self.audit_ok(
            caller,
            "reset_session_draft",
            Some(&session.class),
            Some(session_id),
            None,
        );
        Ok(())
    }

    pub(super) fn authorize(
        &mut self,
        caller: &Caller,
        action: &str,
        permission: Permission,
        class: Option<&str>,
        capability: Option<&str>,
        session: Option<&str>,
    ) -> Result<(), ProtocolError> {
        match self.policy.allow(caller, permission, class, capability) {
            Ok(()) => Ok(()),
            Err(error) => {
                self.audit_error(caller, action, class, session, capability, &error);
                Err(error)
            }
        }
    }

    fn authorize_module(
        &mut self,
        caller: &Caller,
        action: &str,
        module: &str,
        permission: Permission,
    ) -> Result<Option<String>, ProtocolError> {
        let class = self
            .registry
            .manifest(module)
            .and_then(|manifest| match manifest.kind {
                ModuleKind::Class => manifest.class.clone(),
                ModuleKind::Extension => manifest.own_class.clone(),
            });
        let class_for_auth = class.as_deref().unwrap_or(module);
        self.authorize(caller, action, permission, Some(class_for_auth), None, None)?;
        Ok(class)
    }

    pub(super) fn audit_ok(
        &mut self,
        caller: &Caller,
        action: &str,
        class: Option<&str>,
        session: Option<&str>,
        capability: Option<&str>,
    ) {
        let mut record = AuditRecord::new(&caller.principal, caller.agent, action);
        record.class = class.map(str::to_owned);
        record.session = session.map(str::to_owned);
        record.capability = capability.map(str::to_owned);
        self.audit.record(record);
    }

    pub(super) fn audit_error(
        &mut self,
        caller: &Caller,
        action: &str,
        class: Option<&str>,
        session: Option<&str>,
        capability: Option<&str>,
        error: &ProtocolError,
    ) {
        let mut record = AuditRecord::new(&caller.principal, caller.agent, action);
        record.class = class.map(str::to_owned);
        record.session = session.map(str::to_owned);
        record.capability = capability.map(str::to_owned);
        record.outcome = "error".to_owned();
        record.error_code = Some(error.code);
        record.details = Some(redact_sensitive(&json!({
            "message": redact_error(error).message,
            "details": redact_error(error).details,
        })));
        self.audit.record(record);
    }

    pub(super) fn next_token(&mut self, prefix: &str) -> String {
        self.next_id = self.next_id.saturating_add(1);
        format!("{prefix}-{}", self.next_id)
    }

    pub(super) fn emit_event(&mut self, topic: EventTopic, id: &str, state: &str) {
        self.event_sequence = self.event_sequence.saturating_add(1);
        self.events.push(EventNotification {
            topic,
            id: id.to_owned(),
            state: state.to_owned(),
            sequence: Some(self.event_sequence),
        });
    }

    pub(super) fn session(&self, session_id: &str) -> Result<&SessionState, ProtocolError> {
        self.sessions.get(session_id).ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("session `{session_id}` is not available"),
            )
            .with_session(session_id)
        })
    }

    pub(super) fn session_mut(
        &mut self,
        session_id: &str,
    ) -> Result<&mut SessionState, ProtocolError> {
        self.sessions.get_mut(session_id).ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("session `{session_id}` is not available"),
            )
            .with_session(session_id)
        })
    }

    pub(super) fn invalidate_stale_sessions(&mut self) {
        let stale_sessions: Vec<String> = self
            .sessions
            .values()
            .filter(|session| {
                self.registry.module_state(&session.module_id) != Some(ModuleState::Active)
            })
            .map(|session| session.id.clone())
            .collect();
        for session_id in stale_sessions {
            self.sessions.remove(&session_id);
            self.plans.retain(|_, plan| plan.session_id != session_id);
        }
    }
}

fn transaction_terminal(state: crate::transaction::TransactionState) -> bool {
    use crate::transaction::TransactionState;
    matches!(
        state,
        TransactionState::Committed
            | TransactionState::RolledBack
            | TransactionState::Failed
            | TransactionState::TerminalFailed
    )
}

fn sanitize_step(step: &PlanStep) -> PlanStep {
    let mut out = step.clone();
    if out.sensitive {
        out.before = Some(Value::String("<redacted>".to_owned()));
        out.after = Some(Value::String("<redacted>".to_owned()));
    } else {
        out.before = out.before.as_ref().map(redact_sensitive);
        out.after = out.after.as_ref().map(redact_sensitive);
    }
    out
}

fn sanitize_diff(diff: &PlanDiffEntry) -> PlanDiffEntry {
    let mut out = diff.clone();
    if out.sensitive {
        out.before = Some(Value::String("<redacted>".to_owned()));
        out.after = Some(Value::String("<redacted>".to_owned()));
    } else {
        out.before = out.before.as_ref().map(redact_sensitive);
        out.after = out.after.as_ref().map(redact_sensitive);
    }
    out
}

pub(super) fn plan_hash(plan: &PlanResult) -> String {
    let bytes = serde_json::to_vec(plan).unwrap_or_default();
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[cfg(test)]
#[path = "plane_ut.rs"]
mod tests;
