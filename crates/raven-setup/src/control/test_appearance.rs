// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Test-only appearance fixture mirroring the userland executable module.

// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Static manifest for the built-in Appearance module.

use crate::catalog::ModuleKind;
use crate::sdk::{ModuleManifest, PackagingMetadata};
use crate::wire::ProtocolRange;

pub(crate) fn manifest() -> ModuleManifest {
    ModuleManifest {
        id: "raven-module-appearance".to_owned(),
        kind: ModuleKind::Class,
        title: "Appearance".to_owned(),
        version: "1.0.0".to_owned(),
        disabled: false,
        class: Some("appearance".to_owned()),
        own_class: None,
        target_class: None,
        target_category: None,
        category: "appearance".to_owned(),
        navigation_order: 70,
        mode: Some("appearance".to_owned()),
        protocol: ProtocolRange::CURRENT,
        executable: "appearance-module".to_owned(),
        service_identity: "raven-setup-appearance".to_owned(),
        service_args: Vec::new(),
        privileges: vec!["theme.read".to_owned(), "theme.write".to_owned()],
        capabilities: vec![
            "themes.list".to_owned(),
            "themes.current".to_owned(),
            "themes.set".to_owned(),
        ],
        dependencies: Vec::new(),
        provides: Vec::new(),
        resources: Vec::new(),
        packaging: Some(PackagingMetadata {
            package: Some("raven-module-appearance".to_owned()),
            license: Some("BSD-3-Clause".to_owned()),
            provenance: Some("userland/servers/raven-module-appearance".to_owned()),
        }),
        pages: Vec::new(),
        capability_meta: Vec::new(),
    }
}

// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

// `raven-theme` backed theme inspection, draft mutation, persistence and compensation.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::catalog::{CapabilityDescriptor, CapabilityKind, ClassDescriptor};
use crate::registry::{ModuleApplied, ModulePlan, SetupModule};
use crate::sdk::{DescriptorBuilder, view::action_node, view::section_node, view::text_node};
use crate::session::{
    InvokeResult, PlanDiffEntry, PlanStep, ProbeResult, StateCategory, ValidationIssue,
    ValidationResult, View, ViewNodeKind,
};
use crate::transaction::TransactionSemantics;
use crate::wire::{ErrorCode, ProtocolError};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThemeDraft {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    variant: Option<String>,
    #[serde(default)]
    background: Option<String>,
    #[serde(default)]
    colors: BTreeMap<String, String>,
}

/// Preset appearance module implementation.
pub struct AppearanceModule {
    path: PathBuf,
}

impl AppearanceModule {
    /// Create the module writing to `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    fn descriptor_inner() -> Result<ClassDescriptor, ProtocolError> {
        let manifest = manifest();
        let list = CapabilityDescriptor {
            id: "themes.list".to_owned(),
            kind: CapabilityKind::Query,
            summary: "List available themes".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            semantics: None,
            confirmed_commit: None,
        };
        let current = CapabilityDescriptor {
            id: "themes.current".to_owned(),
            kind: CapabilityKind::Query,
            summary: "Show the current theme".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            semantics: None,
            confirmed_commit: None,
        };
        let set = CapabilityDescriptor {
            id: "themes.set".to_owned(),
            kind: CapabilityKind::Mutation,
            summary: "Set the persistent theme".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "variant": {"type": "string"},
                    "background": {"type": "string"},
                    "colors": {"type": "object", "additionalProperties": {"type": "string"}}
                },
                "minProperties": 1,
                "additionalProperties": false
            }),
            semantics: Some(TransactionSemantics::Compensating),
            confirmed_commit: None,
        };
        DescriptorBuilder::new(&manifest)?
            .state_model(vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ])?
            .page("themes", "Themes", 10)?
            .capability(list)?
            .capability(current)?
            .capability(set)
            .map(|builder| builder.build())
    }

    fn read_raw(&self) -> Result<Option<String>, ProtocolError> {
        if self.path.is_file() {
            fs::read_to_string(&self.path).map(Some).map_err(|error| {
                ProtocolError::new(
                    ErrorCode::Apply,
                    format!("cannot read theme `{}`: {error}", self.path.display()),
                )
            })
        } else {
            Ok(None)
        }
    }

    fn current_draft(&self) -> Result<(ThemeDraft, String), ProtocolError> {
        let raw = self.read_raw()?;
        let draft = match &raw {
            Some(text) => {
                let file = raven_theme::ThemeFile::parse(text)
                    .map_err(|message| ProtocolError::new(ErrorCode::Validation, message))?;
                draft_from_file(&file)
            }
            None => ThemeDraft {
                name: Some("ravenbsd".to_owned()),
                variant: None,
                background: None,
                colors: BTreeMap::new(),
            },
        };
        Ok((draft, revision_for(raw.as_deref())))
    }

    fn draft_from_value(draft: &Value) -> Result<ThemeDraft, ProtocolError> {
        let draft: ThemeDraft = serde_json::from_value(draft.clone()).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Validation,
                format!("invalid theme draft: {error}"),
            )
        })?;
        let file = file_from_draft(&draft);
        file.palette()
            .map_err(|message| ProtocolError::new(ErrorCode::Validation, message))?;
        Ok(draft)
    }

    fn write_atomic(&self, bytes: &[u8]) -> Result<(), ProtocolError> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(apply_io)?;
        }
        let temp = self.path.with_file_name(format!(
            ".{}.tmp-{}",
            self.path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("theme"),
            std::process::id()
        ));
        let result = (|| -> Result<(), ProtocolError> {
            let mut options = OpenOptions::new();
            options.create_new(true).write(true);
            let mut file = options.open(&temp).map_err(apply_io)?;
            file.write_all(bytes).map_err(apply_io)?;
            file.sync_all().map_err(apply_io)?;
            drop(file);
            fs::rename(&temp, &self.path).map_err(apply_io)?;
            if let Some(parent) = self.path.parent()
                && !parent.as_os_str().is_empty()
            {
                File::open(parent)
                    .and_then(|dir| dir.sync_all())
                    .map_err(apply_io)?;
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }
}

impl SetupModule for AppearanceModule {
    fn descriptor(&self) -> Result<ClassDescriptor, ProtocolError> {
        Self::descriptor_inner()
    }

    fn probe(&self) -> Result<ProbeResult, ProtocolError> {
        let (draft, revision) = self.current_draft()?;
        let state = serde_json::to_value(&draft).map_err(|error| {
            ProtocolError::new(ErrorCode::Operation, format!("theme state: {error}"))
        })?;
        Ok(ProbeResult {
            class: "appearance".to_owned(),
            revision,
            state_model: vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ],
            observed: state.clone(),
            running: state.clone(),
            persistent: state,
            differences: Vec::new(),
            updated_at: crate::control::format_timestamp(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_secs())
                    .unwrap_or(0),
            ),
        })
    }

    fn view(&self, draft: &Value, page: &str) -> Result<View, ProtocolError> {
        if page != "themes" {
            return Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown appearance page `{page}`"),
            ));
        }
        let draft = Self::draft_from_value(draft)?;
        let name = draft.name.unwrap_or_else(|| "ravenbsd".to_owned());
        let binding = json!({"capability": "themes.set", "argument": "name"});
        let mut name_node = text_node("theme_name", "Theme name", json!(name))?;
        name_node
            .extensions
            .insert(crate::sdk::BINDING_EXTENSION.to_owned(), binding.clone());
        let mut choice = crate::sdk::view::view_node("theme_choice", ViewNodeKind::Choice)?;
        choice.label = Some("Preset".to_owned());
        choice.value = Some(json!(name));
        choice.required = Some(vec![crate::sdk::CHOICE_LIST_FEATURE.to_owned()]);
        choice
            .extensions
            .insert(crate::sdk::BINDING_EXTENSION.to_owned(), binding.clone());
        choice.extensions.insert(
            crate::sdk::OPTIONS_EXTENSION.to_owned(),
            json!({"capability": "themes.list", "result_path": "themes"}),
        );
        choice
            .extensions
            .insert(crate::sdk::CHOICE_LIST_EXTENSION.to_owned(), json!(true));
        let mut fallback =
            crate::sdk::view::view_node("theme_choice_fallback", ViewNodeKind::Choice)?;
        fallback.label = Some("Preset".to_owned());
        fallback.value = Some(json!(name));
        fallback
            .extensions
            .insert(crate::sdk::BINDING_EXTENSION.to_owned(), binding);
        fallback.extensions.insert(
            crate::sdk::OPTIONS_EXTENSION.to_owned(),
            json!({"capability": "themes.list", "result_path": "themes"}),
        );
        choice.fallback = Some(Box::new(fallback));
        let action = action_node(
            "apply_theme",
            "Apply theme",
            "themes.set",
            Some(json!({"name": name})),
        )?;
        let section = section_node("themes_section", "Themes", vec![name_node, choice, action])?;
        let view = View {
            title: Some("Themes".to_owned()),
            nodes: vec![section],
        };
        crate::sdk::view::validate_view(&view)?;
        Ok(view)
    }

    fn invoke(
        &mut self,
        draft: &mut Value,
        capability: &str,
        arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError> {
        match capability {
            "themes.list" => Ok(InvokeResult::query(json!({
                "themes": raven_theme::Palette::builtin_names()
            }))),
            "themes.current" => {
                let (current, _) = self.current_draft()?;
                let file = file_from_draft(&current);
                let palette = file
                    .palette()
                    .map_err(|message| ProtocolError::new(ErrorCode::Validation, message))?;
                Ok(InvokeResult::query(json!({
                    "name": palette.name,
                    "variant": current.variant,
                    "background": current.background,
                    "colors": current.colors,
                })))
            }
            "themes.set" => {
                let arguments = arguments.as_object().ok_or_else(|| {
                    ProtocolError::new(ErrorCode::Usage, "themes.set arguments must be an object")
                })?;
                let mut candidate = Self::draft_from_value(draft)?;
                if let Some(name) = arguments.get("name") {
                    candidate.name = Some(
                        name.as_str()
                            .ok_or_else(|| {
                                ProtocolError::new(ErrorCode::Usage, "`name` must be a string")
                            })?
                            .to_owned(),
                    );
                }
                if let Some(variant) = arguments.get("variant") {
                    candidate.variant = Some(
                        variant
                            .as_str()
                            .ok_or_else(|| {
                                ProtocolError::new(ErrorCode::Usage, "`variant` must be a string")
                            })?
                            .to_owned(),
                    );
                }
                if let Some(background) = arguments.get("background") {
                    candidate.background = Some(
                        background
                            .as_str()
                            .ok_or_else(|| {
                                ProtocolError::new(
                                    ErrorCode::Usage,
                                    "`background` must be a string",
                                )
                            })?
                            .to_owned(),
                    );
                }
                if let Some(colors) = arguments.get("colors") {
                    let colors: BTreeMap<String, String> = serde_json::from_value(colors.clone())
                        .map_err(|error| {
                        ProtocolError::new(
                            ErrorCode::Usage,
                            format!("`colors` must be a string map: {error}"),
                        )
                    })?;
                    candidate.colors = colors;
                }
                let file = file_from_draft(&candidate);
                file.palette()
                    .map_err(|message| ProtocolError::new(ErrorCode::Validation, message))?;
                *draft = serde_json::to_value(&candidate).map_err(|error| {
                    ProtocolError::new(ErrorCode::Operation, format!("theme draft: {error}"))
                })?;
                Ok(InvokeResult::mutation(String::new()))
            }
            other => Err(ProtocolError::new(
                ErrorCode::Unsupported,
                format!("appearance capability `{other}` is not supported"),
            )),
        }
    }

    fn validate(&self, draft: &Value) -> Result<ValidationResult, ProtocolError> {
        match Self::draft_from_value(draft) {
            Ok(_) => Ok(ValidationResult {
                valid: true,
                errors: Vec::new(),
                warnings: Vec::new(),
                draft_revision: String::new(),
            }),
            Err(error) => Ok(ValidationResult {
                valid: false,
                errors: vec![ValidationIssue {
                    path: Some("theme".to_owned()),
                    code: Some("THEME_INVALID".to_owned()),
                    message: error.message,
                }],
                warnings: Vec::new(),
                draft_revision: String::new(),
            }),
        }
    }

    fn plan(&self, base: &ProbeResult, draft: &Value) -> Result<ModulePlan, ProtocolError> {
        let _ = Self::draft_from_value(draft)?;
        if draft == &base.persistent {
            return Ok(ModulePlan {
                diff: Vec::new(),
                steps: Vec::new(),
                targets: vec!["theme".to_owned()],
                warnings: Vec::new(),
                semantics: TransactionSemantics::Compensating,
                confirmation: None,
            });
        }
        let step = PlanStep {
            step_id: "step-1".to_owned(),
            owner: "appearance".to_owned(),
            target: "theme".to_owned(),
            action: "set".to_owned(),
            field: Some("theme".to_owned()),
            before: Some(base.persistent.clone()),
            after: Some(draft.clone()),
            sensitive: false,
            semantics: TransactionSemantics::Compensating,
            resources: vec!["appearance/theme".to_owned()],
            depends_on: Vec::new(),
        };
        Ok(ModulePlan {
            diff: vec![PlanDiffEntry {
                target: "theme".to_owned(),
                action: "set".to_owned(),
                field: Some("theme".to_owned()),
                before: Some(base.persistent.clone()),
                after: Some(draft.clone()),
                sensitive: false,
            }],
            steps: vec![step],
            targets: vec!["theme".to_owned()],
            warnings: Vec::new(),
            semantics: TransactionSemantics::Compensating,
            confirmation: None,
        })
    }

    fn prepare(&mut self, _draft: &Value, _steps: &[PlanStep]) -> Result<Value, ProtocolError> {
        let previous = self.read_raw()?;
        Ok(json!({
            "existed": previous.is_some(),
            "content": previous,
        }))
    }

    fn apply(
        &mut self,
        draft: &Value,
        _steps: &[PlanStep],
        _prepared: &Value,
    ) -> Result<ModuleApplied, ProtocolError> {
        let draft = Self::draft_from_value(draft)?;
        let text = toml_text(&draft);
        self.write_atomic(text.as_bytes())?;
        Ok(ModuleApplied {
            applied: true,
            message: None,
        })
    }

    fn compensate(&mut self, prepared: &Value) -> Result<(), ProtocolError> {
        let existed = prepared
            .get("existed")
            .and_then(Value::as_bool)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Apply, "invalid prepared snapshot"))?;
        let content = prepared.get("content").and_then(Value::as_str);
        if existed {
            let content = content.ok_or_else(|| {
                ProtocolError::new(ErrorCode::Apply, "prepared snapshot content missing")
            })?;
            self.write_atomic(content.as_bytes())
        } else {
            if self.path.exists() {
                fs::remove_file(&self.path).map_err(apply_io)?;
                if let Some(parent) = self.path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    File::open(parent)
                        .and_then(|dir| dir.sync_all())
                        .map_err(apply_io)?;
                }
            }
            Ok(())
        }
    }
}

fn draft_from_file(file: &raven_theme::ThemeFile) -> ThemeDraft {
    ThemeDraft {
        name: file.theme.name.clone(),
        variant: file.theme.variant.clone(),
        background: file.theme.background.clone(),
        colors: file.colors.clone(),
    }
}

fn file_from_draft(draft: &ThemeDraft) -> raven_theme::ThemeFile {
    raven_theme::ThemeFile {
        theme: raven_theme::config::ThemeSection {
            name: draft.name.clone(),
            variant: draft.variant.clone(),
            background: draft.background.clone(),
        },
        colors: draft.colors.clone(),
    }
}

fn revision_for(raw: Option<&str>) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let bytes = raw.unwrap_or("").as_bytes();
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    format!("theme-rev-{:016x}", hash)
}

fn toml_text(draft: &ThemeDraft) -> String {
    let mut out = String::from("[theme]\n");
    if let Some(name) = &draft.name {
        out.push_str(&format!("name = {}\n", toml_string(name)));
    }
    if let Some(variant) = &draft.variant {
        out.push_str(&format!("variant = {}\n", toml_string(variant)));
    }
    if let Some(background) = &draft.background {
        out.push_str(&format!("background = {}\n", toml_string(background)));
    }
    out.push_str("\n[colors]\n");
    for (name, value) in &draft.colors {
        out.push_str(&format!("{name} = {}\n", toml_string(value)));
    }
    out
}

fn toml_string(value: &str) -> String {
    let mut out = String::from("\"");
    for character in value.chars() {
        match character {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn apply_io(error: std::io::Error) -> ProtocolError {
    ProtocolError::new(
        ErrorCode::Apply,
        format!("theme persistence error: {error}"),
    )
}

/// Register the test-only appearance fixture (the production implementation lives in
/// `userland/servers/raven-module-appearance`).
pub(crate) fn install(plane: &mut crate::control::ControlPlane, theme_path: std::path::PathBuf) {
    let factory = Box::new(move |_manifest: &crate::sdk::ModuleManifest| {
        Ok(Box::new(AppearanceModule::new(theme_path.clone()))
            as Box<dyn crate::registry::SetupModule>)
    });
    plane
        .register_builtin_module(manifest(), factory)
        .expect("register test appearance fixture");
}
