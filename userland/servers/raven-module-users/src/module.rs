// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Users & Groups management through the files-backed `raven-config` account database.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use raven_config::users::{
    AUTOLOGIN_FILE, Accounts, DEFAULT_SHELL, GROUP_FILE, PASSWD_FILE, SHADOW_FILE, UserAction,
    UserSpec,
};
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

/// One user account summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserSummary {
    /// Login name.
    pub name: String,
    /// User id.
    pub uid: u32,
    /// Primary group id.
    pub gid: u32,
    /// Gecos field.
    pub gecos: String,
    /// Home directory.
    pub home: String,
    /// Login shell.
    pub shell: String,
}

/// One group summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupSummary {
    /// Group name.
    pub name: String,
    /// Group id.
    pub gid: u32,
    /// Supplementary members.
    pub members: Vec<String>,
}

/// Account database summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsersState {
    /// Users.
    pub users: Vec<UserSummary>,
    /// Groups.
    pub groups: Vec<GroupSummary>,
    /// Autologin enabled.
    pub autologin_enabled: bool,
    /// Autologin user.
    pub autologin_user: String,
}

/// Users backend contract.
pub trait UsersBackend: Send {
    /// Load and validate current accounts.
    fn load(&self) -> Result<UsersState, ProtocolError>;
    /// Build one typed action from JSON arguments and current account defaults.
    fn build_action(&self, arguments: &Value) -> Result<UserAction, ProtocolError>;
    /// Validate one action without mutation.
    fn validate_action(&self, action: &UserAction) -> Result<(), ProtocolError>;
    /// Apply one action atomically.
    fn apply_action(&self, action: &UserAction) -> Result<(), ProtocolError>;
    /// Capture account-file contents for compensation.
    fn snapshot(&self) -> Result<Value, ProtocolError>;
    /// Restore account-file contents captured by `snapshot`.
    fn restore(&self, snapshot: &Value) -> Result<(), ProtocolError>;
}

/// Live file-backed users backend rooted at `/` or a test tree.
#[derive(Clone, Debug)]
pub struct LiveUsersBackend {
    root: PathBuf,
}

impl LiveUsersBackend {
    /// Production backend rooted at `/`.
    pub fn new() -> Self {
        Self {
            root: PathBuf::from("/"),
        }
    }

    /// Backend rooted at `root`.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }
}

impl Default for LiveUsersBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl UsersBackend for LiveUsersBackend {
    fn load(&self) -> Result<UsersState, ProtocolError> {
        let accounts = Accounts::load(&self.root).map_err(account_error)?;
        Ok(UsersState {
            users: accounts
                .users
                .iter()
                .map(|user| UserSummary {
                    name: user.name.clone(),
                    uid: user.uid,
                    gid: user.gid,
                    gecos: user.gecos.clone(),
                    home: user.home.clone(),
                    shell: user.shell.clone(),
                })
                .collect(),
            groups: accounts
                .groups
                .iter()
                .map(|group| GroupSummary {
                    name: group.name.clone(),
                    gid: group.gid,
                    members: group.members.clone(),
                })
                .collect(),
            autologin_enabled: accounts.autologin.enabled,
            autologin_user: accounts.autologin.user.clone(),
        })
    }

    fn build_action(&self, arguments: &Value) -> Result<UserAction, ProtocolError> {
        let object = arguments.as_object().ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::Validation,
                "user action arguments must be an object",
            )
        })?;
        for key in object.keys() {
            if !matches!(
                key.as_str(),
                "operation" | "name" | "uid" | "gid" | "home" | "shell" | "password" | "autologin"
            ) {
                return Err(ProtocolError::new(
                    ErrorCode::Validation,
                    format!("unknown user action field `{key}`"),
                ));
            }
        }
        let operation = object
            .get("operation")
            .and_then(Value::as_str)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "operation is required"))?;
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "name is required"))?
            .to_owned();
        let accounts = Accounts::load(&self.root).map_err(account_error)?;
        let optional_u32 = |field: &str| -> Result<Option<u32>, ProtocolError> {
            match object.get(field) {
                None => Ok(None),
                Some(value) => value
                    .as_u64()
                    .and_then(|number| u32::try_from(number).ok())
                    .map(Some)
                    .ok_or_else(|| {
                        ProtocolError::new(
                            ErrorCode::Validation,
                            format!("`{field}` must be an unsigned integer"),
                        )
                    }),
            }
        };
        let optional_string = |field: &str| -> Result<Option<String>, ProtocolError> {
            match object.get(field) {
                None => Ok(None),
                Some(value) => value
                    .as_str()
                    .map(|text| Some(text.to_owned()))
                    .ok_or_else(|| {
                        ProtocolError::new(
                            ErrorCode::Validation,
                            format!("`{field}` must be a string"),
                        )
                    }),
            }
        };
        let optional_bool = |field: &str| -> Result<Option<bool>, ProtocolError> {
            match object.get(field) {
                None => Ok(None),
                Some(value) => value.as_bool().map(Some).ok_or_else(|| {
                    ProtocolError::new(ErrorCode::Validation, format!("`{field}` must be boolean"))
                }),
            }
        };
        match operation {
            "delete" => Ok(UserAction::Delete { name }),
            "add" | "edit" => {
                let existing = if operation == "edit" {
                    Some(accounts.user(&name).cloned().ok_or_else(|| {
                        ProtocolError::new(
                            ErrorCode::Validation,
                            format!("user `{name}` does not exist"),
                        )
                    })?)
                } else {
                    None
                };
                let uid = optional_u32("uid")?.unwrap_or_else(|| {
                    existing
                        .as_ref()
                        .map(|user| user.uid)
                        .unwrap_or_else(|| accounts.next_uid())
                });
                let gid = optional_u32("gid")?.unwrap_or_else(|| {
                    existing
                        .as_ref()
                        .map(|user| user.gid)
                        .unwrap_or_else(|| accounts.next_gid())
                });
                let home = optional_string("home")?.unwrap_or_else(|| {
                    existing
                        .as_ref()
                        .map(|user| user.home.clone())
                        .unwrap_or_else(|| format!("/home/{name}"))
                });
                let shell = optional_string("shell")?.unwrap_or_else(|| {
                    existing
                        .as_ref()
                        .map(|user| user.shell.clone())
                        .unwrap_or_else(|| DEFAULT_SHELL.to_owned())
                });
                let password = optional_string("password")?;
                let autologin = optional_bool("autologin")?.unwrap_or_else(|| {
                    existing
                        .as_ref()
                        .is_some_and(|user| accounts.is_autologin(&user.name))
                });
                let spec = UserSpec {
                    name: name.clone(),
                    uid,
                    gid,
                    home,
                    shell,
                    password,
                    autologin,
                };
                if operation == "add" {
                    Ok(UserAction::Add(spec))
                } else {
                    Ok(UserAction::Edit { name, spec })
                }
            }
            other => Err(ProtocolError::new(
                ErrorCode::Validation,
                format!("unknown user operation `{other}`"),
            )),
        }
    }

    fn validate_action(&self, action: &UserAction) -> Result<(), ProtocolError> {
        let accounts = Accounts::load(&self.root).map_err(account_error)?;
        raven_config::users::validate_action(&self.root, &accounts, action).map_err(|errors| {
            let messages: Vec<String> = errors.into_iter().map(|error| error.message).collect();
            ProtocolError::new(ErrorCode::Validation, messages.join("; "))
        })
    }

    fn apply_action(&self, action: &UserAction) -> Result<(), ProtocolError> {
        raven_config::users::apply(&self.root, action)
            .map(|_| ())
            .map_err(account_error)
    }

    fn snapshot(&self) -> Result<Value, ProtocolError> {
        let mut map = Map::new();
        for (key, relative) in [
            ("passwd", PASSWD_FILE),
            ("group", GROUP_FILE),
            ("shadow", SHADOW_FILE),
            ("autologin", AUTOLOGIN_FILE),
        ] {
            let path = self.root.join(relative);
            let value = match std::fs::read_to_string(&path) {
                Ok(text) => Value::String(text),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Value::Null,
                Err(error) => {
                    return Err(ProtocolError::new(
                        ErrorCode::Unavailable,
                        format!("cannot snapshot {}: {error}", path.display()),
                    ));
                }
            };
            map.insert(key.to_owned(), value);
        }
        Ok(Value::Object(map))
    }

    fn restore(&self, snapshot: &Value) -> Result<(), ProtocolError> {
        let object = snapshot
            .as_object()
            .ok_or_else(|| ProtocolError::new(ErrorCode::Rollback, "invalid users snapshot"))?;
        for (key, relative, mode) in [
            ("passwd", PASSWD_FILE, 0o644),
            ("group", GROUP_FILE, 0o644),
            ("shadow", SHADOW_FILE, 0o600),
            ("autologin", AUTOLOGIN_FILE, 0o644),
        ] {
            let path = self.root.join(relative);
            match object.get(key) {
                Some(Value::String(text)) => write_file(&path, text, mode)?,
                Some(Value::Null) => match std::fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(ProtocolError::new(
                            ErrorCode::Rollback,
                            format!("cannot remove {}: {error}", path.display()),
                        ));
                    }
                },
                _ => {
                    return Err(ProtocolError::new(
                        ErrorCode::Rollback,
                        format!("missing `{key}` in users snapshot"),
                    ));
                }
            }
        }
        Ok(())
    }
}

fn write_file(path: &Path, text: &str, mode: u32) -> Result<(), ProtocolError> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Rollback,
                format!("cannot create {}: {error}", parent.display()),
            )
        })?;
    }
    let temp = path.with_file_name(format!(
        ".{}.tmp-{}",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("file"),
        std::process::id()
    ));
    let result = (|| -> Result<(), ProtocolError> {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&temp)
            .map_err(|error| {
                ProtocolError::new(ErrorCode::Rollback, format!("{}: {error}", temp.display()))
            })?;
        file.set_permissions(std::fs::Permissions::from_mode(mode))
            .map_err(|error| ProtocolError::new(ErrorCode::Rollback, format!("chmod: {error}")))?;
        file.write_all(text.as_bytes())
            .map_err(|error| ProtocolError::new(ErrorCode::Rollback, format!("write: {error}")))?;
        file.sync_all()
            .map_err(|error| ProtocolError::new(ErrorCode::Rollback, format!("sync: {error}")))?;
        drop(file);
        std::fs::rename(&temp, path).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Rollback,
                format!("rename {}: {error}", path.display()),
            )
        })?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

fn account_error(error: raven_config::users::UserError) -> ProtocolError {
    match error {
        raven_config::users::UserError::Missing(message) => {
            ProtocolError::new(ErrorCode::Unavailable, message)
        }
        raven_config::users::UserError::Busy => {
            ProtocolError::new(ErrorCode::Busy, "account database is locked")
        }
        raven_config::users::UserError::Validation(message) => {
            ProtocolError::new(ErrorCode::Validation, message)
        }
        other => ProtocolError::new(ErrorCode::Apply, other.to_string()),
    }
}

/// Users module implementation.
pub struct UsersModule {
    backend: Box<dyn UsersBackend>,
}

impl UsersModule {
    /// Construct with an explicit backend.
    pub fn new(backend: impl UsersBackend + 'static) -> Self {
        Self {
            backend: Box::new(backend),
        }
    }

    /// Construct the live module.
    pub fn live() -> Self {
        Self::new(LiveUsersBackend::new())
    }

    fn descriptor_inner() -> Result<ClassDescriptor, ProtocolError> {
        let manifest = manifest();
        let list = CapabilityDescriptor {
            id: "users.list".to_owned(),
            kind: CapabilityKind::Query,
            summary: "List users, groups and autologin".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            semantics: None,
            confirmed_commit: None,
        };
        let action = CapabilityDescriptor {
            id: "users.action".to_owned(),
            kind: CapabilityKind::Mutation,
            summary: "Stage an add, edit or delete account operation".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {
                    "operation": {"type": "string", "enum": ["add", "edit", "delete"]},
                    "name": {"type": "string"},
                    "uid": {"type": "integer", "minimum": 0},
                    "gid": {"type": "integer", "minimum": 0},
                    "home": {"type": "string"},
                    "shell": {"type": "string"},
                    "password": {"type": "string"},
                    "autologin": {"type": "boolean"}
                },
                "required": ["operation", "name"],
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
            .page("users", "Users & Groups", 10)?
            .capability(list)?
            .capability(action)
            .map(|builder| builder.build())
    }

    fn persistent_from_state(state: &UsersState) -> Value {
        json!({
            "users": state.users,
            "groups": state.groups,
            "autologin": {
                "enabled": state.autologin_enabled,
                "user": state.autologin_user
            },
            "action": null
        })
    }

    fn draft_action(draft: &Value) -> Option<&Value> {
        draft.get("action").filter(|value| !value.is_null())
    }
}

impl SetupModule for UsersModule {
    fn descriptor(&self) -> Result<ClassDescriptor, ProtocolError> {
        Self::descriptor_inner()
    }

    fn probe(&self) -> Result<ProbeResult, ProtocolError> {
        let state = self.backend.load()?;
        let persistent = Self::persistent_from_state(&state);
        Ok(ProbeResult {
            class: "users".to_owned(),
            revision: revision_for(&state),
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
        if page != "users" {
            return Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown users page `{page}`"),
            ));
        }
        let state = self.backend.load()?;
        let mut children = vec![text_node(
            "users_autologin",
            "Console autologin",
            json!(format!(
                "{} ({})",
                state.autologin_enabled, state.autologin_user
            )),
        )?];
        for (index, user) in state.users.iter().enumerate() {
            children.push(text_node(
                format!("user_{index}"),
                user.name.clone(),
                json!(format!(
                    "uid={} gid={} home={} shell={}",
                    user.uid, user.gid, user.home, user.shell
                )),
            )?);
        }
        for (index, group) in state.groups.iter().enumerate() {
            children.push(text_node(
                format!("group_{index}"),
                group.name.clone(),
                json!(format!(
                    "gid={} members={}",
                    group.gid,
                    group.members.join(",")
                )),
            )?);
        }
        let action_args = Self::draft_action(draft).cloned();
        children.push(action_node(
            "users_apply_action",
            "Apply user action",
            "users.action",
            action_args,
        )?);
        let section = section_node("users_section", "Users & Groups", children)?;
        Ok(ViewBuilder::new("Security > Users & Groups")
            .push(section)?
            .build())
    }

    fn invoke(
        &mut self,
        draft: &mut Value,
        capability: &str,
        arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError> {
        match capability {
            "users.list" => Ok(InvokeResult::query(
                serde_json::to_value(self.backend.load()?).map_err(|error| {
                    ProtocolError::new(ErrorCode::Operation, format!("users list: {error}"))
                })?,
            )),
            "users.action" => {
                let action = self.backend.build_action(arguments)?;
                self.backend.validate_action(&action)?;
                if !draft.is_object() {
                    *draft = Self::persistent_from_state(&self.backend.load()?);
                }
                if let Some(object) = draft.as_object_mut() {
                    object.insert("action".to_owned(), arguments.clone());
                }
                Ok(InvokeResult::mutation("draft"))
            }
            _ => Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown users capability `{capability}`"),
            )),
        }
    }

    fn validate(&self, draft: &Value) -> Result<ValidationResult, ProtocolError> {
        let Some(action_value) = Self::draft_action(draft) else {
            return Ok(ValidationResult {
                valid: true,
                errors: Vec::new(),
                warnings: Vec::new(),
                draft_revision: "draft".to_owned(),
            });
        };
        match self
            .backend
            .build_action(action_value)
            .and_then(|action| self.backend.validate_action(&action))
        {
            Ok(()) => Ok(ValidationResult {
                valid: true,
                errors: Vec::new(),
                warnings: Vec::new(),
                draft_revision: "draft".to_owned(),
            }),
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
        let Some(action_value) = Self::draft_action(draft) else {
            return Ok(ModulePlan {
                diff: Vec::new(),
                steps: Vec::new(),
                targets: Vec::new(),
                warnings: Vec::new(),
                semantics: TransactionSemantics::Atomic,
                confirmation: None,
            });
        };
        let action = self.backend.build_action(action_value)?;
        self.backend.validate_action(&action)?;
        let summary = action_summary(&action);
        Ok(ModulePlan {
            diff: vec![PlanDiffEntry {
                target: "users.action".to_owned(),
                action: "set".to_owned(),
                field: None,
                before: Some(Value::Null),
                after: Some(summary.clone()),
                sensitive: false,
            }],
            steps: vec![PlanStep {
                step_id: "users.action".to_owned(),
                owner: "raven-module-users".to_owned(),
                target: "users.account".to_owned(),
                action: "set".to_owned(),
                field: None,
                before: Some(Value::Null),
                after: Some(summary),
                sensitive: false,
                semantics: TransactionSemantics::Compensating,
                resources: vec![
                    "file:/etc/passwd".to_owned(),
                    "file:/etc/group".to_owned(),
                    "file:/etc/shadow".to_owned(),
                    "file:/etc/raven/autologin.toml".to_owned(),
                ],
                depends_on: Vec::new(),
            }],
            targets: vec!["users.account".to_owned()],
            warnings: Vec::new(),
            semantics: TransactionSemantics::Compensating,
            confirmation: None,
        })
    }

    fn prepare(&mut self, _draft: &Value, _steps: &[PlanStep]) -> Result<Value, ProtocolError> {
        self.backend.snapshot()
    }

    fn apply(
        &mut self,
        draft: &Value,
        _steps: &[PlanStep],
        _prepared: &Value,
    ) -> Result<ModuleApplied, ProtocolError> {
        let Some(action_value) = Self::draft_action(draft) else {
            return Ok(ModuleApplied {
                applied: true,
                message: None,
            });
        };
        let action = self.backend.build_action(action_value)?;
        self.backend.validate_action(&action)?;
        self.backend.apply_action(&action)?;
        Ok(ModuleApplied {
            applied: true,
            message: None,
        })
    }

    fn compensate(&mut self, prepared: &Value) -> Result<(), ProtocolError> {
        self.backend.restore(prepared)
    }
}

fn action_summary(action: &UserAction) -> Value {
    match action {
        UserAction::Add(spec) => json!({"operation": "add", "name": spec.name}),
        UserAction::Edit { name, .. } => json!({"operation": "edit", "name": name}),
        UserAction::Delete { name } => json!({"operation": "delete", "name": name}),
    }
}

fn revision_for(state: &UsersState) -> String {
    let text = serde_json::to_string(state).unwrap_or_default();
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
