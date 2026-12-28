// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Registry discovery, ownership/conflict validation, lazy activation and lifecycle events.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::catalog::{
    CapabilityDescriptor, Catalog, ClassDescriptor, ExtensionSummary, ModuleHealth, ModuleKind,
    ModuleState, ModuleSummary, Navigation, category_descriptor,
};
use crate::events::{EventNotification, EventTopic};
use crate::sdk::{ModuleManifest, validate_arguments, validate_class_descriptor};
use crate::session::{InvokeResult, PlanStep, ProbeResult, ValidationResult, View};
use crate::wire::{ErrorCode, ProtocolError, ProtocolRange, ProtocolVersion, negotiate};

use super::module::{ModuleApplied, ModuleFactory, ModulePlan, SetupModule};
use super::process::ProcessModuleFactory;

/// A discovery or lifecycle issue kept for diagnostics without failing other modules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveryIssue {
    /// Module id, when known.
    pub module_id: Option<String>,
    /// Stable error code.
    pub code: ErrorCode,
    /// Diagnostic message.
    pub message: String,
}

struct Entry {
    manifest: ModuleManifest,
    origin: Option<PathBuf>,
    compatible: bool,
    state: ModuleState,
    reason: Option<String>,
    failure_code: Option<ErrorCode>,
    backend: Option<Box<dyn SetupModule>>,
    descriptor: Option<ClassDescriptor>,
    negotiated: Option<ProtocolVersion>,
}

/// Manifest registry and module lifecycle table.
pub struct Registry {
    control_range: ProtocolRange,
    entries: BTreeMap<String, Entry>,
    factories: BTreeMap<String, Box<dyn ModuleFactory>>,
    issues: Vec<DiscoveryIssue>,
    events: Vec<EventNotification>,
    sequence: u64,
    modules_dir: Option<PathBuf>,
    module_env: BTreeMap<String, String>,
}

impl Registry {
    /// Create an empty registry for the control plane's protocol range.
    pub fn new(control_range: ProtocolRange) -> Result<Self, ProtocolError> {
        control_range.validate()?;
        Ok(Self {
            control_range,
            entries: BTreeMap::new(),
            factories: BTreeMap::new(),
            issues: Vec::new(),
            events: Vec::new(),
            sequence: 0,
            modules_dir: None,
            module_env: BTreeMap::new(),
        })
    }

    /// Control plane protocol range.
    pub fn control_range(&self) -> ProtocolRange {
        self.control_range
    }

    /// Register a factory for lazy activation of `module_id`.
    pub fn register_factory(
        &mut self,
        module_id: impl Into<String>,
        factory: Box<dyn ModuleFactory>,
    ) {
        self.factories.insert(module_id.into(), factory);
    }

    /// Set environment variables passed to discovered module processes.
    pub fn set_module_env(&mut self, env: BTreeMap<String, String>) {
        self.module_env = env;
        // Rebuild disk factories so later activations observe the updated environment.
        let updates: Vec<(String, PathBuf)> = self
            .entries
            .iter()
            .filter_map(|(id, entry)| {
                let origin = entry.origin.as_ref()?;
                let directory = origin.parent().map(Path::to_path_buf)?;
                Some((id.clone(), directory))
            })
            .collect();
        for (id, directory) in updates {
            self.factories.insert(
                id,
                Box::new(ProcessModuleFactory::with_env(
                    directory,
                    self.control_range,
                    self.module_env.clone(),
                )),
            );
        }
    }

    /// Install a built-in manifest without touching disk; state stays `Discovered` until used.
    pub fn install_manifest(
        &mut self,
        manifest: ModuleManifest,
        origin: Option<PathBuf>,
    ) -> Result<(), ProtocolError> {
        manifest.validate()?;
        if self.entries.contains_key(&manifest.id) {
            return Err(ProtocolError::new(
                ErrorCode::Conflict,
                format!("duplicate module id `{}`", manifest.id),
            ));
        }
        let compatible = manifest.negotiate_protocol(&self.control_range).is_ok();
        let (state, reason, failure_code) = if compatible {
            (ModuleState::Discovered, None, None)
        } else {
            (
                ModuleState::Incompatible,
                Some("manifest protocol range is incompatible with the control plane".to_owned()),
                Some(ErrorCode::Proto),
            )
        };
        self.entries.insert(
            manifest.id.clone(),
            Entry {
                manifest,
                origin,
                compatible,
                state,
                reason,
                failure_code,
                backend: None,
                descriptor: None,
                negotiated: None,
            },
        );
        Ok(())
    }

    /// Register a built-in module manifest and its factory.
    pub fn register_builtin(
        &mut self,
        manifest: ModuleManifest,
        factory: Box<dyn ModuleFactory>,
    ) -> Result<(), ProtocolError> {
        let id = manifest.id.clone();
        self.install_manifest(manifest, None)?;
        self.register_factory(id, factory);
        Ok(())
    }

    /// Scan `dir/<module>/module.toml` manifests and refresh registry state.
    pub fn discover_dir(&mut self, dir: &Path) -> Result<(), ProtocolError> {
        self.modules_dir = Some(dir.to_path_buf());
        self.refresh()
    }

    /// Re-scan the configured module directory, handling removals and upgrades.
    pub fn refresh(&mut self) -> Result<(), ProtocolError> {
        let Some(dir) = self.modules_dir.clone() else {
            return Ok(());
        };
        let mut discovered: Vec<(String, ModuleManifest, PathBuf)> = Vec::new();
        let mut seen = BTreeSet::new();
        let mut files = Vec::new();
        if dir.exists() {
            for entry in fs::read_dir(&dir).map_err(io_error)? {
                let entry = entry.map_err(io_error)?;
                let path = entry.path();
                if path.is_dir() {
                    let manifest_path = path.join("module.toml");
                    if manifest_path.is_file() {
                        files.push(manifest_path);
                    }
                }
            }
        }
        files.sort();
        for path in files {
            match ModuleManifest::parse_toml(&fs::read_to_string(&path).map_err(io_error)?) {
                Ok(manifest) => {
                    let id = manifest.id.clone();
                    if !seen.insert(id.clone()) {
                        self.issue(
                            Some(id.clone()),
                            ErrorCode::Conflict,
                            format!("duplicate module identity `{id}` in `{}`", path.display()),
                        );
                    } else {
                        discovered.push((id, manifest, path));
                    }
                }
                Err(error) => {
                    let raw = fs::read_to_string(&path).unwrap_or_default();
                    let module_id = toml::from_str::<toml::Value>(&raw).ok().and_then(|value| {
                        value
                            .get("id")
                            .and_then(toml::Value::as_str)
                            .map(str::to_owned)
                    });
                    self.issue(module_id, error.code, error.message);
                }
            }
        }

        // Handle removal of disk-backed entries.
        let removed: Vec<String> = self
            .entries
            .iter()
            .filter(|(id, entry)| entry.origin.is_some() && !seen.contains(*id))
            .map(|(id, _)| id.clone())
            .collect();
        for id in removed {
            self.entries.remove(&id);
            self.emit(&id, "removed");
            self.mark_dependents_incompatible(&id);
        }

        // Update existing or install new disk manifests in discovery-path order.
        for (id, manifest, path) in discovered {
            let Some(existing) = self.entries.get(&id) else {
                let conflict = self.conflicts_with_existing(&manifest);
                if conflict {
                    self.issue(
                        Some(id.clone()),
                        ErrorCode::Conflict,
                        format!("module `{id}` conflicts with existing identity/ownership"),
                    );
                }
                let protocol_ok = manifest.negotiate_protocol(&self.control_range).is_ok();
                let compatible = protocol_ok && !conflict;
                let (state, reason, failure_code) = if !protocol_ok {
                    (
                        ModuleState::Incompatible,
                        Some(
                            "manifest protocol range is incompatible with the control plane"
                                .to_owned(),
                        ),
                        Some(ErrorCode::Proto),
                    )
                } else if conflict {
                    (
                        ModuleState::Incompatible,
                        Some("duplicate identity or class ownership conflict".to_owned()),
                        Some(ErrorCode::Conflict),
                    )
                } else {
                    (ModuleState::Discovered, None, None)
                };
                let directory = path
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| PathBuf::from("."));
                self.entries.insert(
                    id.clone(),
                    Entry {
                        manifest,
                        origin: Some(path),
                        compatible,
                        state,
                        reason,
                        failure_code,
                        backend: None,
                        descriptor: None,
                        negotiated: None,
                    },
                );
                if !self.factories.contains_key(&id) {
                    self.factories.insert(
                        id.clone(),
                        Box::new(ProcessModuleFactory::with_env(
                            directory,
                            self.control_range,
                            self.module_env.clone(),
                        )),
                    );
                }
                self.emit(&id, state_name(state));
                continue;
            };
            if existing.origin.as_ref() != Some(&path) {
                self.issue(
                    Some(id.clone()),
                    ErrorCode::Conflict,
                    format!("module id `{id}` already owned by another package"),
                );
                continue;
            }
            if existing.manifest == manifest {
                continue;
            }
            let active = existing.state == ModuleState::Active;
            if active {
                match self.try_upgrade(&manifest) {
                    Ok((backend, descriptor, negotiated)) => {
                        if let Some(entry) = self.entries.get_mut(&id) {
                            entry.manifest = manifest;
                            entry.origin = Some(path);
                            entry.compatible = true;
                            entry.state = ModuleState::Active;
                            entry.reason = None;
                            entry.failure_code = None;
                            entry.backend = Some(backend);
                            entry.descriptor = Some(descriptor);
                            entry.negotiated = Some(negotiated);
                        }
                        self.emit(&id, "active");
                    }
                    Err(error) => {
                        self.issue(
                            Some(id.clone()),
                            error.code,
                            format!("upgrade rejected, previous version kept: {}", error.message),
                        );
                    }
                }
            } else {
                self.replace_manifest(&id, manifest, path);
            }
        }
        self.validate_extensions();
        Ok(())
    }

    /// All discovery/upgrade issues.
    pub fn issues(&self) -> &[DiscoveryIssue] {
        &self.issues
    }

    /// Emitted registry events in monotonic sequence order.
    pub fn events(&self) -> &[EventNotification] {
        &self.events
    }

    /// Manifest-only catalog; never creates module backends.
    pub fn catalog(&self) -> Catalog {
        let mut modules = Vec::new();
        let mut extensions = Vec::new();
        for entry in self.entries.values() {
            let manifest = &entry.manifest;
            match manifest.kind {
                ModuleKind::Class => {
                    let class = manifest.class.clone().unwrap_or_default();
                    let category = category_descriptor(&manifest.category);
                    let attached: Vec<String> = self
                        .entries
                        .values()
                        .filter(|candidate| {
                            candidate.manifest.kind == ModuleKind::Extension
                                && candidate.manifest.target_class.as_deref()
                                    == Some(class.as_str())
                        })
                        .map(|candidate| candidate.manifest.id.clone())
                        .collect();
                    modules.push(ModuleSummary {
                        id: manifest.id.clone(),
                        kind: ModuleKind::Class,
                        class,
                        title: manifest.title.clone(),
                        category: category.id.to_owned(),
                        navigation: Navigation {
                            category_title: category.title.to_owned(),
                            order: manifest.navigation_order,
                        },
                        version: manifest.version.clone(),
                        disabled: manifest.disabled,
                        protocol: manifest.protocol,
                        state: entry.state,
                        compatible: entry.compatible,
                        extensions: attached,
                        pages: manifest.pages.clone(),
                        capability_meta: manifest.capability_meta.clone(),
                    });
                }
                ModuleKind::Extension => extensions.push(ExtensionSummary {
                    id: manifest.id.clone(),
                    target_class: manifest.target_class.clone(),
                    target_category: manifest
                        .target_category
                        .as_deref()
                        .map(|category| category_descriptor(category).id.to_owned()),
                    category: category_descriptor(&manifest.category).id.to_owned(),
                    own_class: manifest.own_class.clone(),
                    state: entry.state,
                }),
            }
        }
        Catalog {
            modules,
            extensions,
        }
    }

    /// Registry/module health without activating discovered modules.
    pub fn health(&self) -> Vec<ModuleHealth> {
        self.entries
            .values()
            .map(|entry| ModuleHealth {
                module: Some(entry.manifest.id.clone()),
                state: state_name(entry.state).to_owned(),
                reason: entry.reason.clone(),
            })
            .collect()
    }

    /// State of one module.
    pub fn module_state(&self, module_id: &str) -> Option<ModuleState> {
        self.entries.get(module_id).map(|entry| entry.state)
    }

    /// Manifest of one installed module.
    pub fn manifest(&self, module_id: &str) -> Option<&ModuleManifest> {
        self.entries.get(module_id).map(|entry| &entry.manifest)
    }

    /// Module id owning `class`, if any (preferring a compatible owner).
    pub fn module_id_for_class(&self, class: &str) -> Option<&str> {
        self.entries
            .values()
            .find(|entry| {
                entry.compatible
                    && entry.manifest.kind == ModuleKind::Class
                    && entry.manifest.class.as_deref() == Some(class)
            })
            .or_else(|| {
                self.entries.values().find(|entry| {
                    entry.manifest.kind == ModuleKind::Class
                        && entry.manifest.class.as_deref() == Some(class)
                })
            })
            .or_else(|| {
                self.entries.values().find(|entry| {
                    entry.compatible
                        && entry.manifest.kind == ModuleKind::Extension
                        && entry.manifest.own_class.as_deref() == Some(class)
                })
            })
            .or_else(|| {
                self.entries.values().find(|entry| {
                    entry.manifest.kind == ModuleKind::Extension
                        && entry.manifest.own_class.as_deref() == Some(class)
                })
            })
            .map(|entry| entry.manifest.id.as_str())
    }

    /// Class identity a module owns, or its module id for a stateless extension.
    fn owned_class(manifest: &ModuleManifest) -> String {
        match manifest.kind {
            ModuleKind::Class => manifest.class.clone().unwrap_or_default(),
            ModuleKind::Extension => manifest
                .own_class
                .clone()
                .unwrap_or_else(|| manifest.id.clone()),
        }
    }

    /// Activate one module, activating declared dependencies first.
    pub fn activate(&mut self, module_id: &str) -> Result<ModuleState, ProtocolError> {
        let mut visiting = BTreeSet::new();
        self.activate_inner(module_id, &mut visiting)
    }

    /// Deactivate/stop one module and drop its backend.
    pub fn deactivate(&mut self, module_id: &str) -> Result<ModuleState, ProtocolError> {
        let entry = self.entries.get_mut(module_id).ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("module `{module_id}` is not installed"),
            )
        })?;
        entry.backend = None;
        entry.descriptor = None;
        entry.negotiated = None;
        entry.state = ModuleState::Stopped;
        entry.reason = None;
        self.emit(module_id, "stopped");
        Ok(ModuleState::Stopped)
    }

    /// Mark a module crashed: invalidate its backend and publish a failed state.
    pub fn crash(&mut self, module_id: &str) -> Result<(), ProtocolError> {
        let entry = self.entries.get_mut(module_id).ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("module `{module_id}` is not installed"),
            )
        })?;
        entry.backend = None;
        entry.descriptor = None;
        entry.negotiated = None;
        entry.state = ModuleState::Failed;
        entry.reason = Some("module crashed".to_owned());
        entry.failure_code = Some(ErrorCode::Unavailable);
        self.emit(module_id, "failed");
        Ok(())
    }

    /// Ensure the module owning `class` is active and return its descriptor.
    pub fn describe_class(&mut self, class: &str) -> Result<ClassDescriptor, ProtocolError> {
        let module_id = self
            .module_id_for_class(class)
            .ok_or_else(|| {
                ProtocolError::new(
                    ErrorCode::Unavailable,
                    format!("class `{class}` is not installed"),
                )
            })?
            .to_owned();
        self.activate(&module_id)?;
        self.active_descriptor_for_class(class)
    }

    /// Return the active descriptor for a class without activating it.
    pub fn active_descriptor_for_class(
        &self,
        class: &str,
    ) -> Result<ClassDescriptor, ProtocolError> {
        let entry = self.class_entry(class)?;
        if entry.state != ModuleState::Active {
            return Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("class `{class}` is not active"),
            ));
        }
        entry.descriptor.clone().ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("class `{class}` descriptor is unavailable"),
            )
        })
    }

    /// Find the owner class and descriptor of an active capability.
    pub fn capability(&self, capability_id: &str) -> Option<(String, CapabilityDescriptor)> {
        for entry in self.entries.values() {
            if entry.state != ModuleState::Active {
                continue;
            }
            let Some(descriptor) = &entry.descriptor else {
                continue;
            };
            if let Some(capability) = descriptor
                .capabilities
                .iter()
                .find(|capability| capability.id == capability_id)
            {
                return Some((descriptor.id.clone(), capability.clone()));
            }
        }
        None
    }

    /// All capabilities of active classes, paired with their owner class id.
    pub fn active_capabilities(&self) -> Vec<(String, CapabilityDescriptor)> {
        let mut capabilities = Vec::new();
        for entry in self.entries.values() {
            if entry.state != ModuleState::Active {
                continue;
            }
            let Some(descriptor) = &entry.descriptor else {
                continue;
            };
            for capability in &descriptor.capabilities {
                capabilities.push((descriptor.id.clone(), capability.clone()));
            }
        }
        capabilities
    }

    /// Probe one class, activating its module if needed.
    pub fn probe_class(&mut self, class: &str) -> Result<ProbeResult, ProtocolError> {
        self.ensure_class_active(class)?;
        let entry = self.class_entry_mut(class)?;
        entry.backend.as_mut().ok_or_else(not_active)?.probe()
    }

    /// Render one page view for a class draft.
    pub fn view_class(
        &mut self,
        class: &str,
        draft: &Value,
        page: &str,
    ) -> Result<View, ProtocolError> {
        self.ensure_class_active(class)?;
        let entry = self.class_entry_mut(class)?;
        entry
            .backend
            .as_mut()
            .ok_or_else(not_active)?
            .view(draft, page)
    }

    pub(crate) fn preview_class(
        &mut self,
        class: &str,
        session: &str,
        change: Option<(&str, &Value)>,
    ) -> Result<(), ProtocolError> {
        self.class_entry_mut(class)?
            .backend
            .as_mut()
            .ok_or_else(not_active)?
            .preview(session, change)
    }

    /// Validate arguments and invoke one capability on a class.
    pub fn invoke_class(
        &mut self,
        class: &str,
        draft: &mut Value,
        capability_id: &str,
        arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError> {
        self.ensure_class_active(class)?;
        let descriptor = self.active_descriptor_for_class(class)?;
        let capability = descriptor
            .capabilities
            .iter()
            .find(|capability| capability.id == capability_id)
            .ok_or_else(|| {
                ProtocolError::new(
                    ErrorCode::Unavailable,
                    format!("capability `{capability_id}` is not in class `{class}`"),
                )
                .with_class(class)
            })?;
        validate_arguments(&capability.schema, arguments)?;
        let entry = self.class_entry_mut(class)?;
        entry
            .backend
            .as_mut()
            .ok_or_else(not_active)?
            .invoke(draft, capability_id, arguments)
    }

    /// Validate a candidate draft.
    pub fn validate_class(
        &mut self,
        class: &str,
        draft: &Value,
    ) -> Result<ValidationResult, ProtocolError> {
        self.ensure_class_active(class)?;
        let entry = self.class_entry_mut(class)?;
        entry
            .backend
            .as_mut()
            .ok_or_else(not_active)?
            .validate(draft)
    }

    /// Ask a module backend to plan a candidate draft.
    pub fn plan_class(
        &mut self,
        class: &str,
        base: &ProbeResult,
        draft: &Value,
    ) -> Result<ModulePlan, ProtocolError> {
        self.ensure_class_active(class)?;
        let entry = self.class_entry_mut(class)?;
        entry
            .backend
            .as_mut()
            .ok_or_else(not_active)?
            .plan(base, draft)
    }

    /// Ask a module backend to prepare a transaction segment.
    pub fn prepare_class(
        &mut self,
        class: &str,
        draft: &Value,
        steps: &[PlanStep],
    ) -> Result<Value, ProtocolError> {
        self.ensure_class_active(class)?;
        let entry = self.class_entry_mut(class)?;
        entry
            .backend
            .as_mut()
            .ok_or_else(not_active)?
            .prepare(draft, steps)
    }

    /// Ask a module backend to apply a prepared segment.
    pub fn apply_class(
        &mut self,
        class: &str,
        draft: &Value,
        steps: &[PlanStep],
        prepared: &Value,
    ) -> Result<ModuleApplied, ProtocolError> {
        self.ensure_class_active(class)?;
        let entry = self.class_entry_mut(class)?;
        entry
            .backend
            .as_mut()
            .ok_or_else(not_active)?
            .apply(draft, steps, prepared)
    }

    /// Ask a module backend to compensate a prepared segment.
    pub fn compensate_class(&mut self, class: &str, prepared: &Value) -> Result<(), ProtocolError> {
        self.ensure_class_active(class)?;
        let entry = self.class_entry_mut(class)?;
        entry
            .backend
            .as_mut()
            .ok_or_else(not_active)?
            .compensate(prepared)
    }

    /// Ensure the module owning `class` is active.
    pub fn ensure_class_active(&mut self, class: &str) -> Result<(), ProtocolError> {
        let module_id = self
            .module_id_for_class(class)
            .ok_or_else(|| {
                ProtocolError::new(
                    ErrorCode::Unavailable,
                    format!("class `{class}` is not installed"),
                )
            })?
            .to_owned();
        self.activate(&module_id)?;
        Ok(())
    }

    fn activate_inner(
        &mut self,
        module_id: &str,
        visiting: &mut BTreeSet<String>,
    ) -> Result<ModuleState, ProtocolError> {
        if !visiting.insert(module_id.to_owned()) {
            return Err(ProtocolError::new(
                ErrorCode::Conflict,
                format!("circular module dependency involving `{module_id}`"),
            ));
        }
        let result = self.activate_inner_inner(module_id, visiting);
        visiting.remove(module_id);
        result
    }

    fn activate_inner_inner(
        &mut self,
        module_id: &str,
        visiting: &mut BTreeSet<String>,
    ) -> Result<ModuleState, ProtocolError> {
        let (state, kind, compatible, disabled, failure_code, reason, dependencies) = {
            let entry = self.entries.get(module_id).ok_or_else(|| {
                ProtocolError::new(
                    ErrorCode::Unavailable,
                    format!("module `{module_id}` is not installed"),
                )
            })?;
            (
                entry.state,
                entry.manifest.kind,
                entry.compatible,
                entry.manifest.disabled,
                entry.failure_code.unwrap_or(ErrorCode::Unavailable),
                entry.reason.clone(),
                entry
                    .manifest
                    .dependencies
                    .iter()
                    .map(|dependency| dependency.id.clone())
                    .collect::<Vec<_>>(),
            )
        };
        if disabled {
            return Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("module `{module_id}` is disabled"),
            ));
        }
        if state == ModuleState::Active {
            return Ok(ModuleState::Active);
        }
        if !compatible {
            return Err(ProtocolError::new(
                failure_code,
                reason.unwrap_or_else(|| format!("module `{module_id}` is incompatible")),
            ));
        }
        for dependency in dependencies {
            if dependency == module_id {
                return Err(ProtocolError::new(
                    ErrorCode::Conflict,
                    format!("module `{module_id}` depends on itself"),
                ));
            }
            self.activate_inner(&dependency, visiting)?;
        }
        let _ = kind;
        let manifest = self
            .entries
            .get(module_id)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Unavailable, "module disappeared"))?
            .manifest
            .clone();
        let negotiated = negotiate(&self.control_range, &manifest.protocol)?;
        let factory = self.factories.get(module_id).ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("no runtime factory registered for module `{module_id}`"),
            )
        })?;
        let backend = match factory.create(&manifest) {
            Ok(backend) => backend,
            Err(error) => {
                if let Some(entry) = self.entries.get_mut(module_id) {
                    entry.state = ModuleState::Failed;
                    entry.reason = Some(error.message.clone());
                    entry.failure_code = Some(error.code);
                }
                self.emit(module_id, "failed");
                return Err(error);
            }
        };
        let descriptor = backend.descriptor().inspect_err(|error| {
            if let Some(entry) = self.entries.get_mut(module_id) {
                entry.state = ModuleState::Failed;
                entry.reason = Some(error.message.clone());
                entry.failure_code = Some(error.code);
            }
        })?;
        let expected_class = Self::owned_class(&manifest);
        if descriptor.id != expected_class {
            let error = ProtocolError::new(
                ErrorCode::Proto,
                format!(
                    "module `{module_id}` descriptor class `{}` does not match manifest class `{expected_class}`",
                    descriptor.id
                ),
            );
            if let Some(entry) = self.entries.get_mut(module_id) {
                entry.state = ModuleState::Failed;
                entry.reason = Some(error.message.clone());
                entry.failure_code = Some(ErrorCode::Proto);
            }
            self.emit(module_id, "failed");
            return Err(error);
        }
        validate_class_descriptor(&descriptor)?;
        let entry = self
            .entries
            .get_mut(module_id)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Unavailable, "module disappeared"))?;
        entry.backend = Some(backend);
        entry.descriptor = Some(descriptor);
        entry.negotiated = Some(negotiated);
        entry.state = ModuleState::Active;
        entry.reason = None;
        entry.failure_code = None;
        self.emit(module_id, "active");
        Ok(ModuleState::Active)
    }

    fn try_upgrade(
        &self,
        manifest: &ModuleManifest,
    ) -> Result<(Box<dyn SetupModule>, ClassDescriptor, ProtocolVersion), ProtocolError> {
        manifest.validate()?;
        let negotiated = negotiate(&self.control_range, &manifest.protocol)?;
        let factory = self.factories.get(&manifest.id).ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("no runtime factory registered for module `{}`", manifest.id),
            )
        })?;
        let backend = factory.create(manifest)?;
        let descriptor = backend.descriptor()?;
        if descriptor.id != Self::owned_class(manifest) {
            return Err(ProtocolError::new(
                ErrorCode::Proto,
                "upgrade descriptor class does not match manifest class",
            ));
        }
        validate_class_descriptor(&descriptor)?;
        Ok((backend, descriptor, negotiated))
    }

    fn replace_manifest(&mut self, id: &str, manifest: ModuleManifest, path: PathBuf) {
        let compatible = manifest.negotiate_protocol(&self.control_range).is_ok();
        let conflict = self.conflicts_with_existing(&manifest);
        let directory = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let Some(entry) = self.entries.get_mut(id) else {
            return;
        };
        entry.manifest = manifest;
        entry.origin = Some(path);
        if !compatible {
            entry.compatible = false;
            entry.state = ModuleState::Incompatible;
            entry.reason = Some("manifest protocol range is incompatible".to_owned());
            entry.failure_code = Some(ErrorCode::Proto);
        } else if conflict {
            entry.compatible = false;
            entry.state = ModuleState::Incompatible;
            entry.reason = Some("duplicate identity or class ownership conflict".to_owned());
            entry.failure_code = Some(ErrorCode::Conflict);
        } else {
            entry.compatible = true;
            entry.state = ModuleState::Discovered;
            entry.reason = None;
            entry.failure_code = None;
        }
        entry.backend = None;
        entry.descriptor = None;
        entry.negotiated = None;
        if !self.factories.contains_key(id) {
            self.factories.insert(
                id.to_owned(),
                Box::new(ProcessModuleFactory::with_env(
                    directory,
                    self.control_range,
                    self.module_env.clone(),
                )),
            );
        }
    }

    fn conflicts_with_existing(&self, manifest: &ModuleManifest) -> bool {
        let claimed = |manifest: &ModuleManifest| -> Option<String> {
            match manifest.kind {
                ModuleKind::Class => manifest.class.clone(),
                ModuleKind::Extension => manifest.own_class.clone(),
            }
        };
        let Some(class) = claimed(manifest) else {
            return false;
        };
        self.entries.values().any(|entry| {
            entry.manifest.id != manifest.id
                && entry.compatible
                && claimed(&entry.manifest).as_deref() == Some(class.as_str())
        })
    }

    fn validate_extensions(&mut self) {
        let class_ids: BTreeSet<String> = self
            .entries
            .values()
            .filter(|entry| entry.manifest.kind == ModuleKind::Class && entry.compatible)
            .filter_map(|entry| entry.manifest.class.clone())
            .collect();
        let categories: BTreeSet<String> = self
            .entries
            .values()
            .filter(|entry| entry.manifest.kind == ModuleKind::Class && entry.compatible)
            .map(|entry| category_descriptor(&entry.manifest.category).id.to_owned())
            .collect();
        let mut updates = Vec::new();
        for (id, entry) in &self.entries {
            if entry.manifest.kind != ModuleKind::Extension {
                continue;
            }
            let target_ok = entry
                .manifest
                .target_class
                .as_ref()
                .is_none_or(|class| class_ids.contains(class))
                && entry
                    .manifest
                    .target_category
                    .as_deref()
                    .is_none_or(|category| categories.contains(category_descriptor(category).id));
            if !target_ok && entry.compatible {
                updates.push((id.clone(), false, ErrorCode::Unavailable));
            }
        }
        for (id, compatible, code) in updates {
            if let Some(entry) = self.entries.get_mut(&id) {
                entry.compatible = compatible;
                entry.state = ModuleState::Incompatible;
                entry.reason = Some("extension target class/category is not installed".to_owned());
                entry.failure_code = Some(code);
            }
        }
    }

    fn mark_dependents_incompatible(&mut self, removed_id: &str) {
        let mut updates = Vec::new();
        for (id, entry) in &self.entries {
            if entry
                .manifest
                .dependencies
                .iter()
                .any(|dependency| dependency.id == removed_id)
            {
                updates.push(id.clone());
            }
        }
        for id in updates {
            if let Some(entry) = self.entries.get_mut(&id) {
                entry.compatible = false;
                entry.state = ModuleState::Incompatible;
                entry.reason = Some(format!("dependency `{removed_id}` was removed"));
                entry.failure_code = Some(ErrorCode::Unavailable);
                entry.backend = None;
                entry.descriptor = None;
            }
            self.emit(&id, "incompatible");
        }
    }

    fn class_entry(&self, class: &str) -> Result<&Entry, ProtocolError> {
        let owner_id = self.module_id_for_class(class).ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("class `{class}` is not installed"),
            )
        })?;
        self.entries.get(owner_id).ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("class `{class}` is not installed"),
            )
        })
    }

    fn class_entry_mut(&mut self, class: &str) -> Result<&mut Entry, ProtocolError> {
        let owner_id = self
            .module_id_for_class(class)
            .map(str::to_owned)
            .ok_or_else(|| {
                ProtocolError::new(
                    ErrorCode::Unavailable,
                    format!("class `{class}` is not installed"),
                )
            })?;
        self.entries.get_mut(&owner_id).ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("class `{class}` is not installed"),
            )
        })
    }

    fn issue(&mut self, module_id: Option<String>, code: ErrorCode, message: String) {
        self.issues.push(DiscoveryIssue {
            module_id,
            code,
            message,
        });
    }

    fn emit(&mut self, id: &str, state: &str) {
        self.sequence += 1;
        self.events.push(EventNotification {
            topic: EventTopic::RegistryChanged,
            id: id.to_owned(),
            state: state.to_owned(),
            sequence: Some(self.sequence),
        });
    }
}

fn not_active() -> ProtocolError {
    ProtocolError::new(ErrorCode::Unavailable, "module backend is not active")
}

fn io_error(error: std::io::Error) -> ProtocolError {
    ProtocolError::new(ErrorCode::Usage, format!("module discovery error: {error}"))
}

fn state_name(state: ModuleState) -> &'static str {
    match state {
        ModuleState::Discovered => "discovered",
        ModuleState::Activating => "activating",
        ModuleState::Active => "active",
        ModuleState::Degraded => "degraded",
        ModuleState::Incompatible => "incompatible",
        ModuleState::Failed => "failed",
        ModuleState::Stopping => "stopping",
        ModuleState::Stopped => "stopped",
    }
}

#[cfg(test)]
#[path = "table_ut.rs"]
mod tests;
