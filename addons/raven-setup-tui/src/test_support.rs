// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Test-only fixture module, scratch control planes and buffer helpers.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use raven_setup::auth::{Caller, Grant, Permission};
use raven_setup::catalog::{
    CapabilityDescriptor, CapabilityKind, ClassDescriptor, ConfigurationDescriptor,
    ConfirmedCommitDescriptor, ModuleKind, Navigation, PageDescriptor,
};
use raven_setup::control::{ControlConfig, ControlPlane};
use raven_setup::registry::{ModuleApplied, ModuleFactory, ModulePlan, SetupModule};
use raven_setup::sdk::ModuleManifest;
use raven_setup::session::{
    InvokeResult, PlanConfirmation, PlanDiffEntry, PlanStep, ProbeResult, StateCategory,
    ValidationResult, View,
};
use raven_setup::transaction::TransactionSemantics;
use raven_setup::wire::{ProtocolError, ProtocolRange};
use serde_json::{Value, json};

static SCRATCH_ID: AtomicU64 = AtomicU64::new(0);

type ViewBuilderFn = Arc<dyn Fn(&Value, &str) -> View + Send + Sync>;

#[derive(Clone)]
pub(crate) struct FixtureState {
    pub persistent: Value,
    pub revision: String,
    pub generation: u64,
}

#[derive(Clone)]
pub(crate) struct FixtureModule {
    pub manifest: ModuleManifest,
    pub descriptor: ClassDescriptor,
    pub shared: Arc<Mutex<FixtureState>>,
    pub log: Arc<Mutex<Vec<String>>>,
    pub calls: Arc<Mutex<BTreeMap<String, usize>>>,
    pub view_fn: ViewBuilderFn,
    pub confirm_required: bool,
}

impl FixtureModule {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        class: &str,
        category: &str,
        category_title: &str,
        title: &str,
        order: i32,
        pages: &[(&str, &str, i32)],
        capabilities: Vec<CapabilityDescriptor>,
        initial: Value,
        view_fn: impl Fn(&Value, &str) -> View + Send + Sync + 'static,
    ) -> Self {
        let manifest = ModuleManifest {
            id: format!("fixture-{class}"),
            kind: ModuleKind::Class,
            title: category_title.to_owned(),
            version: "1.0.0".to_owned(),
            disabled: false,
            class: Some(class.to_owned()),
            own_class: None,
            target_class: None,
            target_category: None,
            category: category.to_owned(),
            navigation_order: order,
            mode: Some(class.to_owned()),
            protocol: ProtocolRange::CURRENT,
            executable: format!("{class}-module"),
            service_identity: format!("svc-{class}"),
            service_args: Vec::new(),
            privileges: Vec::new(),
            capabilities: capabilities.iter().map(|cap| cap.id.clone()).collect(),
            dependencies: Vec::new(),
            provides: Vec::new(),
            resources: Vec::new(),
            packaging: None,
            pages: Vec::new(),
            capability_meta: Vec::new(),
        };
        let confirmed = capabilities.iter().any(|cap| {
            cap.confirmed_commit
                .as_ref()
                .is_some_and(|meta| meta.supported)
        });
        let descriptor = ClassDescriptor {
            id: class.to_owned(),
            category: category.to_owned(),
            navigation: Navigation {
                category_title: category_title.to_owned(),
                order,
            },
            title: title.to_owned(),
            module: manifest.id.clone(),
            version: manifest.version.clone(),
            configuration: ConfigurationDescriptor {
                state_model: vec![
                    StateCategory::Observed,
                    StateCategory::Running,
                    StateCategory::Persistent,
                    StateCategory::Candidate,
                ],
                supports_confirmed_commit: confirmed,
            },
            pages: pages
                .iter()
                .map(|(id, page_title, page_order)| PageDescriptor {
                    id: (*id).to_owned(),
                    title: (*page_title).to_owned(),
                    order: *page_order,
                })
                .collect(),
            capabilities,
            cli_commands: Vec::new(),
        };
        Self {
            manifest,
            descriptor,
            shared: Arc::new(Mutex::new(FixtureState {
                persistent: initial,
                revision: "rev-1".to_owned(),
                generation: 1,
            })),
            log: Arc::new(Mutex::new(Vec::new())),
            calls: Arc::new(Mutex::new(BTreeMap::new())),
            view_fn: Arc::new(view_fn),
            confirm_required: false,
        }
    }

    fn record_call(&self, name: &str) {
        *self
            .calls
            .lock()
            .expect("calls")
            .entry(name.to_owned())
            .or_insert(0) += 1;
    }

    pub(crate) fn call_count(&self, name: &str) -> usize {
        self.calls
            .lock()
            .expect("calls")
            .get(name)
            .copied()
            .unwrap_or(0)
    }

    pub(crate) fn reset_calls(&self) {
        self.calls.lock().expect("calls").clear();
    }

    pub(crate) fn confirm_required(mut self, required: bool) -> Self {
        self.confirm_required = required;
        self
    }

    pub(crate) fn disabled(mut self) -> Self {
        self.manifest.disabled = true;
        self
    }

    pub(crate) fn factory(&self) -> Box<dyn ModuleFactory> {
        let module = self.clone();
        Box::new(move |_manifest: &ModuleManifest| {
            Ok(Box::new(module.clone()) as Box<dyn SetupModule>)
        })
    }

    pub(crate) fn install(&self, plane: &mut ControlPlane) {
        plane
            .register_builtin_module(self.manifest.clone(), self.factory())
            .expect("register fixture");
    }

    pub(crate) fn log_entries(&self) -> Vec<String> {
        self.log.lock().expect("log").clone()
    }

    pub(crate) fn persistent(&self) -> Value {
        self.shared.lock().expect("state").persistent.clone()
    }
}

impl SetupModule for FixtureModule {
    fn preview(&mut self, _: &str, change: Option<(&str, &Value)>) -> Result<(), ProtocolError> {
        self.record_call(if change.is_some() {
            "preview"
        } else {
            "release"
        });
        Ok(())
    }

    fn descriptor(&self) -> Result<ClassDescriptor, ProtocolError> {
        Ok(self.descriptor.clone())
    }

    fn probe(&self) -> Result<ProbeResult, ProtocolError> {
        self.record_call("probe");
        let state = self.shared.lock().expect("state");
        Ok(ProbeResult {
            class: self.descriptor.id.clone(),
            revision: state.revision.clone(),
            state_model: vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ],
            observed: state.persistent.clone(),
            running: state.persistent.clone(),
            persistent: state.persistent.clone(),
            differences: Vec::new(),
            updated_at: "2026-01-01T00:00:00Z".to_owned(),
        })
    }

    fn view(&self, draft: &Value, page: &str) -> Result<View, ProtocolError> {
        self.record_call("view");
        Ok((self.view_fn)(draft, page))
    }

    fn invoke(
        &mut self,
        draft: &mut Value,
        capability: &str,
        arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError> {
        self.record_call("invoke");
        self.log
            .lock()
            .expect("log")
            .push(format!("invoke:{capability}"));
        if capability == format!("{}.status", self.descriptor.id) {
            return Ok(InvokeResult::query(json!({"state": draft})));
        }
        if capability.ends_with(".toggle") {
            if let Value::Object(args) = arguments {
                let name = args.get("name").and_then(Value::as_str).unwrap_or("");
                let field = args.get("field").and_then(Value::as_str).unwrap_or("");
                let value = args.get("value").and_then(Value::as_bool).unwrap_or(false);
                if let Some(object) = draft.as_object_mut() {
                    let pending = object.entry("pending").or_insert_with(|| json!({}));
                    if !pending.is_object() {
                        *pending = json!({});
                    }
                    let map = pending.as_object_mut().expect("pending");
                    let entry = map.entry(name.to_owned()).or_insert_with(|| json!({}));
                    if !entry.is_object() {
                        *entry = json!({});
                    }
                    entry
                        .as_object_mut()
                        .expect("entry")
                        .insert(field.to_owned(), json!(value));
                }
            }
            return Ok(InvokeResult::mutation(String::new()));
        }
        if capability.ends_with(".describe") {
            let name = arguments
                .get("name")
                .and_then(Value::as_str)
                .or_else(|| draft.get("selected").and_then(Value::as_str))
                .unwrap_or("service");
            let mut markdown = format!(
                "# {name}\n\n## What is this service doing?\n\n**What it does:** Example service for the test fixture.\n\n## Do we need it?\n\n- **Required at boot:** yes.\n"
            );
            for index in 0..40 {
                markdown.push_str(&format!("- fixture detail line {index}\n"));
            }
            return Ok(InvokeResult::query(
                json!({"name": name, "markdown": markdown}),
            ));
        }
        if let (Some(target), Some(args)) = (draft.as_object_mut(), arguments.as_object()) {
            for (key, value) in args {
                target.insert(key.clone(), value.clone());
            }
        }
        Ok(InvokeResult::mutation(String::new()))
    }

    fn validate(&self, _draft: &Value) -> Result<ValidationResult, ProtocolError> {
        self.record_call("validate");
        Ok(ValidationResult {
            valid: true,
            errors: Vec::new(),
            warnings: Vec::new(),
            draft_revision: String::new(),
        })
    }

    fn plan(&self, base: &ProbeResult, draft: &Value) -> Result<ModulePlan, ProtocolError> {
        self.record_call("plan");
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
            sensitive: false,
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
                sensitive: false,
            }],
            steps: vec![step],
            targets: vec!["state".to_owned()],
            warnings: Vec::new(),
            semantics: TransactionSemantics::Compensating,
            confirmation: self.confirm_required.then_some(PlanConfirmation {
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
            "previous": self.shared.lock().expect("state").persistent.clone(),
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
        let mut state = self.shared.lock().expect("state");
        state.persistent = draft.clone();
        state.generation += 1;
        state.revision = format!("rev-{}", state.generation);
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
        let previous = prepared.get("previous").cloned().unwrap_or(Value::Null);
        let mut state = self.shared.lock().expect("state");
        state.persistent = previous;
        state.generation += 1;
        state.revision = format!("rev-{}", state.generation);
        Ok(())
    }
}

pub(crate) fn scratch_dir(name: &str) -> PathBuf {
    let id = SCRATCH_ID.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("raven-setup-{}-{name}-{id}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch dir");
    path
}

pub(crate) fn control_plane(name: &str) -> (ControlPlane, Caller, PathBuf, PathBuf) {
    let root = scratch_dir(name);
    let journal = root.join("journal");
    let theme = root.join("etc/raven/theme.toml");
    let mut config = ControlConfig::new(&journal);
    config.theme_path = theme.clone();
    let mut plane = ControlPlane::new(config).expect("control plane");
    let module_theme = theme.clone();
    plane
        .register_builtin_module(
            raven_module_appearance::manifest(),
            Box::new(move |_manifest: &ModuleManifest| {
                Ok(Box::new(raven_module_appearance::AppearanceModule::new(
                    module_theme.clone(),
                )) as Box<dyn SetupModule>)
            }),
        )
        .expect("register appearance fixture");
    let caller = Caller::new("tester");
    plane
        .policy_mut()
        .grant("tester", Grant::class("*", Permission::ALL));
    (plane, caller, root, theme)
}

pub(crate) fn mutation_capability(
    id: &str,
    schema: Value,
    confirmed: bool,
    semantics: TransactionSemantics,
) -> CapabilityDescriptor {
    CapabilityDescriptor {
        id: id.to_owned(),
        kind: CapabilityKind::Mutation,
        summary: format!("Set state via {id}"),
        schema,
        semantics: Some(semantics),
        confirmed_commit: confirmed.then_some(ConfirmedCommitDescriptor {
            supported: true,
            min_seconds: 1,
            max_seconds: 300,
        }),
    }
}

pub(crate) fn query_capability(id: &str, schema: Value) -> CapabilityDescriptor {
    CapabilityDescriptor {
        id: id.to_owned(),
        kind: CapabilityKind::Query,
        summary: format!("Query {id}"),
        schema,
        semantics: None,
        confirmed_commit: None,
    }
}

pub(crate) fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

pub(crate) fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

pub(crate) fn buffer_rows(buf: &Buffer, area: Rect) -> Vec<String> {
    (0..area.height)
        .map(|y| {
            let mut row = String::new();
            let mut x = 0;
            while x < area.width {
                let cell = &buf[(area.x + x, area.y + y)];
                let symbol = cell.symbol();
                let width = unicode_width::UnicodeWidthStr::width(symbol).max(1) as u16;
                row.push_str(if symbol.is_empty() { " " } else { symbol });
                x = x.saturating_add(width);
            }
            row
        })
        .collect()
}

pub(crate) fn buffer_text(buf: &Buffer, area: Rect) -> String {
    buffer_rows(buf, area).join("\n")
}
