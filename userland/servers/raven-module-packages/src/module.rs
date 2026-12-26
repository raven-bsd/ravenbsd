// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Package and repository administration through the RPX inspection/plan/apply/checkpoint
//! contract. When RPX is not present the live backend reports that honestly and all mutations
//! fail closed.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use raven_setup::catalog::{CapabilityDescriptor, CapabilityKind, ClassDescriptor};
use raven_setup::registry::{ModuleApplied, ModulePlan, SetupModule};
use raven_setup::sdk::view::{action_node, section_node, text_node};
use raven_setup::sdk::{DescriptorBuilder, ViewBuilder};
use raven_setup::session::{
    InvokeResult, PlanDiffEntry, PlanStep, ProbeResult, StateCategory, ValidationIssue,
    ValidationResult, View,
};
use raven_setup::transaction::TransactionSemantics;
use raven_setup::wire::{ErrorCode, ProtocolError};

use super::manifest::manifest;

/// One package record reported by RPX.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageInfo {
    /// Package name.
    pub name: String,
    /// Installed or available version.
    pub version: String,
    /// Target architecture.
    pub arch: String,
    /// Whether the package is installed in the accepted generation.
    pub installed: bool,
    /// Lifecycle state (`installed`, `available`, `removed`, `upgrading`).
    pub lifecycle: String,
    /// Trust state (`trusted`, `signed`, `untrusted`, `revoked`).
    pub trust: String,
    /// Accepted generation holding the package, when installed.
    pub generation: Option<u64>,
    /// Namespaced module id for RPX module packages.
    pub module_id: Option<String>,
}

/// One repository record reported by RPX.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepositoryInfo {
    /// Repository name.
    pub name: String,
    /// Repository URL or local mirror URI.
    pub url: String,
    /// Whether the repository is enabled.
    pub enabled: bool,
    /// Trust state (`trusted`, `signed`, `untrusted`, `revoked`).
    pub trust: String,
    /// Resolution priority.
    pub priority: i32,
}

/// RPX generation/checkpoint state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenerationInfo {
    /// Current accepted generation.
    pub current: Option<u64>,
    /// Projection last accepted generation.
    pub accepted: Option<u64>,
    /// Available retained generations.
    pub available: Vec<u64>,
}

/// One installed-module projection entry derived from the accepted RPX generation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleProjection {
    /// Module id.
    pub module_id: String,
    /// Class owned by the module, when any.
    pub class: Option<String>,
    /// Module version.
    pub version: String,
    /// Generation holding the module payload.
    pub generation: u64,
    /// Logical manifest path in the generation view.
    pub manifest_path: String,
}

/// Complete observed RPX package state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackagesState {
    /// Whether an RPX package authority is present and its helper API is usable.
    pub available: bool,
    /// Authority source (`rpx-helper` or `unavailable`).
    pub source: String,
    /// Human-readable diagnostic, especially when unavailable.
    pub detail: Option<String>,
    /// Packages reported by RPX.
    pub packages: Vec<PackageInfo>,
    /// Repositories reported by RPX.
    pub repositories: Vec<RepositoryInfo>,
    /// Generation/checkpoint state.
    pub generation: GenerationInfo,
    /// Installed-module projection.
    pub modules: Vec<ModuleProjection>,
}

impl PackagesState {
    fn unavailable(detail: impl Into<String>) -> Self {
        Self {
            available: false,
            source: "unavailable".to_owned(),
            detail: Some(detail.into()),
            packages: Vec::new(),
            repositories: Vec::new(),
            generation: GenerationInfo::default(),
            modules: Vec::new(),
        }
    }
}

/// Repository specification used by a request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepositorySpec {
    /// Repository name.
    pub name: String,
    /// Repository URI.
    pub url: String,
    /// Requested trust classification.
    #[serde(default = "default_trust")]
    pub trust: String,
}

fn default_trust() -> String {
    "signed".to_owned()
}

/// Package/repository operation request sent to the RPX authority.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageRequest {
    /// Operation name.
    pub operation: String,
    /// Package name for package operations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// Optional version selector.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Repository spec for `repo_add`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<RepositorySpec>,
    /// Repository name for `repo_remove`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_name: Option<String>,
    /// Target generation for `rollback`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    /// Explicit configuration purge for `remove` (defaults to preserving configuration).
    #[serde(default)]
    pub purge_config: bool,
}

/// RPX plan result bound to a generation and checkpoint token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackagePlanInfo {
    /// Accepted generation the plan was computed from.
    pub generation_before: u64,
    /// Opaque checkpoint token returned by RPX.
    pub checkpoint: String,
    /// Human-readable planned changes.
    pub changes: Vec<String>,
    /// Whether the plan affects an installed module projection.
    pub module_projection_refresh: bool,
}

/// RPX apply result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageApplyInfo {
    /// New accepted generation.
    pub generation_after: u64,
    /// Whether the accepted projection was refreshed after the checkpoint.
    pub projection_refreshed: bool,
    /// Optional diagnostic message.
    pub message: Option<String>,
}

/// Packages backend contract mirroring the real RPX helper API.
pub trait PackagesBackend: Send {
    /// Inspect packages, repositories, generations and module projection.
    fn inspect(&self) -> Result<PackagesState, ProtocolError>;
    /// Compute a side-effect-free RPX plan/checkpoint.
    fn plan(&self, request: &PackageRequest) -> Result<PackagePlanInfo, ProtocolError>;
    /// Apply a previously planned request against the accepted generation/checkpoint.
    fn apply(
        &mut self,
        request: &PackageRequest,
        expected_generation: u64,
        checkpoint: &str,
    ) -> Result<PackageApplyInfo, ProtocolError>;
    /// Capture a compensation snapshot.
    fn snapshot(&self) -> Result<Value, ProtocolError>;
    /// Restore a compensation snapshot.
    fn restore(&mut self, snapshot: &Value) -> Result<(), ProtocolError>;
}

/// Live backend that probes for the RPX binary/helper API and fails closed when absent.
#[derive(Clone, Debug)]
pub struct LivePackagesBackend {
    rpx_candidates: Vec<PathBuf>,
    helper_socket: PathBuf,
}

impl LivePackagesBackend {
    /// Production backend probing `/usr/bin/rpx`, `/usr/bin/rpx` and `/run/rpx/helper.sock`.
    pub fn new() -> Self {
        let mut rpx_candidates = Vec::new();
        if let Some(binary) = std::env::var_os("RAVEN_RPX_BIN") {
            rpx_candidates.push(PathBuf::from(binary));
        }
        rpx_candidates.push(PathBuf::from("/usr/bin/rpx"));
        rpx_candidates.push(PathBuf::from("/usr/bin/rpx"));
        let helper_socket = std::env::var_os("RAVEN_RPX_HELPER_SOCK")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/run/rpx/helper.sock"));
        Self {
            rpx_candidates,
            helper_socket,
        }
    }

    /// Construct with explicit paths for tests.
    pub fn at(rpx_candidates: Vec<PathBuf>, helper_socket: impl Into<PathBuf>) -> Self {
        Self {
            rpx_candidates,
            helper_socket: helper_socket.into(),
        }
    }

    fn rpx_binary(&self) -> Option<&Path> {
        self.rpx_candidates
            .iter()
            .find(|path| path.is_file())
            .map(PathBuf::as_path)
    }
}

impl Default for LivePackagesBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl PackagesBackend for LivePackagesBackend {
    fn inspect(&self) -> Result<PackagesState, ProtocolError> {
        let binary = self.rpx_binary();
        let socket = self.helper_socket.is_file();
        match (binary, socket) {
            (None, false) => Ok(PackagesState::unavailable(
                "RPX package authority is absent: no rpx binary found and no helper socket exists",
            )),
            (Some(_), false) => Ok(PackagesState::unavailable(
                "rpx binary exists but the RPX helper JSON API socket is absent",
            )),
            (None, true) => Ok(PackagesState::unavailable(
                "RPX helper socket exists but the rpx binary is absent",
            )),
            (Some(binary), true) => Ok(PackagesState::unavailable(format!(
                "RPX helper protocol at {} (binary {}) is not implemented in this product revision",
                self.helper_socket.display(),
                binary.display()
            ))),
        }
    }

    fn plan(&self, _request: &PackageRequest) -> Result<PackagePlanInfo, ProtocolError> {
        Err(ProtocolError::new(
            ErrorCode::Unsupported,
            "RPX plan/checkpoint API is unavailable: no real RPX helper is present",
        ))
    }

    fn apply(
        &mut self,
        _request: &PackageRequest,
        _expected_generation: u64,
        _checkpoint: &str,
    ) -> Result<PackageApplyInfo, ProtocolError> {
        Err(ProtocolError::new(
            ErrorCode::Unsupported,
            "RPX apply/checkpoint API is unavailable: no real RPX helper is present",
        ))
    }

    fn snapshot(&self) -> Result<Value, ProtocolError> {
        let state = self.inspect()?;
        Ok(json!({"generation": state.generation.current, "packages": state.packages}))
    }

    fn restore(&mut self, _snapshot: &Value) -> Result<(), ProtocolError> {
        Err(ProtocolError::new(
            ErrorCode::Unsupported,
            "RPX rollback is unavailable: no real RPX helper is present",
        ))
    }
}

/// Packages module implementation.
pub struct PackagesModule {
    backend: Box<dyn PackagesBackend>,
}

impl PackagesModule {
    /// Construct with an explicit backend.
    pub fn new(backend: impl PackagesBackend + 'static) -> Self {
        Self {
            backend: Box::new(backend),
        }
    }

    /// Construct the live module.
    pub fn live() -> Self {
        Self::new(LivePackagesBackend::new())
    }

    fn descriptor_inner() -> Result<ClassDescriptor, ProtocolError> {
        let manifest = manifest();
        let inspect = CapabilityDescriptor {
            id: "packages.inspect".to_owned(),
            kind: CapabilityKind::Query,
            summary: "Inspect packages, repositories, generations and module projection".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {
                    "lifecycle": {"type": "string"},
                    "trust": {"type": "string"}
                },
                "additionalProperties": false
            }),
            semantics: None,
            confirmed_commit: None,
        };
        let action = CapabilityDescriptor {
            id: "packages.action".to_owned(),
            kind: CapabilityKind::Mutation,
            summary: "Stage an RPX package/repository/module-intent operation".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {
                    "operation": {
                        "type": "string",
                        "enum": [
                            "install", "remove", "upgrade", "rollback", "refresh",
                            "repo_add", "repo_remove"
                        ]
                    },
                    "package": {"type": "string"},
                    "version": {"type": "string"},
                    "repository": {
                        "type": "object",
                        "properties": {
                            "name": {"type": "string"},
                            "url": {"type": "string"},
                            "trust": {"type": "string"}
                        },
                        "required": ["name", "url"],
                        "additionalProperties": false
                    },
                    "repository_name": {"type": "string"},
                    "generation": {"type": "integer", "minimum": 1},
                    "purge_config": {"type": "boolean"}
                },
                "required": ["operation"],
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
            .page("packages", "Packages", 10)?
            .page("repositories", "Repositories", 20)?
            .capability(inspect)?
            .capability(action)
            .map(|builder| builder.build())
    }

    fn persistent_from_state(state: &PackagesState) -> Value {
        json!({
            "available": state.available,
            "source": state.source,
            "detail": state.detail,
            "packages": state.packages,
            "repositories": state.repositories,
            "generation": state.generation,
            "modules": state.modules,
            "action": null
        })
    }

    fn parse_request(arguments: &Value) -> Result<PackageRequest, ProtocolError> {
        let object = arguments.as_object().ok_or_else(|| {
            ProtocolError::new(ErrorCode::Validation, "package arguments must be an object")
        })?;
        for key in object.keys() {
            if !matches!(
                key.as_str(),
                "operation"
                    | "package"
                    | "version"
                    | "repository"
                    | "repository_name"
                    | "generation"
                    | "purge_config"
            ) {
                return Err(ProtocolError::new(
                    ErrorCode::Validation,
                    format!("unknown package request field `{key}`"),
                ));
            }
        }
        let operation = object
            .get("operation")
            .and_then(Value::as_str)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "operation is required"))?
            .to_owned();
        let optional_string = |field: &str| -> Result<Option<String>, ProtocolError> {
            match object.get(field) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(text)) if !text.trim().is_empty() => Ok(Some(text.clone())),
                Some(_) => Err(ProtocolError::new(
                    ErrorCode::Validation,
                    format!("`{field}` must be a non-empty string"),
                )),
            }
        };
        let package = optional_string("package")?;
        let version = optional_string("version")?;
        let repository_name = optional_string("repository_name")?;
        let generation = match object.get("generation") {
            None | Some(Value::Null) => None,
            Some(value) => Some(value.as_u64().filter(|value| *value >= 1).ok_or_else(|| {
                ProtocolError::new(
                    ErrorCode::Validation,
                    "generation must be a positive integer",
                )
            })?),
        };
        let purge_config = match object.get("purge_config") {
            None => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => {
                return Err(ProtocolError::new(
                    ErrorCode::Validation,
                    "purge_config must be boolean",
                ));
            }
        };
        let repository = match object.get("repository") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let repo = value.as_object().ok_or_else(|| {
                    ProtocolError::new(ErrorCode::Validation, "repository must be an object")
                })?;
                for key in repo.keys() {
                    if !matches!(key.as_str(), "name" | "url" | "trust") {
                        return Err(ProtocolError::new(
                            ErrorCode::Validation,
                            format!("unknown repository field `{key}`"),
                        ));
                    }
                }
                let name = repo
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| {
                        ProtocolError::new(ErrorCode::Validation, "repository.name is required")
                    })?
                    .to_owned();
                let url = repo
                    .get("url")
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| {
                        ProtocolError::new(ErrorCode::Validation, "repository.url is required")
                    })?
                    .to_owned();
                let trust = repo
                    .get("trust")
                    .and_then(Value::as_str)
                    .unwrap_or("signed")
                    .to_owned();
                if !matches!(trust.as_str(), "trusted" | "signed" | "untrusted") {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        format!("unsupported repository trust `{trust}`"),
                    ));
                }
                Some(RepositorySpec { name, url, trust })
            }
        };
        let request = PackageRequest {
            operation: operation.clone(),
            package,
            version: version.clone(),
            repository: repository.clone(),
            repository_name: repository_name.clone(),
            generation,
            purge_config,
        };
        match operation.as_str() {
            "install" | "upgrade" | "remove" => {
                if request.package.is_none() {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        format!("`{operation}` requires a package name"),
                    ));
                }
                if operation != "remove" && request.version.is_some() {
                    // version selector is accepted for install/upgrade as an optional pin
                }
            }
            "rollback" => {
                if generation.is_none() {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        "rollback requires a target generation",
                    ));
                }
                if request.package.is_some() {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        "rollback is generation-wide and does not take a package name",
                    ));
                }
            }
            "refresh" => {}
            "repo_add" => {
                if request.repository.is_none() {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        "repo_add requires a repository object",
                    ));
                }
            }
            "repo_remove" => {
                if request.repository_name.is_none() {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        "repo_remove requires repository_name",
                    ));
                }
            }
            other => {
                return Err(ProtocolError::new(
                    ErrorCode::Validation,
                    format!("unknown package operation `{other}`"),
                ));
            }
        }
        Ok(request)
    }

    fn draft_request(draft: &Value) -> Option<&Value> {
        draft.get("action").filter(|value| !value.is_null())
    }
}

impl SetupModule for PackagesModule {
    fn descriptor(&self) -> Result<ClassDescriptor, ProtocolError> {
        Self::descriptor_inner()
    }

    fn probe(&self) -> Result<ProbeResult, ProtocolError> {
        let state = self.backend.inspect()?;
        let persistent = Self::persistent_from_state(&state);
        Ok(ProbeResult {
            class: "packages".to_owned(),
            revision: revision_for(&persistent),
            state_model: vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ],
            observed: persistent.clone(),
            running: persistent.clone(),
            persistent,
            differences: Vec::new(),
            updated_at: timestamp(),
        })
    }

    fn view(&self, draft: &Value, page: &str) -> Result<View, ProtocolError> {
        let state = self.backend.inspect()?;
        let (title, mut children) = match page {
            "packages" => {
                let mut children = Vec::new();
                if !state.available {
                    children.push(text_node(
                        "packages_unavailable",
                        "RPX",
                        json!(format!(
                            "unavailable: {}",
                            state.detail.as_deref().unwrap_or("RPX helper is absent")
                        )),
                    )?);
                }
                for (index, package) in state.packages.iter().enumerate() {
                    children.push(text_node(
                        format!("package_{index}"),
                        package.name.clone(),
                        json!(format!(
                            "version={} installed={} lifecycle={} trust={} generation={}",
                            package.version,
                            package.installed,
                            package.lifecycle,
                            package.trust,
                            package
                                .generation
                                .map(|value| value.to_string())
                                .unwrap_or_else(|| "-".to_owned())
                        )),
                    )?);
                }
                ("Software > Packages", children)
            }
            "repositories" => {
                let mut children = Vec::new();
                if !state.available {
                    children.push(text_node(
                        "repositories_unavailable",
                        "RPX",
                        json!(format!(
                            "unavailable: {}",
                            state.detail.as_deref().unwrap_or("RPX helper is absent")
                        )),
                    )?);
                }
                for (index, repository) in state.repositories.iter().enumerate() {
                    children.push(text_node(
                        format!("repository_{index}"),
                        repository.name.clone(),
                        json!(format!(
                            "url={} enabled={} trust={} priority={}",
                            repository.url,
                            repository.enabled,
                            repository.trust,
                            repository.priority
                        )),
                    )?);
                }
                ("Software > Repositories", children)
            }
            other => {
                return Err(ProtocolError::new(
                    ErrorCode::Unavailable,
                    format!("unknown packages page `{other}`"),
                ));
            }
        };
        if let Some(action) = Self::draft_request(draft) {
            children.push(action_node(
                "packages_apply_action",
                "Apply package action",
                "packages.action",
                Some(action.clone()),
            )?);
        }
        let section = section_node("packages_section", title, children)?;
        Ok(ViewBuilder::new(title).push(section)?.build())
    }

    fn invoke(
        &mut self,
        draft: &mut Value,
        capability: &str,
        arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError> {
        match capability {
            "packages.inspect" => {
                let object = arguments.as_object().ok_or_else(|| {
                    ProtocolError::new(ErrorCode::Validation, "inspect arguments must be an object")
                })?;
                for key in object.keys() {
                    if !matches!(key.as_str(), "lifecycle" | "trust") {
                        return Err(ProtocolError::new(
                            ErrorCode::Validation,
                            format!("unknown packages.inspect filter `{key}`"),
                        ));
                    }
                }
                let lifecycle = object.get("lifecycle").and_then(Value::as_str);
                let trust = object.get("trust").and_then(Value::as_str);
                let mut state = self.backend.inspect()?;
                if let Some(lifecycle) = lifecycle {
                    state
                        .packages
                        .retain(|package| package.lifecycle == lifecycle);
                }
                if let Some(trust) = trust {
                    state.packages.retain(|package| package.trust == trust);
                    state
                        .repositories
                        .retain(|repository| repository.trust == trust);
                }
                Ok(InvokeResult::query(serde_json::to_value(&state).map_err(
                    |error| {
                        ProtocolError::new(
                            ErrorCode::Operation,
                            format!("packages inspect: {error}"),
                        )
                    },
                )?))
            }
            "packages.action" => {
                let request = Self::parse_request(arguments)?;
                self.backend.plan(&request)?;
                if !draft.is_object() {
                    *draft = Self::persistent_from_state(&self.backend.inspect()?);
                }
                if let Some(object) = draft.as_object_mut() {
                    object.insert("action".to_owned(), arguments.clone());
                }
                Ok(InvokeResult::mutation("draft"))
            }
            _ => Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown packages capability `{capability}`"),
            )),
        }
    }

    fn validate(&self, draft: &Value) -> Result<ValidationResult, ProtocolError> {
        let Some(action) = Self::draft_request(draft) else {
            return Ok(ValidationResult {
                valid: true,
                errors: Vec::new(),
                warnings: Vec::new(),
                draft_revision: "draft".to_owned(),
            });
        };
        match Self::parse_request(action) {
            Ok(request) => match self.backend.plan(&request) {
                Ok(_) => Ok(ValidationResult {
                    valid: true,
                    errors: Vec::new(),
                    warnings: Vec::new(),
                    draft_revision: "draft".to_owned(),
                }),
                Err(error) => Ok(ValidationResult {
                    valid: false,
                    errors: vec![ValidationIssue {
                        path: Some("action".to_owned()),
                        code: Some(error.code.as_str().to_owned()),
                        message: error.message,
                    }],
                    warnings: Vec::new(),
                    draft_revision: "draft".to_owned(),
                }),
            },
            Err(error) => Ok(ValidationResult {
                valid: false,
                errors: vec![ValidationIssue {
                    path: Some("action".to_owned()),
                    code: Some("invalid".to_owned()),
                    message: error.message,
                }],
                warnings: Vec::new(),
                draft_revision: "draft".to_owned(),
            }),
        }
    }

    fn plan(&self, _base: &ProbeResult, draft: &Value) -> Result<ModulePlan, ProtocolError> {
        let Some(action) = Self::draft_request(draft) else {
            return Ok(ModulePlan {
                diff: Vec::new(),
                steps: Vec::new(),
                targets: Vec::new(),
                warnings: Vec::new(),
                semantics: TransactionSemantics::Atomic,
                confirmation: None,
            });
        };
        let request = Self::parse_request(action)?;
        let rpx_plan = self.backend.plan(&request)?;
        let mut warnings = vec![
            "RPX apply uses generation/checkpoint conflict detection and retains the previous generation for rollback".to_owned(),
        ];
        warnings.extend(rpx_plan.changes.iter().cloned());
        if rpx_plan.module_projection_refresh {
            warnings.push(
                "module package change refreshes the accepted installed-module projection"
                    .to_owned(),
            );
        }
        Ok(ModulePlan {
            diff: vec![PlanDiffEntry {
                target: format!("packages.{}", request.operation),
                action: request.operation.clone(),
                field: request.package.clone(),
                before: Some(json!({"generation": rpx_plan.generation_before})),
                after: Some(json!({
                    "request": action,
                    "generation_before": rpx_plan.generation_before,
                    "checkpoint": rpx_plan.checkpoint
                })),
                sensitive: false,
            }],
            steps: vec![PlanStep {
                step_id: format!("packages.{}", request.operation),
                owner: "raven-module-packages".to_owned(),
                target: format!(
                    "packages.{}",
                    request.package.as_deref().unwrap_or(&request.operation)
                ),
                action: request.operation.clone(),
                field: request.package.clone(),
                before: None,
                after: Some(action.clone()),
                sensitive: false,
                semantics: TransactionSemantics::Compensating,
                resources: vec!["rpx:generation".to_owned()],
                depends_on: Vec::new(),
            }],
            targets: vec!["rpx:generation".to_owned()],
            warnings,
            semantics: TransactionSemantics::Compensating,
            confirmation: None,
        })
    }

    fn prepare(&mut self, draft: &Value, _steps: &[PlanStep]) -> Result<Value, ProtocolError> {
        let Some(action) = Self::draft_request(draft) else {
            return Ok(Value::Null);
        };
        let request = Self::parse_request(action)?;
        let plan = self.backend.plan(&request)?;
        let snapshot = self.backend.snapshot()?;
        Ok(json!({
            "plan": plan,
            "snapshot": snapshot,
            "request": request,
        }))
    }

    fn apply(
        &mut self,
        draft: &Value,
        _steps: &[PlanStep],
        prepared: &Value,
    ) -> Result<ModuleApplied, ProtocolError> {
        let Some(action) = Self::draft_request(draft) else {
            return Ok(ModuleApplied {
                applied: true,
                message: None,
            });
        };
        let request = Self::parse_request(action)?;
        let plan: PackagePlanInfo = serde_json::from_value(
            prepared
                .get("plan")
                .cloned()
                .ok_or_else(|| ProtocolError::new(ErrorCode::Apply, "missing RPX plan token"))?,
        )
        .map_err(|error| ProtocolError::new(ErrorCode::Apply, error.to_string()))?;
        let result = self
            .backend
            .apply(&request, plan.generation_before, &plan.checkpoint)?;
        if !result.projection_refreshed
            && (plan.module_projection_refresh || request_affects_module(&request))
        {
            return Err(ProtocolError::new(
                ErrorCode::Apply,
                "RPX accepted generation did not refresh the installed-module projection",
            ));
        }
        Ok(ModuleApplied {
            applied: true,
            message: result.message,
        })
    }

    fn compensate(&mut self, prepared: &Value) -> Result<(), ProtocolError> {
        let snapshot = prepared
            .get("snapshot")
            .ok_or_else(|| ProtocolError::new(ErrorCode::Rollback, "missing RPX snapshot"))?;
        self.backend.restore(snapshot)
    }
}

fn request_affects_module(request: &PackageRequest) -> bool {
    matches!(request.operation.as_str(), "install" | "remove" | "upgrade")
        && request
            .package
            .as_deref()
            .is_some_and(|name| name.starts_with("raven-module-"))
}

fn revision_for(persistent: &Value) -> String {
    let text = serde_json::to_string(persistent).unwrap_or_default();
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("rev-{hash:016x}")
}

fn timestamp() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    format!("@{seconds}")
}

#[cfg(test)]
#[path = "module_ut.rs"]
mod tests;
