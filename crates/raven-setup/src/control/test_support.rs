// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Shared controlled double for control-plane host tests.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::catalog::{
    CapabilityDescriptor, CapabilityKind, ClassDescriptor, ConfigurationDescriptor,
    ConfirmedCommitDescriptor, ModuleKind, Navigation, PageDescriptor,
};
use crate::registry::{ModuleApplied, ModuleFactory, ModulePlan, SetupModule};
use crate::sdk::ModuleManifest;
use crate::session::{
    InvokeResult, PlanConfirmation, PlanDiffEntry, PlanStep, ProbeResult, StateCategory,
    ValidationResult,
};
use crate::transaction::TransactionSemantics;
use crate::wire::{ErrorCode, ProtocolError, ProtocolRange};

pub(crate) struct FakeState {
    pub state: Value,
    pub revision: String,
}

#[derive(Clone)]
pub(crate) struct FakeModule {
    pub manifest: ModuleManifest,
    pub descriptor: ClassDescriptor,
    pub shared: Arc<Mutex<FakeState>>,
    pub log: Arc<Mutex<Vec<String>>>,
    pub fail_apply: bool,
    pub fail_compensate: bool,
    pub bump_revision_on_invoke: bool,
    pub sensitive_plan: bool,
    pub confirmation_required: bool,
    pub confirmed_supported: bool,
}

impl FakeModule {
    pub fn new(id: &str, class: &str, initial: Value, log: Arc<Mutex<Vec<String>>>) -> Self {
        Self::with_manifest(manifest(id, class, &[]), initial, log)
    }

    pub fn with_manifest(
        manifest: ModuleManifest,
        initial: Value,
        log: Arc<Mutex<Vec<String>>>,
    ) -> Self {
        let confirmed_supported = false;
        let descriptor = descriptor_for(&manifest, confirmed_supported);
        Self {
            manifest,
            descriptor,
            shared: Arc::new(Mutex::new(FakeState {
                state: initial,
                revision: "rev-1".to_owned(),
            })),
            log,
            fail_apply: false,
            fail_compensate: false,
            bump_revision_on_invoke: false,
            sensitive_plan: false,
            confirmation_required: false,
            confirmed_supported,
        }
    }

    pub fn fail_apply(mut self, value: bool) -> Self {
        self.fail_apply = value;
        self
    }

    pub fn fail_compensate(mut self, value: bool) -> Self {
        self.fail_compensate = value;
        self
    }

    pub fn bump_revision_on_invoke(mut self, value: bool) -> Self {
        self.bump_revision_on_invoke = value;
        self
    }

    pub fn sensitive_plan(mut self, value: bool) -> Self {
        self.sensitive_plan = value;
        self
    }

    pub fn confirmation_required(mut self, value: bool) -> Self {
        self.confirmation_required = value;
        self
    }

    pub fn confirmed_supported(mut self, value: bool) -> Self {
        self.confirmed_supported = value;
        self.descriptor = descriptor_for(&self.manifest, value);
        self
    }

    pub fn force_external_change(&self, state: Value, revision: &str) {
        let mut shared = self.shared.lock().expect("fake state");
        shared.state = state;
        shared.revision = revision.to_owned();
    }

    pub fn persistent(&self) -> Value {
        self.shared.lock().expect("fake state").state.clone()
    }

    pub fn factory(self) -> Box<dyn ModuleFactory> {
        Box::new(move |_manifest: &ModuleManifest| {
            Ok(Box::new(self.clone()) as Box<dyn SetupModule>)
        })
    }
}

pub(crate) fn manifest(id: &str, class: &str, dependencies: &[&str]) -> ModuleManifest {
    ModuleManifest {
        id: id.to_owned(),
        kind: ModuleKind::Class,
        title: class.to_owned(),
        version: "1.0.0".to_owned(),
        disabled: false,
        class: Some(class.to_owned()),
        own_class: None,
        target_class: None,
        target_category: None,
        category: class.to_owned(),
        category_title: Some(class.to_owned()),
        navigation_order: 10,
        mode: Some(class.to_owned()),
        protocol: ProtocolRange::CURRENT,
        executable: "module".to_owned(),
        service_identity: format!("svc-{class}"),
        service_args: Vec::new(),
        privileges: vec![format!("{class}.admin")],
        capabilities: vec![format!("{class}.status"), format!("{class}.set")],
        dependencies: dependencies
            .iter()
            .map(|id| crate::sdk::ManifestDependency {
                id: (*id).to_owned(),
                version: None,
                protocol: None,
            })
            .collect(),
        provides: Vec::new(),
        resources: Vec::new(),
        packaging: None,
        pages: Vec::new(),
        capability_meta: Vec::new(),
    }
}

fn descriptor_for(manifest: &ModuleManifest, confirmed_supported: bool) -> ClassDescriptor {
    let class = manifest.class.clone().unwrap_or_default();
    ClassDescriptor {
        id: class.clone(),
        category: manifest.category.clone(),
        navigation: Navigation {
            category_title: class.clone(),
            order: manifest.navigation_order,
        },
        title: class.clone(),
        module: manifest.id.clone(),
        version: manifest.version.clone(),
        configuration: ConfigurationDescriptor {
            state_model: vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ],
            supports_confirmed_commit: confirmed_supported,
        },
        pages: vec![PageDescriptor {
            id: "main".to_owned(),
            title: "Main".to_owned(),
            order: 10,
        }],
        capabilities: vec![
            CapabilityDescriptor {
                id: format!("{class}.status"),
                kind: CapabilityKind::Query,
                summary: "Show state".to_owned(),
                schema: json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
                semantics: None,
                confirmed_commit: None,
            },
            CapabilityDescriptor {
                id: format!("{class}.set"),
                kind: CapabilityKind::Mutation,
                summary: "Set state".to_owned(),
                schema: json!({"type": "object"}),
                semantics: Some(TransactionSemantics::Compensating),
                confirmed_commit: confirmed_supported.then_some(ConfirmedCommitDescriptor {
                    supported: true,
                    min_seconds: 1,
                    max_seconds: 300,
                }),
            },
        ],
        cli_commands: Vec::new(),
    }
}

impl SetupModule for FakeModule {
    fn descriptor(&self) -> Result<ClassDescriptor, ProtocolError> {
        Ok(self.descriptor.clone())
    }

    fn probe(&self) -> Result<ProbeResult, ProtocolError> {
        let shared = self.shared.lock().expect("fake state");
        Ok(ProbeResult {
            class: self.descriptor.id.clone(),
            revision: shared.revision.clone(),
            state_model: vec![StateCategory::Observed, StateCategory::Persistent],
            observed: shared.state.clone(),
            running: shared.state.clone(),
            persistent: shared.state.clone(),
            differences: Vec::new(),
            updated_at: "1970-01-01T00:00:00Z".to_owned(),
        })
    }

    fn invoke(
        &mut self,
        draft: &mut Value,
        capability: &str,
        arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError> {
        self.log
            .lock()
            .expect("log")
            .push(format!("invoke:{}:{capability}", self.descriptor.id));
        let status_id = format!("{}.status", self.descriptor.id);
        let set_id = format!("{}.set", self.descriptor.id);
        if capability == status_id {
            Ok(InvokeResult::query(json!({
                "class": self.descriptor.id,
                "state": self.shared.lock().expect("fake state").state,
            })))
        } else if capability == set_id {
            if self.bump_revision_on_invoke {
                let mut shared = self.shared.lock().expect("fake state");
                shared.revision = format!("{}-external", shared.revision);
            }
            if let Some(arguments) = arguments.as_object() {
                if !draft.is_object() {
                    *draft = json!({});
                }
                if let Some(object) = draft.as_object_mut() {
                    for (key, value) in arguments {
                        object.insert(key.clone(), value.clone());
                    }
                }
            }
            Ok(InvokeResult::mutation(String::new()))
        } else {
            Err(ProtocolError::new(
                ErrorCode::Unsupported,
                format!("fake capability `{capability}` is not supported"),
            ))
        }
    }

    fn validate(&self, draft: &Value) -> Result<ValidationResult, ProtocolError> {
        Ok(ValidationResult {
            valid: draft.is_object(),
            errors: Vec::new(),
            warnings: Vec::new(),
            draft_revision: String::new(),
        })
    }

    fn plan(&self, base: &ProbeResult, draft: &Value) -> Result<ModulePlan, ProtocolError> {
        if draft == &base.persistent {
            return Ok(ModulePlan {
                diff: Vec::new(),
                steps: Vec::new(),
                targets: vec!["state".to_owned()],
                warnings: Vec::new(),
                semantics: TransactionSemantics::Compensating,
                confirmation: None,
            });
        }
        let step = PlanStep {
            step_id: "step-1".to_owned(),
            owner: self.descriptor.id.clone(),
            target: "state".to_owned(),
            action: "set".to_owned(),
            field: Some("state".to_owned()),
            before: Some(base.persistent.clone()),
            after: Some(draft.clone()),
            sensitive: self.sensitive_plan,
            semantics: TransactionSemantics::Compensating,
            resources: vec![format!("{}/state", self.descriptor.id)],
            depends_on: Vec::new(),
        };
        Ok(ModulePlan {
            diff: vec![PlanDiffEntry {
                target: "state".to_owned(),
                action: "set".to_owned(),
                field: Some("state".to_owned()),
                before: Some(base.persistent.clone()),
                after: Some(draft.clone()),
                sensitive: self.sensitive_plan,
            }],
            steps: vec![step],
            targets: vec!["state".to_owned()],
            warnings: Vec::new(),
            semantics: TransactionSemantics::Compensating,
            confirmation: self.confirmation_required.then_some(PlanConfirmation {
                required: true,
                min_seconds: Some(1),
                max_seconds: Some(300),
            }),
        })
    }

    fn prepare(&mut self, _draft: &Value, _steps: &[PlanStep]) -> Result<Value, ProtocolError> {
        self.log
            .lock()
            .expect("log")
            .push(format!("prepare:{}", self.descriptor.id));
        Ok(json!({
            "previous": self.shared.lock().expect("fake state").state,
        }))
    }

    fn apply(
        &mut self,
        draft: &Value,
        _steps: &[PlanStep],
        _prepared: &Value,
    ) -> Result<ModuleApplied, ProtocolError> {
        self.log
            .lock()
            .expect("log")
            .push(format!("apply:{}", self.descriptor.id));
        if self.fail_apply {
            return Err(ProtocolError::new(ErrorCode::Apply, "forced apply failure"));
        }
        let mut shared = self.shared.lock().expect("fake state");
        shared.state = draft.clone();
        shared.revision = format!("{}-applied", shared.revision);
        Ok(ModuleApplied {
            applied: true,
            message: None,
        })
    }

    fn compensate(&mut self, prepared: &Value) -> Result<(), ProtocolError> {
        self.log
            .lock()
            .expect("log")
            .push(format!("compensate:{}", self.descriptor.id));
        if self.fail_compensate {
            return Err(ProtocolError::new(
                ErrorCode::Apply,
                "forced compensation failure",
            ));
        }
        let previous = prepared.get("previous").cloned().unwrap_or(Value::Null);
        let mut shared = self.shared.lock().expect("fake state");
        shared.state = previous;
        shared.revision = format!("{}-rollback", shared.revision);
        Ok(())
    }
}
