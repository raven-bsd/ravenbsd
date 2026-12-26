// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Users & Groups management through the files-backed `raven-config` account database.

use std::collections::BTreeSet;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use raven_config::users::{
    AUTOLOGIN_FILE, Accounts, DEFAULT_SHELL, GROUP_FILE, GroupAction, GroupSpec, MAX_REGULAR_ID,
    MIN_REGULAR_ID, PASSWD_FILE, SHADOW_FILE, UserAction, UserSpec,
};
use raven_setup::catalog::{CapabilityDescriptor, CapabilityKind, ClassDescriptor};
use raven_setup::registry::{ModuleApplied, ModulePlan, SetupModule};
use raven_setup::sdk::view::{
    ABILITIES_EXTENSION, BINDING_EXTENSION, DELETE_EXTENSION, DIALOG_CANCEL_EXTENSION,
    EPHEMERAL_EXTENSION, INLINE_ACTION_EXTENSION, OPTIONS_EXTENSION, SELECTION_EXTENSION,
    SPACING_EXTENSION, TABLE_FILL_EXTENSION, TABS_EXTENSION, action_node, apply_node, view_node,
};
use raven_setup::sdk::{DescriptorBuilder, ViewBuilder};
use raven_setup::session::{
    InvokeResult, PlanDiffEntry, PlanStep, ProbeResult, StateCategory, ValidationIssue,
    ValidationResult, View, ViewNode, ViewNodeKind,
};
use raven_setup::transaction::TransactionSemantics;
use raven_setup::wire::{ErrorCode, ProtocolError};

use super::manifest::manifest;

const USERS_PAGE: &str = "users";
const TAB_USERS: &str = "Users";
const TAB_GROUPS: &str = "Groups";
const DIALOG_USER: &str = "user";
const DIALOG_GROUP: &str = "group";
const DIALOG_USER_DELETE: &str = "user_delete";
const DIALOG_GROUP_DELETE: &str = "group_delete";
const NEW_USER_ROW: &str = "+ New user";
const NEW_GROUP_ROW: &str = "+ New group";
const CREATE_GROUP: &str = "+ Create matching group";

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
    /// Whether a usable shadow hash is present; the hash itself is never exposed.
    pub password_set: bool,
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
///
/// Every request loads the account database once and passes that snapshot through build,
/// validation and apply. This avoids rereading `/etc/passwd`, `/etc/shadow` and `/etc/group`
/// several times for one user action.
pub trait UsersBackend: Send {
    /// Load the current account database snapshot.
    fn load_accounts(&self) -> Result<Accounts, ProtocolError>;
    /// Build one typed user action from JSON arguments and current account defaults.
    fn build_action(&self, accounts: &Accounts, arguments: &Value) -> Result<UserAction, ProtocolError>;
    /// Validate one user action against a loaded snapshot without mutation.
    fn validate_action(&self, accounts: &Accounts, action: &UserAction) -> Result<(), ProtocolError>;
    /// Apply one user action atomically using a loaded snapshot.
    fn apply_action(&self, accounts: Accounts, action: &UserAction) -> Result<(), ProtocolError>;
    /// Build one typed group action from JSON arguments and current account defaults.
    fn build_group_action(&self, accounts: &Accounts, arguments: &Value) -> Result<GroupAction, ProtocolError>;
    /// Validate one group action against a loaded snapshot without mutation.
    fn validate_group_action(&self, accounts: &Accounts, action: &GroupAction) -> Result<(), ProtocolError>;
    /// Apply one group action atomically using a loaded snapshot.
    fn apply_group_action(&self, accounts: Accounts, action: &GroupAction) -> Result<(), ProtocolError>;
    /// Executable shell/TUI candidates under the managed root.
    fn shells(&self) -> Result<Vec<String>, ProtocolError>;
    /// Capture account-file contents for compensation.
    fn snapshot(&self) -> Result<Value, ProtocolError>;
    /// Restore account-file contents captured by `snapshot`.
    fn restore(&self, snapshot: &Value) -> Result<(), ProtocolError>;
}

/// Live file-backed users backend rooted at `/` or a test tree.
#[derive(Clone, Debug)]
pub struct LiveUsersBackend {
    root: PathBuf,
    shells: Arc<OnceLock<Vec<String>>>,
}

impl LiveUsersBackend {
    /// Production backend rooted at `/`.
    pub fn new() -> Self {
        Self {
            root: PathBuf::from("/"),
            shells: Arc::new(OnceLock::new()),
        }
    }

    /// Backend rooted at `root`.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            shells: Arc::new(OnceLock::new()),
        }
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

fn arg_u32(arguments: &Value, key: &str) -> Result<Option<u32>, ProtocolError> {
    match arguments.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_u64()
            .and_then(|number| u32::try_from(number).ok())
            .map(Some)
            .ok_or_else(|| {
                ProtocolError::new(
                    ErrorCode::Validation,
                    format!("`{key}` must be an unsigned integer"),
                )
            }),
    }
}

fn arg_string(arguments: &Value, key: &str) -> Result<Option<String>, ProtocolError> {
    match arguments.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_str()
            .map(|text| Some(text.to_owned()))
            .ok_or_else(|| {
                ProtocolError::new(ErrorCode::Validation, format!("`{key}` must be a string"))
            }),
    }
}

fn arg_bool(arguments: &Value, key: &str) -> Result<Option<bool>, ProtocolError> {
    match arguments.get(key) {
        None => Ok(None),
        Some(value) => value.as_bool().map(Some).ok_or_else(|| {
            ProtocolError::new(ErrorCode::Validation, format!("`{key}` must be boolean"))
        }),
    }
}

fn ensure_known_keys<'a>(
    arguments: &'a Value,
    keys: &[&str],
) -> Result<&'a Map<String, Value>, ProtocolError> {
    let object = arguments.as_object().ok_or_else(|| {
        ProtocolError::new(ErrorCode::Validation, "arguments must be an object")
    })?;
    for key in object.keys() {
        if !keys.contains(&key.as_str()) {
            return Err(ProtocolError::new(
                ErrorCode::Validation,
                format!("unknown configuration field `{key}`"),
            ));
        }
    }
    Ok(object)
}

fn shell_candidates(root: &Path) -> Result<Vec<String>, ProtocolError> {
    let mut shells = BTreeSet::new();
    for directory in ["usr/bin", "usr/libexec"] {
        let path = root.join(directory);
        let entries = match std::fs::read_dir(&path) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(ProtocolError::new(
                    ErrorCode::Unavailable,
                    format!("cannot scan {}: {error}", path.display()),
                ));
            }
        };
        for entry in entries.flatten() {
            let file = entry.path();
            let Ok(metadata) = std::fs::metadata(&file) else {
                continue;
            };
            if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
                continue;
            }
            if let Some(name) = file.file_name().and_then(|name| name.to_str()) {
                shells.insert(format!("/{directory}/{name}"));
            }
        }
    }
    Ok(shells.into_iter().collect())
}

fn users_state(accounts: &Accounts) -> UsersState {
    UsersState {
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
                password_set: accounts
                    .shadow(&user.name)
                    .is_some_and(|shadow| shadow.has_hash()),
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
    }
}

impl UsersBackend for LiveUsersBackend {
    fn load_accounts(&self) -> Result<Accounts, ProtocolError> {
        Accounts::load(&self.root).map_err(account_error)
    }

    fn build_action(
        &self,
        accounts: &Accounts,
        arguments: &Value,
    ) -> Result<UserAction, ProtocolError> {
        let object = ensure_known_keys(
            arguments,
            &[
                "operation",
                "name",
                "uid",
                "gid",
                "home",
                "shell",
                "password",
                "autologin",
            ],
        )?;
        let operation = object
            .get("operation")
            .and_then(Value::as_str)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "operation is required"))?;
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "name is required"))?
            .to_owned();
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
                let uid = arg_u32(arguments, "uid")?.unwrap_or_else(|| {
                    existing
                        .as_ref()
                        .map(|user| user.uid)
                        .unwrap_or_else(|| accounts.next_uid())
                });
                let gid = arg_u32(arguments, "gid")?.unwrap_or_else(|| {
                    existing
                        .as_ref()
                        .map(|user| user.gid)
                        .unwrap_or_else(|| accounts.next_gid())
                });
                let home = arg_string(arguments, "home")?.unwrap_or_else(|| {
                    existing
                        .as_ref()
                        .map(|user| user.home.clone())
                        .unwrap_or_else(|| format!("/home/{name}"))
                });
                let shell = arg_string(arguments, "shell")?.unwrap_or_else(|| {
                    existing
                        .as_ref()
                        .map(|user| user.shell.clone())
                        .unwrap_or_else(|| DEFAULT_SHELL.to_owned())
                });
                let password = arg_string(arguments, "password")?;
                let autologin = arg_bool(arguments, "autologin")?.unwrap_or_else(|| {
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

    fn validate_action(
        &self,
        accounts: &Accounts,
        action: &UserAction,
    ) -> Result<(), ProtocolError> {
        raven_config::users::validate_action(&self.root, accounts, action).map_err(|errors| {
            let messages: Vec<String> = errors.into_iter().map(|error| error.message).collect();
            ProtocolError::new(ErrorCode::Validation, messages.join("; "))
        })
    }

    fn apply_action(
        &self,
        accounts: Accounts,
        action: &UserAction,
    ) -> Result<(), ProtocolError> {
        raven_config::users::apply_with_accounts(&self.root, accounts, action)
            .map(|_| ())
            .map_err(account_error)
    }

    fn build_group_action(
        &self,
        accounts: &Accounts,
        arguments: &Value,
    ) -> Result<GroupAction, ProtocolError> {
        let object = ensure_known_keys(arguments, &["operation", "name", "gid", "members"])?;
        let operation = object
            .get("operation")
            .and_then(Value::as_str)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "operation is required"))?;
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "name is required"))?
            .to_owned();
        match operation {
            "delete" => Ok(GroupAction::Delete { name }),
            "add" | "edit" => {
                let existing = if operation == "edit" {
                    Some(
                        accounts
                            .groups
                            .iter()
                            .find(|group| group.name == name)
                            .cloned()
                            .ok_or_else(|| {
                                ProtocolError::new(
                                    ErrorCode::Validation,
                                    format!("group `{name}` does not exist"),
                                )
                            })?,
                    )
                } else {
                    None
                };
                let gid = arg_u32(arguments, "gid")?.unwrap_or_else(|| {
                    existing
                        .as_ref()
                        .map(|group| group.gid)
                        .unwrap_or_else(|| accounts.next_gid())
                });
                let members = match arguments.get("members") {
                    None => existing
                        .as_ref()
                        .map(|group| group.members.clone())
                        .unwrap_or_default(),
                    Some(Value::Array(items)) => items
                        .iter()
                        .map(|item| {
                            item.as_str().map(str::to_owned).ok_or_else(|| {
                                ProtocolError::new(
                                    ErrorCode::Validation,
                                    "members must be strings",
                                )
                            })
                        })
                        .collect::<Result<Vec<_>, _>>()?,
                    Some(_) => {
                        return Err(ProtocolError::new(
                            ErrorCode::Validation,
                            "members must be an array",
                        ));
                    }
                };
                let spec = GroupSpec {
                    name: name.clone(),
                    gid,
                    members,
                };
                if operation == "add" {
                    Ok(GroupAction::Add(spec))
                } else {
                    Ok(GroupAction::Edit { name, spec })
                }
            }
            other => Err(ProtocolError::new(
                ErrorCode::Validation,
                format!("unknown group operation `{other}`"),
            )),
        }
    }

    fn validate_group_action(
        &self,
        accounts: &Accounts,
        action: &GroupAction,
    ) -> Result<(), ProtocolError> {
        raven_config::users::validate_group_action(accounts, action).map_err(|errors| {
            let messages: Vec<String> = errors.into_iter().map(|error| error.message).collect();
            ProtocolError::new(ErrorCode::Validation, messages.join("; "))
        })
    }

    fn apply_group_action(
        &self,
        accounts: Accounts,
        action: &GroupAction,
    ) -> Result<(), ProtocolError> {
        raven_config::users::apply_group_with_accounts(&self.root, accounts, action)
            .map(|_| ())
            .map_err(account_error)
    }

    fn shells(&self) -> Result<Vec<String>, ProtocolError> {
        if let Some(shells) = self.shells.get() {
            return Ok(shells.clone());
        }
        let shells = shell_candidates(&self.root)?;
        let _ = self.shells.set(shells.clone());
        Ok(shells)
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

fn next_regular_id(ids: impl Iterator<Item = u32>) -> u32 {
    let highest = ids
        .filter(|id| (MIN_REGULAR_ID..=MAX_REGULAR_ID).contains(id))
        .max();
    highest.map_or(MIN_REGULAR_ID, |id| id.saturating_add(1))
}

fn default_selected_user(state: &UsersState) -> String {
    if state.users.iter().any(|user| user.name == "root") {
        "root".to_owned()
    } else if let Some(user) = state.users.first() {
        user.name.clone()
    } else {
        NEW_USER_ROW.to_owned()
    }
}

fn default_selected_group(state: &UsersState) -> String {
    if state.groups.iter().any(|group| group.name == "root") {
        "root".to_owned()
    } else if let Some(group) = state.groups.first() {
        group.name.clone()
    } else {
        NEW_GROUP_ROW.to_owned()
    }
}

fn group_name_for_gid(state: &UsersState, gid: u32) -> String {
    state
        .groups
        .iter()
        .find(|group| group.gid == gid)
        .map(|group| group.name.clone())
        .unwrap_or_default()
}

fn base_user_form(state: &UsersState, selected: &str) -> Value {
    if selected == NEW_USER_ROW {
        return json!({
            "name": "",
            "uid": next_regular_id(state.users.iter().map(|user| user.uid)),
            "primary_group": CREATE_GROUP,
            "home": "",
            "shell": DEFAULT_SHELL,
            "password": Value::Null,
            "autologin": false,
            "delete": false
        });
    }
    let user = state.users.iter().find(|user| user.name == selected);
    let Some(user) = user else {
        return base_user_form(state, NEW_USER_ROW);
    };
    json!({
        "name": user.name,
        "uid": user.uid,
        "primary_group": group_name_for_gid(state, user.gid),
        "home": user.home,
        "shell": user.shell,
        "password": Value::Null,
        "autologin": state.autologin_enabled && state.autologin_user == user.name,
        "delete": false
    })
}

fn base_group_form(state: &UsersState, selected: &str) -> Value {
    if selected == NEW_GROUP_ROW {
        return json!({
            "name": "",
            "gid": next_regular_id(state.groups.iter().map(|group| group.gid)),
            "members": [],
            "delete": false
        });
    }
    let group = state.groups.iter().find(|group| group.name == selected);
    let Some(group) = group else {
        return base_group_form(state, NEW_GROUP_ROW);
    };
    json!({
        "name": group.name,
        "gid": group.gid,
        "members": group.members,
        "delete": false
    })
}

fn active_tab(draft: &Value) -> String {
    draft
        .get("tab")
        .and_then(Value::as_str)
        .filter(|tab| *tab == TAB_USERS || *tab == TAB_GROUPS)
        .unwrap_or(TAB_USERS)
        .to_owned()
}

fn draft_map_mut(draft: &mut Value) -> &mut Map<String, Value> {
    if !draft.is_object() {
        *draft = json!({});
    }
    draft.as_object_mut().expect("draft object")
}

fn selected_user_form(state: &UsersState, selected: &str) -> Map<String, Value> {
    base_user_form(state, selected)
        .as_object()
        .cloned()
        .unwrap_or_default()
}

fn selected_group_form(state: &UsersState, selected: &str) -> Map<String, Value> {
    base_group_form(state, selected)
        .as_object()
        .cloned()
        .unwrap_or_default()
}

fn open_user_dialog(draft: &mut Value, state: &UsersState, selected: &str) {
    let form = base_user_form(state, selected);
    let object = draft_map_mut(draft);
    object.insert("tab".to_owned(), json!(TAB_USERS));
    object.insert("selected_user".to_owned(), json!(selected));
    object.insert("user_form".to_owned(), form);
    object.insert("dialog".to_owned(), json!(DIALOG_USER));
    object.remove("action");
}

fn open_group_dialog(draft: &mut Value, state: &UsersState, selected: &str) {
    let form = base_group_form(state, selected);
    let object = draft_map_mut(draft);
    object.insert("tab".to_owned(), json!(TAB_GROUPS));
    object.insert("selected_group".to_owned(), json!(selected));
    object.insert("group_form".to_owned(), form);
    object.insert("dialog".to_owned(), json!(DIALOG_GROUP));
    object.remove("action");
}

fn ensure_user_form_mut<'a>(
    draft: &'a mut Value,
    state: &UsersState,
) -> (String, &'a mut Map<String, Value>) {
    let selected = view_selected_user(draft, state);
    let form = if draft.get("user_form").is_some_and(Value::is_object) {
        None
    } else {
        Some(base_user_form(state, &selected))
    };
    let object = draft_map_mut(draft);
    object.insert("selected_user".to_owned(), json!(selected));
    if let Some(form) = form {
        object.insert("user_form".to_owned(), form);
    }
    let selected = object
        .get("selected_user")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let form = object
        .get_mut("user_form")
        .and_then(Value::as_object_mut)
        .expect("user form object");
    (selected, form)
}

fn ensure_group_form_mut<'a>(
    draft: &'a mut Value,
    state: &UsersState,
) -> (String, &'a mut Map<String, Value>) {
    let selected = view_selected_group(draft, state);
    let form = if draft.get("group_form").is_some_and(Value::is_object) {
        None
    } else {
        Some(base_group_form(state, &selected))
    };
    let object = draft_map_mut(draft);
    object.insert("selected_group".to_owned(), json!(selected));
    if let Some(form) = form {
        object.insert("group_form".to_owned(), form);
    }
    let selected = object
        .get("selected_group")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let form = object
        .get_mut("group_form")
        .and_then(Value::as_object_mut)
        .expect("group form object");
    (selected, form)
}

fn view_selected_user(draft: &Value, state: &UsersState) -> String {
    draft
        .get("selected_user")
        .and_then(Value::as_str)
        .filter(|selected| {
            *selected == NEW_USER_ROW
                || state.users.iter().any(|user| user.name == *selected)
        })
        .map(str::to_owned)
        .unwrap_or_else(|| default_selected_user(state))
}

fn view_selected_group(draft: &Value, state: &UsersState) -> String {
    draft
        .get("selected_group")
        .and_then(Value::as_str)
        .filter(|selected| {
            *selected == NEW_GROUP_ROW
                || state.groups.iter().any(|group| group.name == *selected)
        })
        .map(str::to_owned)
        .unwrap_or_else(|| default_selected_group(state))
}

fn view_user_form(draft: &Value, state: &UsersState) -> Map<String, Value> {
    draft
        .get("user_form")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_else(|| {
            let selected = view_selected_user(draft, state);
            selected_user_form(state, &selected)
        })
}

fn view_group_form(draft: &Value, state: &UsersState) -> Map<String, Value> {
    draft
        .get("group_form")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_else(|| {
            let selected = view_selected_group(draft, state);
            selected_group_form(state, &selected)
        })
}

fn view_dialog(draft: &Value) -> Option<&str> {
    draft
        .get("dialog")
        .and_then(Value::as_str)
        .filter(|dialog| {
            *dialog == DIALOG_USER
                || *dialog == DIALOG_GROUP
                || *dialog == DIALOG_USER_DELETE
                || *dialog == DIALOG_GROUP_DELETE
        })
}

fn form_str(form: &Map<String, Value>, key: &str) -> String {
    form.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn form_u32(form: &Map<String, Value>, key: &str) -> Option<u32> {
    form.get(key)
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
}

fn form_bool(form: &Map<String, Value>, key: &str) -> bool {
    form.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn form_members(form: &Map<String, Value>) -> Vec<String> {
    form.get("members")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn resolve_primary_group(state: &UsersState, primary: &str) -> Result<u32, ProtocolError> {
    if primary.is_empty() || primary == CREATE_GROUP {
        return Ok(next_regular_id(state.groups.iter().map(|group| group.gid)));
    }
    state
        .groups
        .iter()
        .find(|group| group.name == primary)
        .map(|group| group.gid)
        .ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::Validation,
                format!("group `{primary}` does not exist"),
            )
        })
}

fn build_user_action_from_draft(
    state: &UsersState,
    draft: &Value,
) -> Result<Option<UserAction>, ProtocolError> {
    let selected = view_selected_user(draft, state);
    let form = view_user_form(draft, state);
    let password = form
        .get("password")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    if selected == NEW_USER_ROW {
        let name = form_str(&form, "name").trim().to_owned();
        let default_uid = next_regular_id(state.users.iter().map(|user| user.uid));
        let uid = form_u32(&form, "uid").unwrap_or(default_uid);
        let primary = form_str(&form, "primary_group");
        let home = form_str(&form, "home").trim().to_owned();
        let shell = form_str(&form, "shell").trim().to_owned();
        let autologin = form_bool(&form, "autologin");
        if name.is_empty()
            && uid == default_uid
            && primary == CREATE_GROUP
            && home.is_empty()
            && shell == DEFAULT_SHELL
            && password.is_none()
            && !autologin
        {
            return Ok(None);
        }
        let gid = resolve_primary_group(state, &primary)?;
        let spec = UserSpec {
            name,
            uid,
            gid,
            home,
            shell,
            password,
            autologin,
        };
        return Ok(Some(UserAction::Add(spec)));
    }
    let Some(user) = state.users.iter().find(|user| user.name == selected) else {
        return Ok(None);
    };
    if form_bool(&form, "delete") {
        return Ok(Some(UserAction::Delete { name: selected }));
    }
    let uid = form_u32(&form, "uid").unwrap_or(user.uid);
    let primary = form_str(&form, "primary_group");
    let gid = if primary.is_empty() {
        user.gid
    } else {
        resolve_primary_group(state, &primary)?
    };
    let home = form_str(&form, "home").trim().to_owned();
    let shell = form_str(&form, "shell").trim().to_owned();
    let autologin = form_bool(&form, "autologin");
    let effective_home = if home.is_empty() {
        format!("/home/{}", user.name)
    } else {
        home.clone()
    };
    let unchanged = uid == user.uid
        && gid == user.gid
        && effective_home == user.home
        && shell == user.shell
        && password.is_none()
        && autologin == (state.autologin_enabled && state.autologin_user == user.name);
    if unchanged {
        return Ok(None);
    }
    Ok(Some(UserAction::Edit {
        name: user.name.clone(),
        spec: UserSpec {
            name: user.name.clone(),
            uid,
            gid,
            home,
            shell,
            password,
            autologin,
        },
    }))
}

fn build_group_action_from_draft(
    state: &UsersState,
    draft: &Value,
) -> Result<Option<GroupAction>, ProtocolError> {
    let selected = view_selected_group(draft, state);
    let form = view_group_form(draft, state);
    let name = form_str(&form, "name").trim().to_owned();
    let default_gid = next_regular_id(state.groups.iter().map(|group| group.gid));
    let gid = form_u32(&form, "gid").unwrap_or(default_gid);
    let members = form_members(&form);
    if selected == NEW_GROUP_ROW {
        if name.is_empty() && gid == default_gid && members.is_empty() {
            return Ok(None);
        }
        return Ok(Some(GroupAction::Add(GroupSpec {
            name,
            gid,
            members,
        })));
    }
    let Some(group) = state.groups.iter().find(|group| group.name == selected) else {
        return Ok(None);
    };
    if form_bool(&form, "delete") {
        return Ok(Some(GroupAction::Delete { name: selected }));
    }
    let effective_name = if name.is_empty() {
        group.name.clone()
    } else {
        name
    };
    if effective_name == group.name && gid == group.gid && members == group.members {
        return Ok(None);
    }
    Ok(Some(GroupAction::Edit {
        name: group.name.clone(),
        spec: GroupSpec {
            name: effective_name,
            gid,
            members,
        },
    }))
}

fn configure_user(
    draft: &mut Value,
    state: &UsersState,
    arguments: &Value,
) -> Result<(), ProtocolError> {
    let object = ensure_known_keys(
        arguments,
        &[
            "name",
            "uid",
            "primary_group",
            "home",
            "shell",
            "password",
            "password_confirm",
            "autologin",
            "delete",
        ],
    )?;
    let (selected, form) = ensure_user_form_mut(draft, state);
    if let Some(name) = arg_string(arguments, "name")? {
        if selected != NEW_USER_ROW && name != selected {
            return Err(ProtocolError::new(
                ErrorCode::Validation,
                "the login name cannot be changed",
            ));
        }
        form.insert("name".to_owned(), json!(name));
    }
    if let Some(uid) = arg_u32(arguments, "uid")? {
        form.insert("uid".to_owned(), json!(uid));
    }
    if let Some(group) = arg_string(arguments, "primary_group")? {
        form.insert("primary_group".to_owned(), json!(group));
    }
    if let Some(home) = arg_string(arguments, "home")? {
        form.insert("home".to_owned(), json!(home));
    }
    if let Some(shell) = arg_string(arguments, "shell")? {
        form.insert("shell".to_owned(), json!(shell));
    }
    if let Some(autologin) = arg_bool(arguments, "autologin")? {
        form.insert("autologin".to_owned(), json!(autologin));
    }
    if let Some(delete) = arg_bool(arguments, "delete")? {
        form.insert("delete".to_owned(), json!(delete));
    }
    if object.contains_key("password") || object.contains_key("password_confirm") {
        let password = arg_string(arguments, "password")?.unwrap_or_default();
        let confirm = arg_string(arguments, "password_confirm")?.unwrap_or_default();
        if password != confirm {
            return Err(ProtocolError::new(
                ErrorCode::Validation,
                "passwords do not match",
            ));
        }
        if password.is_empty() {
            form.insert("password".to_owned(), Value::Null);
        } else {
            form.insert("password".to_owned(), json!(password));
        }
    }
    Ok(())
}

fn configure_group(
    draft: &mut Value,
    state: &UsersState,
    arguments: &Value,
) -> Result<(), ProtocolError> {
    ensure_known_keys(arguments, &["name", "gid", "delete"])?;
    let (_selected, form) = ensure_group_form_mut(draft, state);
    if let Some(name) = arg_string(arguments, "name")? {
        form.insert("name".to_owned(), json!(name));
    }
    if let Some(gid) = arg_u32(arguments, "gid")? {
        form.insert("gid".to_owned(), json!(gid));
    }
    if let Some(delete) = arg_bool(arguments, "delete")? {
        form.insert("delete".to_owned(), json!(delete));
    }
    Ok(())
}

fn toggle_group_member(
    draft: &mut Value,
    state: &UsersState,
    arguments: &Value,
) -> Result<(), ProtocolError> {
    ensure_known_keys(arguments, &["user", "member"])?;
    let user = arg_string(arguments, "user")?
        .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "user is required"))?;
    let member = arg_bool(arguments, "member")?
        .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "member is required"))?;
    if !state.users.iter().any(|candidate| candidate.name == user) {
        return Err(ProtocolError::new(
            ErrorCode::Validation,
            format!("user `{user}` does not exist"),
        ));
    }
    let (_selected, form) = ensure_group_form_mut(draft, state);
    let mut members: BTreeSet<String> = form_members(form).into_iter().collect();
    if member {
        members.insert(user);
    } else {
        members.remove(&user);
    }
    form.insert(
        "members".to_owned(),
        json!(members.into_iter().collect::<Vec<_>>()),
    );
    Ok(())
}

fn cell(text: &str, tone: Option<&str>) -> Value {
    match tone {
        Some(tone) => json!({"text": text, "tone": tone}),
        None => json!(text),
    }
}

#[allow(clippy::too_many_arguments)]
fn field_node(
    id: &str,
    label: &str,
    kind: ViewNodeKind,
    value: Value,
    capability: &str,
    argument: &str,
    help: &str,
    options: Option<Vec<String>>,
) -> Result<ViewNode, ProtocolError> {
    let mut node = view_node(id, kind)?;
    node.label = Some(label.to_owned());
    node.value = Some(value);
    node.help = Some(help.to_owned());
    node.extensions.insert(
        BINDING_EXTENSION.to_owned(),
        json!({"capability": capability, "argument": argument}),
    );
    if let Some(options) = options {
        node.extensions
            .insert(OPTIONS_EXTENSION.to_owned(), json!(options));
    }
    Ok(node)
}

fn readonly_node(id: &str, label: &str, value: Value) -> Result<ViewNode, ProtocolError> {
    let mut node = view_node(id, ViewNodeKind::ReadOnly)?;
    node.label = Some(label.to_owned());
    node.value = Some(value);
    Ok(node)
}

fn help_node(id: &str, text: &str) -> Result<ViewNode, ProtocolError> {
    let mut node = view_node(id, ViewNodeKind::Help)?;
    node.help = Some(text.to_owned());
    Ok(node)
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
        let query = |id: &str, summary: &str| CapabilityDescriptor {
            id: id.to_owned(),
            kind: CapabilityKind::Query,
            summary: summary.to_owned(),
            schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            semantics: None,
            confirmed_commit: None,
        };
        let mutation = |id: &str, summary: &str, properties: Value, required: Vec<&str>| {
            CapabilityDescriptor {
                id: id.to_owned(),
                kind: CapabilityKind::Mutation,
                summary: summary.to_owned(),
                schema: json!({
                    "type": "object",
                    "properties": properties,
                    "required": required,
                    "additionalProperties": false
                }),
                semantics: Some(TransactionSemantics::Compensating),
                confirmed_commit: None,
            }
        };
        let list = query("users.list", "List users, groups and autologin");
        let tab = mutation(
            "users.tab",
            "Switch the Users or Groups tab",
            json!({"tab": {"type": "string", "enum": ["Users", "Groups"]}}),
            vec!["tab"],
        );
        let dialog_cancel = mutation(
            "users.dialog_cancel",
            "Close the active edit dialog without applying",
            json!({}),
            Vec::new(),
        );
        let action = mutation(
            "users.action",
            "Stage an add, edit or delete account operation",
            json!({
                "operation": {"type": "string", "enum": ["add", "edit", "delete"]},
                "name": {"type": "string"},
                "uid": {"type": "integer", "minimum": 0},
                "gid": {"type": "integer", "minimum": 0},
                "home": {"type": "string"},
                "shell": {"type": "string"},
                "password": {"type": "string"},
                "autologin": {"type": "boolean"}
            }),
            vec!["operation", "name"],
        );
        let select_user = mutation(
            "users.select",
            "Select the account shown in the editor",
            json!({"name": {"type": "string"}}),
            vec!["name"],
        );
        let configure_user = mutation(
            "users.configure",
            "Stage user account form fields",
            json!({
                "name": {"type": "string"},
                "uid": {"type": "integer", "minimum": 0},
                "primary_group": {"type": "string"},
                "home": {"type": "string"},
                "shell": {"type": "string"},
                "password": {"type": "string"},
                "password_confirm": {"type": "string"},
                "autologin": {"type": "boolean"},
                "delete": {"type": "boolean"}
            }),
            Vec::new(),
        );
        let select_group = mutation(
            "groups.select",
            "Select the group shown in the editor",
            json!({"name": {"type": "string"}}),
            vec!["name"],
        );
        let configure_group = mutation(
            "groups.configure",
            "Stage group form fields",
            json!({
                "name": {"type": "string"},
                "gid": {"type": "integer", "minimum": 0},
                "delete": {"type": "boolean"}
            }),
            Vec::new(),
        );
        let group_member = mutation(
            "groups.member",
            "Stage a group membership toggle",
            json!({
                "user": {"type": "string"},
                "member": {"type": "boolean"}
            }),
            vec!["user", "member"],
        );
        let delete_user = mutation(
            "users.delete_request",
            "Open the delete confirmation for a user",
            json!({"name": {"type": "string"}}),
            vec!["name"],
        );
        let delete_group = mutation(
            "groups.delete_request",
            "Open the delete confirmation for a group",
            json!({"name": {"type": "string"}}),
            vec!["name"],
        );
        Ok(DescriptorBuilder::new(&manifest)?
            .state_model(vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ])?
            .page(USERS_PAGE, "Users & Groups", 10)?
            .capability(list)?
            .capability(tab)?
            .capability(action)?
            .capability(dialog_cancel)?
            .capability(select_user)?
            .capability(configure_user)?
            .capability(select_group)?
            .capability(configure_group)?
            .capability(group_member)?
            .capability(delete_user)?
            .capability(delete_group)?
            .build())
    }

    fn persistent_from_state(state: &UsersState) -> Value {
        json!({
            "users": state.users,
            "groups": state.groups,
            "autologin": {
                "enabled": state.autologin_enabled,
                "user": state.autologin_user
            }
        })
    }

    fn legacy_action(draft: &Value) -> Option<Value> {
        draft.get("action").filter(|value| !value.is_null()).cloned()
    }

    fn selected_action(&self, draft: &Value) -> Result<Option<SelectedAction>, ProtocolError> {
        if let Some(arguments) = Self::legacy_action(draft) {
            let accounts = self.backend.load_accounts()?;
            let action = self.backend.build_action(&accounts, &arguments)?;
            self.backend.validate_action(&accounts, &action)?;
            return Ok(Some(SelectedAction {
                accounts,
                action: AccountAction::User(action),
            }));
        }
        let dialog = view_dialog(draft);
        if !matches!(
            dialog,
            Some(DIALOG_USER)
                | Some(DIALOG_GROUP)
                | Some(DIALOG_USER_DELETE)
                | Some(DIALOG_GROUP_DELETE)
        ) {
            return Ok(None);
        }
        let accounts = self.backend.load_accounts()?;
        let state = users_state(&accounts);
        let action = match dialog {
            Some(DIALOG_USER) => {
                let Some(action) = build_user_action_from_draft(&state, draft)? else {
                    return Ok(None);
                };
                self.backend.validate_action(&accounts, &action)?;
                AccountAction::User(action)
            }
            Some(DIALOG_GROUP) => {
                let Some(action) = build_group_action_from_draft(&state, draft)? else {
                    return Ok(None);
                };
                self.backend.validate_group_action(&accounts, &action)?;
                AccountAction::Group(action)
            }
            Some(DIALOG_USER_DELETE) => {
                let action = UserAction::Delete {
                    name: view_selected_user(draft, &state),
                };
                self.backend.validate_action(&accounts, &action)?;
                AccountAction::User(action)
            }
            Some(DIALOG_GROUP_DELETE) => {
                let action = GroupAction::Delete {
                    name: view_selected_group(draft, &state),
                };
                self.backend.validate_group_action(&accounts, &action)?;
                AccountAction::Group(action)
            }
            _ => return Ok(None),
        };
        Ok(Some(SelectedAction { accounts, action }))
    }

    fn view_page(&self, draft: &Value, state: &UsersState) -> Result<View, ProtocolError> {
        let tab = active_tab(draft);
        let mut nodes = Vec::new();
        nodes.push(Self::tabs_node(&tab)?);
        if tab == TAB_USERS {
            nodes.push(inline_action_node(
                "users_new",
                "Add user",
                "users.select",
                json!({"name": NEW_USER_ROW}),
            )?);
            nodes.push(Self::users_table_node(draft, state)?);
        } else {
            nodes.push(inline_action_node(
                "groups_new",
                "Add group",
                "groups.select",
                json!({"name": NEW_GROUP_ROW}),
            )?);
            nodes.push(Self::groups_table_node(draft, state)?);
        }
        match view_dialog(draft) {
            Some(DIALOG_USER) => nodes.push(self.user_dialog_node(draft, state)?),
            Some(DIALOG_GROUP) => nodes.push(self.group_dialog_node(draft, state)?),
            Some(DIALOG_USER_DELETE) => {
                nodes.push(delete_dialog_node(
                    "users_delete_dialog",
                    "Delete user",
                    &view_selected_user(draft, state),
                    "users_delete_no",
                    "users_delete_yes",
                )?)
            }
            Some(DIALOG_GROUP_DELETE) => {
                nodes.push(delete_dialog_node(
                    "groups_delete_dialog",
                    "Delete group",
                    &view_selected_group(draft, state),
                    "groups_delete_no",
                    "groups_delete_yes",
                )?)
            }
            _ => {}
        }
        let mut builder = ViewBuilder::new("Security > Users & Groups");
        for node in nodes {
            builder = builder.push(node)?;
        }
        Ok(builder.build())
    }

    fn tabs_node(tab: &str) -> Result<ViewNode, ProtocolError> {
        let mut node = view_node("users_tabs", ViewNodeKind::Choice)?;
        node.label = Some("Tabs".to_owned());
        node.value = Some(json!(tab));
        node.help = Some("Use [ and ] to switch between Users and Groups".to_owned());
        node.extensions.insert(
            BINDING_EXTENSION.to_owned(),
            json!({"capability": "users.tab", "argument": "tab"}),
        );
        node.extensions
            .insert(OPTIONS_EXTENSION.to_owned(), json!([TAB_USERS, TAB_GROUPS]));
        node.extensions
            .insert(EPHEMERAL_EXTENSION.to_owned(), json!(true));
        node.extensions
            .insert(TABS_EXTENSION.to_owned(), json!(true));
        Ok(node)
    }

    fn users_table_node(draft: &Value, state: &UsersState) -> Result<ViewNode, ProtocolError> {
        let selected = view_selected_user(draft, state);
        let mut rows = vec![json!([
            "User",
            "UID",
            "Group",
            "Shell",
            "Password",
            "Autologin"
        ])];
        for user in &state.users {
            let primary = group_name_for_gid(state, user.gid);
            let autologin = state.autologin_enabled && state.autologin_user == user.name;
            rows.push(json!([
                cell(&user.name, Some("accent")),
                user.uid.to_string(),
                primary,
                user.shell.clone(),
                cell(
                    if user.password_set { "set" } else { "locked" },
                    Some(if user.password_set { "success" } else { "warning" })
                ),
                cell(
                    if autologin { "yes" } else { "no" },
                    Some(if autologin { "success" } else { "muted" })
                )
            ]));
        }
        let mut table = view_node("users_table", ViewNodeKind::Table)?;
        table.value = Some(Value::Array(rows));
        table.help = Some(
            "↑↓ selects an account · Enter opens its editor · Add user creates an account · Del deletes the selected account"
                .to_owned(),
        );
        table.extensions.insert(
            SELECTION_EXTENSION.to_owned(),
            json!({
                "capability": "users.select",
                "argument": "name",
                "key_column": 0,
                "selected": selected,
                "ephemeral": true
            }),
        );
        table.extensions.insert(
            DELETE_EXTENSION.to_owned(),
            json!({"capability": "users.delete_request", "argument": "name"}),
        );
        table
            .extensions
            .insert(TABLE_FILL_EXTENSION.to_owned(), json!(true));
        Ok(table)
    }

    fn groups_table_node(draft: &Value, state: &UsersState) -> Result<ViewNode, ProtocolError> {
        let selected = view_selected_group(draft, state);
        let mut rows = vec![json!(["Group", "GID", "Primary users", "Members"])];
        for group in &state.groups {
            let primary: Vec<&str> = state
                .users
                .iter()
                .filter(|user| user.gid == group.gid)
                .map(|user| user.name.as_str())
                .collect();
            rows.push(json!([
                cell(&group.name, Some("accent")),
                group.gid.to_string(),
                if primary.is_empty() {
                    "—".to_owned()
                } else {
                    primary.join(", ")
                },
                if group.members.is_empty() {
                    "—".to_owned()
                } else {
                    group.members.join(", ")
                }
            ]));
        }
        let mut table = view_node("groups_table", ViewNodeKind::Table)?;
        table.value = Some(Value::Array(rows));
        table.help = Some(
            "↑↓ selects a group · Enter opens its editor · Add group creates a group · Del deletes the selected group"
                .to_owned(),
        );
        table.extensions.insert(
            SELECTION_EXTENSION.to_owned(),
            json!({
                "capability": "groups.select",
                "argument": "name",
                "key_column": 0,
                "selected": selected,
                "ephemeral": true
            }),
        );
        table.extensions.insert(
            DELETE_EXTENSION.to_owned(),
            json!({"capability": "groups.delete_request", "argument": "name"}),
        );
        table
            .extensions
            .insert(TABLE_FILL_EXTENSION.to_owned(), json!(true));
        Ok(table)
    }

    fn user_dialog_node(
        &self,
        draft: &Value,
        state: &UsersState,
    ) -> Result<ViewNode, ProtocolError> {
        let selected = view_selected_user(draft, state);
        let form = view_user_form(draft, state);
        let existing_user = if selected == NEW_USER_ROW {
            None
        } else {
            state.users.iter().find(|user| user.name == selected)
        };
        let is_root = existing_user.is_some_and(|user| user.name == "root");
        let mut children = Vec::new();
        if selected == NEW_USER_ROW {
            children.push(field_node(
                "user_name",
                "Username",
                ViewNodeKind::Text,
                json!(form_str(&form, "name")),
                "users.configure",
                "name",
                "Login name: letters, digits, . _ - (max 31); cannot be changed later.",
                None,
            )?);
        } else {
            children.push(readonly_node("user_name", "Username", json!(selected))?);
        }
        if is_root {
            children.push(readonly_node(
                "user_uid",
                "UID",
                json!(form_u32(&form, "uid").unwrap_or(0)),
            )?);
        } else {
            children.push(field_node(
                "user_uid",
                "UID",
                ViewNodeKind::Numeric,
                json!(form_u32(&form, "uid").unwrap_or_else(|| {
                    next_regular_id(state.users.iter().map(|user| user.uid))
                })),
                "users.configure",
                "uid",
                "Regular UID 1000–59999; must be unique. UID 0 belongs to root.",
                None,
            )?);
        }
        let primary = form_str(&form, "primary_group");
        if is_root {
            children.push(readonly_node(
                "user_primary_group",
                "Primary group",
                json!(group_name_for_gid(state, 0)),
            )?);
        } else {
            let mut groups: Vec<String> = state
                .groups
                .iter()
                .map(|group| group.name.clone())
                .collect();
            groups.sort();
            if selected == NEW_USER_ROW && !groups.iter().any(|group| group == CREATE_GROUP) {
                groups.insert(0, CREATE_GROUP.to_owned());
            }
            children.push(field_node(
                "user_primary_group",
                "Primary group",
                ViewNodeKind::Choice,
                json!(primary),
                "users.configure",
                "primary_group",
                "Group that owns new files; '+ Create matching group' creates one named after the user.",
                Some(groups),
            )?);
        }
        if is_root {
            children.push(readonly_node(
                "user_home",
                "Home",
                json!(form_str(&form, "home")),
            )?);
        } else {
            children.push(field_node(
                "user_home",
                "Home",
                ViewNodeKind::Text,
                json!(form_str(&form, "home")),
                "users.configure",
                "home",
                "Absolute home directory; leave empty for /home/<username>. Created on Apply.",
                None,
            )?);
        }
        let shell = form_str(&form, "shell");
        if is_root {
            children.push(readonly_node("user_shell", "Shell", json!(shell))?);
        } else {
            let mut shells: BTreeSet<String> = self.backend.shells()?.into_iter().collect();
            if !shell.is_empty() {
                shells.insert(shell.clone());
            }
            for user in &state.users {
                if !user.shell.is_empty() {
                    shells.insert(user.shell.clone());
                }
            }
            shells.insert(DEFAULT_SHELL.to_owned());
            children.push(field_node(
                "user_shell",
                "Shell",
                ViewNodeKind::Choice,
                json!(shell),
                "users.configure",
                "shell",
                "Executable login shell; a TUI app path is also valid. Enter opens a searchable list.",
                Some(shells.into_iter().collect()),
            )?);
        }
        let password_help = if form
            .get("password")
            .and_then(Value::as_str)
            .is_some_and(|password| !password.is_empty())
        {
            "A new password is staged; it is hashed with SHA-512 crypt on Apply. Never shown or logged."
        } else if selected == NEW_USER_ROW {
            "Required for a new user. Masked input; hashed with SHA-512 crypt only on Apply."
        } else {
            "Leave both password fields empty to keep the current password. Masked; hashed with SHA-512 crypt on Apply."
        };
        children.push(field_node(
            "user_password",
            "Password",
            ViewNodeKind::Secret,
            json!(""),
            "users.configure",
            "password",
            password_help,
            None,
        )?);
        children.push(field_node(
            "user_password_confirm",
            "Confirm password",
            ViewNodeKind::Secret,
            json!(""),
            "users.configure",
            "password_confirm",
            "Repeat the new password. Both fields must match; empty keeps an existing password.",
            None,
        )?);
        if is_root {
            children.push(readonly_node(
                "user_autologin",
                "Console autologin",
                json!(if form_bool(&form, "autologin") {
                    "enabled"
                } else {
                    "disabled"
                }),
            )?);
            children.push(help_node(
                "user_root_help",
                "Root identity fields are protected. Only the root password can be changed.",
            )?);
        } else {
            children.push(field_node(
                "user_autologin",
                "Console autologin",
                ViewNodeKind::Boolean,
                json!(form_bool(&form, "autologin")),
                "users.configure",
                "autologin",
                "Start this account automatically on the console; only one account can be enabled.",
                None,
            )?);
        }
        children.push(apply_node("users_apply", "Apply")?);
        children.push(dialog_cancel_node("users_cancel", "Cancel")?);
        let mut dialog = view_node("users_dialog", ViewNodeKind::Dialogs)?;
        dialog.title = Some(if selected == NEW_USER_ROW {
            "New user".to_owned()
        } else {
            format!("Edit user · {selected}")
        });
        dialog.children = children;
        Ok(dialog)
    }

    fn group_dialog_node(
        &self,
        draft: &Value,
        state: &UsersState,
    ) -> Result<ViewNode, ProtocolError> {
        let selected = view_selected_group(draft, state);
        let form = view_group_form(draft, state);
        let existing_group = if selected == NEW_GROUP_ROW {
            None
        } else {
            state.groups.iter().find(|group| group.name == selected)
        };
        let is_root = existing_group.is_some_and(|group| group.name == "root" || group.gid == 0);
        let primary_users: Vec<&str> = existing_group
            .map(|group| {
                state
                    .users
                    .iter()
                    .filter(|user| user.gid == group.gid)
                    .map(|user| user.name.as_str())
                    .collect()
            })
            .unwrap_or_default();
        let gid_locked = is_root || !primary_users.is_empty();
        let mut children = Vec::new();
        if is_root {
            children.push(readonly_node(
                "group_name",
                "Group name",
                json!(form_str(&form, "name")),
            )?);
        } else {
            children.push(field_node(
                "group_name",
                "Group name",
                ViewNodeKind::Text,
                json!(form_str(&form, "name")),
                "groups.configure",
                "name",
                "Group name: letters, digits, . _ - (max 31); must be unique.",
                None,
            )?);
        }
        if gid_locked {
            children.push(readonly_node(
                "group_gid",
                "GID",
                json!(form_u32(&form, "gid").unwrap_or(0)),
            )?);
            children.push(help_node(
                "group_gid_lock_help",
                if is_root {
                    "The root group is protected and must keep GID 0."
                } else {
                    "GID is locked while users use this group as their primary group."
                },
            )?);
        } else {
            children.push(field_node(
                "group_gid",
                "GID",
                ViewNodeKind::Numeric,
                json!(form_u32(&form, "gid").unwrap_or_else(|| {
                    next_regular_id(state.groups.iter().map(|group| group.gid))
                })),
                "groups.configure",
                "gid",
                "Regular GID 1000–59999; must be unique. GID 0 belongs to root.",
                None,
            )?);
        }
        if !state.users.is_empty() {
            let current_members: BTreeSet<String> = form_members(&form).into_iter().collect();
            let selected_member = state
                .users
                .iter()
                .find(|user| current_members.contains(&user.name))
                .map(|user| user.name.clone())
                .unwrap_or_else(|| state.users[0].name.clone());
            let mut member_rows = vec![json!(["User", "Member"])];
            for user in &state.users {
                let is_member = current_members.contains(&user.name);
                member_rows.push(json!([
                    cell(&user.name, Some("accent")),
                    {
                        "text": if is_member { "member" } else { "not member" },
                        "checked": is_member,
                        "tone": if is_member { "success" } else { "muted" }
                    }
                ]));
            }
            let mut members = view_node("group_members_table", ViewNodeKind::Table)?;
            members.title = Some("Members".to_owned());
            members.value = Some(Value::Array(member_rows));
            members.help = Some(
                "↑↓ selects a user · Space toggles group membership · changes stage until Apply"
                    .to_owned(),
            );
            members.extensions.insert(
                SELECTION_EXTENSION.to_owned(),
                json!({
                    "argument": "user",
                    "key_column": 0,
                    "selected": selected_member,
                    "ephemeral": true
                }),
            );
            members.extensions.insert(
                ABILITIES_EXTENSION.to_owned(),
                json!({
                    "version": 1,
                    "kind": "checkbox-table",
                    "row_key": {"column": 0, "argument": "user"},
                    "selected": selected_member,
                    "columns": [
                        {"id": "user", "label": "User", "kind": "text", "focusable": false},
                        {
                            "id": "member", "label": "Member", "kind": "checkbox", "focusable": true,
                            "on_tone": "success", "off_tone": "muted",
                            "toggle": {
                                "capability": "groups.member",
                                "arguments": {"user": "@row.key", "member": "@toggled"}
                            }
                        }
                    ],
                    "keys": {
                        "row_previous": "up", "row_next": "down",
                        "column_previous": "left", "column_next": "right",
                        "toggle": "space", "inspect": "enter"
                    },
                    "apply": {"label": "Apply"},
                    "discard": {"label": "Discard"}
                }),
            );
            members
                .extensions
                .insert(SPACING_EXTENSION.to_owned(), json!("compact"));
            children.push(members);
        } else {
            children.push(help_node(
                "group_members_empty_help",
                "No user accounts exist yet, so there are no members to toggle.",
            )?);
        }
        children.push(apply_node("groups_apply", "Apply")?);
        children.push(dialog_cancel_node("groups_cancel", "Cancel")?);
        let mut dialog = view_node("groups_dialog", ViewNodeKind::Dialogs)?;
        dialog.title = Some(if selected == NEW_GROUP_ROW {
            "New group".to_owned()
        } else {
            format!("Edit group · {selected}")
        });
        dialog.children = children;
        Ok(dialog)
    }
}

fn inline_action_node(
    id: &str,
    label: &str,
    capability: &str,
    arguments: Value,
) -> Result<ViewNode, ProtocolError> {
    let mut node = action_node(id, label, capability, Some(arguments))?;
    node.extensions
        .insert(INLINE_ACTION_EXTENSION.to_owned(), json!(true));
    Ok(node)
}

fn open_delete_dialog(
    draft: &mut Value,
    tab: &str,
    selected_key: &str,
    name: &str,
    dialog: &str,
) {
    let object = draft_map_mut(draft);
    object.insert("tab".to_owned(), json!(tab));
    object.insert(selected_key.to_owned(), json!(name));
    object.insert("dialog".to_owned(), json!(dialog));
    object.remove("user_form");
    object.remove("group_form");
    object.remove("action");
}

fn delete_dialog_node(
    id: &str,
    title_prefix: &str,
    name: &str,
    no_id: &str,
    yes_id: &str,
) -> Result<ViewNode, ProtocolError> {
    let mut children = Vec::new();
    children.push(help_node(
        &format!("{id}_question"),
        &format!("Delete {title_prefix} `{name}`? This cannot be undone."),
    )?);
    children.push(dialog_cancel_node(no_id, "No")?);
    children.push(apply_node(yes_id, "Yes")?);
    let mut dialog = view_node(id, ViewNodeKind::Dialogs)?;
    dialog.title = Some(format!("{title_prefix} · {name}"));
    dialog.children = children;
    Ok(dialog)
}

fn dialog_cancel_node(id: &str, label: &str) -> Result<ViewNode, ProtocolError> {
    let mut node = action_node(id, label, "users.dialog_cancel", Some(json!({})))?;
    node.extensions
        .insert(DIALOG_CANCEL_EXTENSION.to_owned(), json!(true));
    Ok(node)
}

struct SelectedAction {
    accounts: Accounts,
    action: AccountAction,
}

enum AccountAction {
    User(UserAction),
    Group(GroupAction),
}

fn action_summary(action: &AccountAction) -> Value {
    match action {
        AccountAction::User(UserAction::Add(spec)) => {
            json!({"operation": "add", "name": spec.name})
        }
        AccountAction::User(UserAction::Edit { name, .. }) => {
            json!({"operation": "edit", "name": name})
        }
        AccountAction::User(UserAction::Delete { name }) => {
            json!({"operation": "delete", "name": name})
        }
        AccountAction::Group(GroupAction::Add(spec)) => {
            json!({"operation": "add", "name": spec.name})
        }
        AccountAction::Group(GroupAction::Edit { name, .. }) => {
            json!({"operation": "edit", "name": name})
        }
        AccountAction::Group(GroupAction::Delete { name }) => {
            json!({"operation": "delete", "name": name})
        }
    }
}

fn action_plan(action: &AccountAction) -> ModulePlan {
    let summary = action_summary(action);
    let (kind, target) = match action {
        AccountAction::User(_) => ("users", "users.account"),
        AccountAction::Group(_) => ("groups", "groups.group"),
    };
    ModulePlan {
        diff: vec![PlanDiffEntry {
            target: format!("{kind}.action"),
            action: "set".to_owned(),
            field: None,
            before: Some(Value::Null),
            after: Some(summary.clone()),
            sensitive: false,
        }],
        steps: vec![PlanStep {
            step_id: format!("{kind}.action"),
            owner: "raven-module-users".to_owned(),
            target: target.to_owned(),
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
        targets: vec![target.to_owned()],
        warnings: Vec::new(),
        semantics: TransactionSemantics::Compensating,
        confirmation: None,
    }
}

impl SetupModule for UsersModule {
    fn descriptor(&self) -> Result<ClassDescriptor, ProtocolError> {
        Self::descriptor_inner()
    }

    fn probe(&self) -> Result<ProbeResult, ProtocolError> {
        let accounts = self.backend.load_accounts()?;
        let state = users_state(&accounts);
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
        if page != USERS_PAGE {
            return Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown users page `{page}`"),
            ));
        }
        let accounts = self.backend.load_accounts()?;
        let state = users_state(&accounts);
        self.view_page(draft, &state)
    }

    fn invoke(
        &mut self,
        draft: &mut Value,
        capability: &str,
        arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError> {
        match capability {
            "users.list" => {
                let accounts = self.backend.load_accounts()?;
                let state = users_state(&accounts);
                Ok(InvokeResult::query(
                    serde_json::to_value(state).map_err(|error| {
                        ProtocolError::new(ErrorCode::Operation, format!("users list: {error}"))
                    })?,
                ))
            }
            "users.tab" => {
                let tab = arg_string(arguments, "tab")?
                    .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "tab is required"))?;
                if tab != TAB_USERS && tab != TAB_GROUPS {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        format!("unknown users tab `{tab}`"),
                    ));
                }
                let object = draft_map_mut(draft);
                object.insert("tab".to_owned(), json!(tab));
                object.insert("dialog".to_owned(), Value::Null);
                object.remove("user_form");
                object.remove("group_form");
                object.remove("action");
                Ok(InvokeResult::mutation("draft"))
            }
            "users.action" => {
                let accounts = self.backend.load_accounts()?;
                let action = self.backend.build_action(&accounts, arguments)?;
                self.backend.validate_action(&accounts, &action)?;
                if !draft.is_object() {
                    let state = users_state(&accounts);
                    *draft = Self::persistent_from_state(&state);
                }
                if let Some(object) = draft.as_object_mut() {
                    object.insert("action".to_owned(), arguments.clone());
                    object.insert("dialog".to_owned(), Value::Null);
                    object.remove("user_form");
                    object.remove("group_form");
                }
                Ok(InvokeResult::mutation("draft"))
            }
            "users.dialog_cancel" => {
                let object = draft_map_mut(draft);
                object.insert("dialog".to_owned(), Value::Null);
                object.remove("user_form");
                object.remove("group_form");
                object.remove("action");
                Ok(InvokeResult::mutation("draft"))
            }
            "users.delete_request" => {
                let name = arg_string(arguments, "name")?
                    .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "name is required"))?;
                let accounts = self.backend.load_accounts()?;
                let action = UserAction::Delete { name: name.clone() };
                self.backend.validate_action(&accounts, &action)?;
                open_delete_dialog(draft, TAB_USERS, "selected_user", &name, DIALOG_USER_DELETE);
                Ok(InvokeResult::mutation("draft"))
            }
            "groups.delete_request" => {
                let name = arg_string(arguments, "name")?
                    .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "name is required"))?;
                let accounts = self.backend.load_accounts()?;
                let action = GroupAction::Delete { name: name.clone() };
                self.backend.validate_group_action(&accounts, &action)?;
                open_delete_dialog(draft, TAB_GROUPS, "selected_group", &name, DIALOG_GROUP_DELETE);
                Ok(InvokeResult::mutation("draft"))
            }
            "users.select" => {
                let name = arg_string(arguments, "name")?
                    .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "name is required"))?;
                let accounts = self.backend.load_accounts()?;
                let state = users_state(&accounts);
                if name != NEW_USER_ROW && !state.users.iter().any(|user| user.name == name) {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        format!("user `{name}` does not exist"),
                    ));
                }
                open_user_dialog(draft, &state, &name);
                Ok(InvokeResult::mutation("draft"))
            }
            "users.configure" => {
                let accounts = self.backend.load_accounts()?;
                let state = users_state(&accounts);
                configure_user(draft, &state, arguments)?;
                Ok(InvokeResult::mutation("draft"))
            }
            "groups.select" => {
                let name = arg_string(arguments, "name")?
                    .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "name is required"))?;
                let accounts = self.backend.load_accounts()?;
                let state = users_state(&accounts);
                if name != NEW_GROUP_ROW && !state.groups.iter().any(|group| group.name == name) {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        format!("group `{name}` does not exist"),
                    ));
                }
                open_group_dialog(draft, &state, &name);
                Ok(InvokeResult::mutation("draft"))
            }
            "groups.configure" => {
                let accounts = self.backend.load_accounts()?;
                let state = users_state(&accounts);
                configure_group(draft, &state, arguments)?;
                Ok(InvokeResult::mutation("draft"))
            }
            "groups.member" => {
                let accounts = self.backend.load_accounts()?;
                let state = users_state(&accounts);
                toggle_group_member(draft, &state, arguments)?;
                Ok(InvokeResult::mutation("draft"))
            }
            _ => Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown users capability `{capability}`"),
            )),
        }
    }

    fn validate(&self, draft: &Value) -> Result<ValidationResult, ProtocolError> {
        match self.selected_action(draft) {
            Ok(_) => Ok(ValidationResult {
                valid: true,
                errors: Vec::new(),
                warnings: Vec::new(),
                draft_revision: "draft".to_owned(),
            }),
            Err(error) if error.code == ErrorCode::Validation => Ok(ValidationResult {
                valid: false,
                errors: vec![ValidationIssue {
                    path: Some("action".to_owned()),
                    code: Some("invalid".to_owned()),
                    message: error.message,
                }],
                warnings: Vec::new(),
                draft_revision: "draft".to_owned(),
            }),
            Err(error) => Err(error),
        }
    }

    fn plan(&self, _base: &ProbeResult, draft: &Value) -> Result<ModulePlan, ProtocolError> {
        let Some(selected) = self.selected_action(draft)? else {
            return Ok(ModulePlan {
                diff: Vec::new(),
                steps: Vec::new(),
                targets: Vec::new(),
                warnings: Vec::new(),
                semantics: TransactionSemantics::Atomic,
                confirmation: None,
            });
        };
        Ok(action_plan(&selected.action))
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
        match self.selected_action(draft)? {
            Some(SelectedAction {
                accounts,
                action: AccountAction::User(action),
            }) => self.backend.apply_action(accounts, &action)?,
            Some(SelectedAction {
                accounts,
                action: AccountAction::Group(action),
            }) => self.backend.apply_group_action(accounts, &action)?,
            None => {}
        }
        Ok(ModuleApplied {
            applied: true,
            message: None,
        })
    }

    fn compensate(&mut self, prepared: &Value) -> Result<(), ProtocolError> {
        self.backend.restore(prepared)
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
