// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Visual firewall configuration backed by `/etc/pf.conf`.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use raven_setup::catalog::{CapabilityDescriptor, CapabilityKind, ClassDescriptor};
use raven_setup::registry::{ModuleApplied, ModulePlan, SetupModule};
use raven_setup::sdk::view::{
    BINDING_EXTENSION, DELETE_EXTENSION, DIALOG_CANCEL_EXTENSION, INLINE_ACTION_EXTENSION,
    OPTIONS_EXTENSION, SELECTION_EXTENSION, TABLE_FILL_EXTENSION, action_node, apply_node,
    view_node,
};
use raven_setup::sdk::{DescriptorBuilder, ViewBuilder};
use raven_setup::session::{
    InvokeResult, PlanDiffEntry, PlanStep, ProbeResult, StateCategory, ValidationIssue,
    ValidationResult, View, ViewNode, ViewNodeKind,
};
use raven_setup::transaction::TransactionSemantics;
use raven_setup::wire::{ErrorCode, ProtocolError};

use super::firewall::{
    ACTION_OPTIONS, BROKEN_MESSAGE, DIRECTION_OPTIONS, FirewallRule, NETWORK_OPTIONS, RuleAction,
    RuleForm, SERVICE_OPTIONS, parse_rules, serialize_rules,
};
use super::manifest::manifest;

const PAGE_FIREWALL: &str = "firewall";
const CAP_ADD: &str = "security.firewall.add";
const CAP_EDIT: &str = "security.firewall.edit";
const CAP_CONFIGURE: &str = "security.firewall.configure";
const CAP_DELETE: &str = "security.firewall.delete_request";
const CAP_CANCEL: &str = "security.firewall.cancel";
const DIALOG_RULE: &str = "rule";
const DIALOG_DELETE: &str = "delete";
const RULE_MODE_ADD: &str = "add";
const RULE_MODE_EDIT: &str = "edit";

/// Security backend contract.
pub trait SecurityBackend: Send {
    /// Read the current firewall configuration text, or `None` when absent.
    fn read_rules(&self) -> Result<Option<String>, ProtocolError>;
    /// Atomically write the firewall configuration text or remove it when `None`.
    fn write_rules(&self, rules: Option<&str>) -> Result<(), ProtocolError>;
}

/// Live file backend rooted on the system or a test tree.
#[derive(Clone, Debug)]
pub struct LiveSecurityBackend {
    path: PathBuf,
}

impl LiveSecurityBackend {
    /// Production backend at `/etc/pf.conf`.
    pub fn new() -> Self {
        Self {
            path: PathBuf::from("/etc/pf.conf"),
        }
    }

    /// Backend with an explicit path.
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Ruleset path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Default for LiveSecurityBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl SecurityBackend for LiveSecurityBackend {
    fn read_rules(&self) -> Result<Option<String>, ProtocolError> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => Ok(Some(text)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("cannot read firewall configuration: {error}"),
            )),
        }
    }

    fn write_rules(&self, rules: Option<&str>) -> Result<(), ProtocolError> {
        match rules {
            Some(rules) => {
                let parent = self.path.parent().unwrap_or_else(|| Path::new("."));
                std::fs::create_dir_all(parent).map_err(|error| {
                    ProtocolError::new(
                        ErrorCode::Apply,
                        format!("cannot create firewall configuration directory: {error}"),
                    )
                })?;
                let temp = self.path.with_file_name(format!(
                    ".{}.tmp-{}",
                    self.path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("pf.conf"),
                    std::process::id()
                ));
                let result = (|| -> Result<(), ProtocolError> {
                    let mut file = std::fs::OpenOptions::new()
                        .create(true)
                        .truncate(true)
                        .write(true)
                        .open(&temp)
                        .map_err(apply_io)?;
                    file.write_all(rules.as_bytes()).map_err(apply_io)?;
                    file.sync_all().map_err(apply_io)?;
                    drop(file);
                    std::fs::rename(&temp, &self.path).map_err(apply_io)?;
                    if let Ok(dir) = std::fs::File::open(parent) {
                        let _ = dir.sync_all();
                    }
                    Ok(())
                })();
                if result.is_err() {
                    let _ = std::fs::remove_file(&temp);
                }
                result
            }
            None => match std::fs::remove_file(&self.path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(apply_io(error)),
            },
        }
    }
}

fn apply_io(error: std::io::Error) -> ProtocolError {
    ProtocolError::new(
        ErrorCode::Apply,
        format!("firewall configuration I/O error: {error}"),
    )
}

struct Snapshot {
    raw: Option<String>,
    rules: Result<Vec<FirewallRule>, ()>,
}

enum PendingChange {
    Add(FirewallRule),
    Edit {
        index: usize,
        before: FirewallRule,
        after: FirewallRule,
    },
    Delete {
        index: usize,
        rule: FirewallRule,
    },
}

/// Security module implementation.
pub struct SecurityModule {
    backend: Box<dyn SecurityBackend>,
}

impl SecurityModule {
    /// Construct with an explicit backend.
    pub fn new(backend: impl SecurityBackend + 'static) -> Self {
        Self {
            backend: Box::new(backend),
        }
    }

    /// Construct the live module.
    pub fn live() -> Self {
        Self::new(LiveSecurityBackend::new())
    }

    fn descriptor_inner() -> Result<ClassDescriptor, ProtocolError> {
        let manifest = manifest();
        let empty = json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        });
        let mutation = |id: &str, summary: &str, schema: Value| CapabilityDescriptor {
            id: id.to_owned(),
            kind: CapabilityKind::Mutation,
            summary: summary.to_owned(),
            schema,
            semantics: Some(TransactionSemantics::Compensating),
            confirmed_commit: None,
        };
        let add = mutation(CAP_ADD, "Open the new firewall rule editor", empty.clone());
        let edit = mutation(
            CAP_EDIT,
            "Open the selected firewall rule editor",
            json!({
                "type": "object",
                "properties": {"rule": {"type": "string"}},
                "required": ["rule"],
                "additionalProperties": false
            }),
        );
        let configure = mutation(
            CAP_CONFIGURE,
            "Stage visual firewall rule fields",
            json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string"},
                    "direction": {"type": "string"},
                    "network": {"type": "string"},
                    "service": {"type": "string"},
                    "port": {"type": "string"},
                    "source": {"type": "string"},
                    "destination": {"type": "string"}
                },
                "additionalProperties": false
            }),
        );
        let delete_request = mutation(
            CAP_DELETE,
            "Open the delete confirmation for a firewall rule",
            json!({
                "type": "object",
                "properties": {"rule": {"type": "string"}},
                "required": ["rule"],
                "additionalProperties": false
            }),
        );
        let cancel = mutation(CAP_CANCEL, "Close the active rule dialog", empty);
        Ok(DescriptorBuilder::new(&manifest)?
            .state_model(vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ])?
            .page(PAGE_FIREWALL, "Firewall", 10)?
            .capability(add)?
            .capability(edit)?
            .capability(configure)?
            .capability(delete_request)?
            .capability(cancel)?
            .build())
    }

    fn load_snapshot(&self) -> Result<Snapshot, ProtocolError> {
        let raw = self.backend.read_rules()?;
        let rules = match &raw {
            Some(text) => parse_rules(text).map_err(|_| ()),
            None => Err(()),
        };
        Ok(Snapshot { raw, rules })
    }

    fn validate_rules(rules: &str) -> Result<(), ProtocolError> {
        raven_pfctl::parse_config(rules)
            .map(|_| ())
            .map_err(|error| {
                ProtocolError::new(
                    ErrorCode::Validation,
                    format!("firewall configuration:{}: {}", error.line, error.message),
                )
            })
    }

    fn broken_error() -> ProtocolError {
        ProtocolError::new(ErrorCode::Validation, BROKEN_MESSAGE)
    }

    fn validation_error(message: impl Into<String>) -> ProtocolError {
        ProtocolError::new(ErrorCode::Validation, message)
    }

    fn draft_change(
        &self,
        draft: &Value,
    ) -> Result<Option<(PendingChange, Vec<FirewallRule>)>, ProtocolError> {
        let Some(dialog) = dialog_kind(draft) else {
            return Ok(None);
        };
        let snapshot = self.load_snapshot()?;
        let rules = snapshot.rules.map_err(|()| Self::broken_error())?;
        match dialog {
            DIALOG_RULE => {
                let form = view_rule_form(draft);
                let rule = form.to_rule().map_err(Self::validation_error)?;
                let mode = draft
                    .get("rule_mode")
                    .and_then(Value::as_str)
                    .unwrap_or(RULE_MODE_ADD);
                let change = match mode {
                    RULE_MODE_ADD => PendingChange::Add(rule),
                    RULE_MODE_EDIT => {
                        let index = view_rule_index(draft);
                        let before = rules.get(index).cloned().ok_or_else(|| {
                            Self::validation_error(
                                "This rule no longer exists. Reload the page and try again.",
                            )
                        })?;
                        PendingChange::Edit {
                            index,
                            before,
                            after: rule,
                        }
                    }
                    _ => return Err(Self::validation_error("Unknown rule editor mode.")),
                };
                Ok(Some((change, rules)))
            }
            DIALOG_DELETE => {
                let index = view_rule_index(draft);
                let rule = rules.get(index).cloned().ok_or_else(|| {
                    Self::validation_error(
                        "This rule no longer exists. Reload the page and try again.",
                    )
                })?;
                Ok(Some((PendingChange::Delete { index, rule }, rules)))
            }
            _ => Ok(None),
        }
    }

    fn view_rules(draft: &Value, rules: &[FirewallRule]) -> Result<View, ProtocolError> {
        let mut nodes = Vec::new();
        nodes.push(inline_action_node(
            "firewall_add",
            "Add rule",
            CAP_ADD,
            json!({}),
        )?);
        nodes.push(Self::rules_table_node(draft, rules)?);
        match dialog_kind(draft) {
            Some(DIALOG_RULE) => nodes.push(Self::rule_dialog_node(draft)?),
            Some(DIALOG_DELETE) => {
                let index = view_rule_index(draft);
                let summary = rules
                    .get(index)
                    .map(FirewallRule::summary)
                    .unwrap_or_else(|| "this rule".to_owned());
                nodes.push(delete_dialog_node(&summary)?);
            }
            _ => {}
        }
        let mut builder = ViewBuilder::new("Security > Firewall");
        for node in nodes {
            builder = builder.push(node)?;
        }
        Ok(builder.build())
    }

    fn rules_table_node(draft: &Value, rules: &[FirewallRule]) -> Result<ViewNode, ProtocolError> {
        let selected = view_selected(draft, rules);
        let mut rows = vec![json!([
            "#", "Action", "Dir", "Network", "Service", "From/To"
        ])];
        for (index, rule) in rules.iter().enumerate() {
            let tone = match rule.action {
                RuleAction::Allow => "success",
                RuleAction::Block => "error",
            };
            rows.push(json!([
                (index + 1).to_string(),
                cell(rule.action_label(), Some(tone)),
                rule.direction_short_label(),
                rule.network_short_label(),
                rule.table_service_label(),
                rule.addresses_label()
            ]));
        }
        let mut table = view_node("firewall_rules", ViewNodeKind::Table)?;
        table.value = Some(Value::Array(rows));
        table.help = Some(
            "Rules are checked top to bottom; anything unmatched is blocked · Enter edits · Del deletes"
                .to_owned(),
        );
        table.extensions.insert(
            SELECTION_EXTENSION.to_owned(),
            json!({
                "capability": CAP_EDIT,
                "argument": "rule",
                "key_column": 0,
                "selected": selected,
                "ephemeral": true
            }),
        );
        table.extensions.insert(
            DELETE_EXTENSION.to_owned(),
            json!({"capability": CAP_DELETE, "argument": "rule"}),
        );
        table
            .extensions
            .insert(TABLE_FILL_EXTENSION.to_owned(), json!(true));
        Ok(table)
    }

    fn rule_dialog_node(draft: &Value) -> Result<ViewNode, ProtocolError> {
        let form = view_rule_form(draft);
        let mode = draft
            .get("rule_mode")
            .and_then(Value::as_str)
            .unwrap_or(RULE_MODE_ADD);
        let index = view_rule_index(draft);
        let children = vec![
            field_node(
                "firewall_rule_action",
                "Action",
                ViewNodeKind::Choice,
                json!(form.action),
                "action",
                "Allow matching traffic or block it.",
                Some(ACTION_OPTIONS.to_vec()),
            )?,
            field_node(
                "firewall_rule_direction",
                "Direction",
                ViewNodeKind::Choice,
                json!(form.direction),
                "direction",
                "Incoming reaches this computer; Outgoing leaves it.",
                Some(DIRECTION_OPTIONS.to_vec()),
            )?,
            field_node(
                "firewall_rule_network",
                "Network",
                ViewNodeKind::Choice,
                json!(form.network),
                "network",
                "Where the rule applies; Loopback is this computer only.",
                Some(NETWORK_OPTIONS.to_vec()),
            )?,
            field_node(
                "firewall_rule_service",
                "Service",
                ViewNodeKind::Choice,
                json!(form.service),
                "service",
                "Pick a common service or a custom TCP/UDP port.",
                Some(SERVICE_OPTIONS.to_vec()),
            )?,
            field_node(
                "firewall_rule_port",
                "Port",
                ViewNodeKind::Text,
                json!(form.port),
                "port",
                "Only for custom ports; leave empty for any port.",
                None,
            )?,
            field_node(
                "firewall_rule_source",
                "From",
                ViewNodeKind::Text,
                json!(form.source),
                "source",
                "Empty means anywhere; or enter one IP address or network.",
                None,
            )?,
            field_node(
                "firewall_rule_destination",
                "To",
                ViewNodeKind::Text,
                json!(form.destination),
                "destination",
                "Empty means anywhere; or enter one IP address or network.",
                None,
            )?,
            apply_node("firewall_apply", "Apply")?,
            dialog_cancel_node("firewall_cancel", "Cancel")?,
        ];
        let mut dialog = view_node("firewall_rule_dialog", ViewNodeKind::Dialogs)?;
        dialog.title = Some(if mode == RULE_MODE_EDIT {
            format!("Edit rule · {}", index + 1)
        } else {
            "New rule".to_owned()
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
    argument: &str,
    help: &str,
    options: Option<Vec<&'static str>>,
) -> Result<ViewNode, ProtocolError> {
    let mut node = view_node(id, kind)?;
    node.label = Some(label.to_owned());
    node.value = Some(value);
    node.help = Some(help.to_owned());
    node.extensions.insert(
        BINDING_EXTENSION.to_owned(),
        json!({"capability": CAP_CONFIGURE, "argument": argument}),
    );
    if let Some(options) = options {
        node.extensions
            .insert(OPTIONS_EXTENSION.to_owned(), json!(options));
    }
    Ok(node)
}

fn help_node(id: &str, text: &str) -> Result<ViewNode, ProtocolError> {
    let mut node = view_node(id, ViewNodeKind::Help)?;
    node.help = Some(text.to_owned());
    Ok(node)
}

fn delete_dialog_node(summary: &str) -> Result<ViewNode, ProtocolError> {
    let mut children = Vec::new();
    children.push(help_node(
        "firewall_delete_question",
        &format!("Delete \"{summary}\"? This cannot be undone."),
    )?);
    children.push(dialog_cancel_node("firewall_delete_no", "No")?);
    children.push(apply_node("firewall_delete_yes", "Yes")?);
    let mut dialog = view_node("firewall_delete_dialog", ViewNodeKind::Dialogs)?;
    dialog.title = Some("Delete rule".to_owned());
    dialog.children = children;
    Ok(dialog)
}

fn dialog_cancel_node(id: &str, label: &str) -> Result<ViewNode, ProtocolError> {
    let mut node = action_node(id, label, CAP_CANCEL, Some(json!({})))?;
    node.extensions
        .insert(DIALOG_CANCEL_EXTENSION.to_owned(), json!(true));
    Ok(node)
}

fn dialog_kind(draft: &Value) -> Option<&str> {
    draft
        .get("dialog")
        .and_then(Value::as_str)
        .filter(|dialog| *dialog == DIALOG_RULE || *dialog == DIALOG_DELETE)
}

fn view_selected(draft: &Value, rules: &[FirewallRule]) -> String {
    let selected = draft.get("selected").and_then(Value::as_str);
    if let Some(selected) = selected
        && let Ok(number) = selected.parse::<usize>()
        && number >= 1
        && number <= rules.len()
    {
        return selected.to_owned();
    }
    if rules.is_empty() {
        String::new()
    } else {
        "1".to_owned()
    }
}

fn view_rule_form(draft: &Value) -> RuleForm {
    draft
        .get("rule_form")
        .and_then(|value| serde_json::from_value(value.clone()).ok())
        .unwrap_or_default()
}

fn view_rule_index(draft: &Value) -> usize {
    draft
        .get("rule_index")
        .and_then(Value::as_u64)
        .and_then(|index| usize::try_from(index).ok())
        .unwrap_or(0)
}

fn draft_map_mut(draft: &mut Value) -> &mut Map<String, Value> {
    if !draft.is_object() {
        *draft = json!({});
    }
    draft.as_object_mut().expect("draft object")
}

fn arg_string(arguments: &Value, key: &str) -> Result<String, ProtocolError> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| SecurityModule::validation_error(format!("`{key}` is required")))
}

fn rule_key_to_index(key: &str) -> Result<usize, ProtocolError> {
    let number = key
        .parse::<usize>()
        .map_err(|_| SecurityModule::validation_error("Invalid rule selection."))?;
    number
        .checked_sub(1)
        .ok_or_else(|| SecurityModule::validation_error("Invalid rule selection."))
}

impl SetupModule for SecurityModule {
    fn descriptor(&self) -> Result<ClassDescriptor, ProtocolError> {
        Self::descriptor_inner()
    }

    fn probe(&self) -> Result<ProbeResult, ProtocolError> {
        let snapshot = self.load_snapshot()?;
        let observed = match &snapshot.rules {
            Ok(rules) => json!({"status": "ok", "rules": rules}),
            Err(()) => json!({"status": "broken", "rules": []}),
        };
        let persistent = observed.clone();
        Ok(ProbeResult {
            class: "security".to_owned(),
            revision: revision_for(snapshot.raw.as_deref()),
            state_model: vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ],
            observed,
            running: persistent.clone(),
            persistent,
            differences: Vec::new(),
            updated_at: timestamp(),
        })
    }

    fn view(&self, draft: &Value, page: &str) -> Result<View, ProtocolError> {
        if page != PAGE_FIREWALL {
            return Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown security page `{page}`"),
            ));
        }
        let snapshot = self.load_snapshot()?;
        match snapshot.rules {
            Ok(rules) => Self::view_rules(draft, &rules),
            Err(()) => {
                let node = help_node(
                    "firewall_unavailable",
                    "Editing is disabled until the configuration is repaired.",
                )?;
                Ok(ViewBuilder::new("Security > Firewall").push(node)?.build())
            }
        }
    }

    fn invoke(
        &mut self,
        draft: &mut Value,
        capability: &str,
        arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError> {
        match capability {
            CAP_ADD => {
                let snapshot = self.load_snapshot()?;
                snapshot.rules.map_err(|()| Self::broken_error())?;
                let object = draft_map_mut(draft);
                object.insert("dialog".to_owned(), json!(DIALOG_RULE));
                object.insert("rule_mode".to_owned(), json!(RULE_MODE_ADD));
                object.remove("rule_index");
                object.insert("rule_form".to_owned(), json!(RuleForm::default()));
                object.insert("selected".to_owned(), json!("1"));
                Ok(InvokeResult::mutation("draft"))
            }
            CAP_EDIT => {
                let key = arg_string(arguments, "rule")?;
                let index = rule_key_to_index(&key)?;
                let snapshot = self.load_snapshot()?;
                let rules = snapshot.rules.map_err(|()| Self::broken_error())?;
                let rule = rules.get(index).ok_or_else(|| {
                    Self::validation_error(
                        "This rule no longer exists. Reload the page and try again.",
                    )
                })?;
                let form = RuleForm::from_rule(rule);
                let object = draft_map_mut(draft);
                object.insert("selected".to_owned(), json!(key));
                object.insert("dialog".to_owned(), json!(DIALOG_RULE));
                object.insert("rule_mode".to_owned(), json!(RULE_MODE_EDIT));
                object.insert("rule_index".to_owned(), json!(index));
                object.insert("rule_form".to_owned(), json!(form));
                Ok(InvokeResult::mutation("draft"))
            }
            CAP_CONFIGURE => {
                if dialog_kind(draft) != Some(DIALOG_RULE) {
                    return Err(Self::validation_error("No rule editor is open."));
                }
                let object = arguments.as_object().ok_or_else(|| {
                    Self::validation_error("Rule editor arguments must be an object.")
                })?;
                let mut form = view_rule_form(draft);
                for (key, value) in object {
                    let text = value
                        .as_str()
                        .ok_or_else(|| Self::validation_error(format!("`{key}` must be text.")))?;
                    form.apply_argument(key, text)
                        .map_err(Self::validation_error)?;
                }
                let draft = draft_map_mut(draft);
                draft.insert("rule_form".to_owned(), json!(form));
                Ok(InvokeResult::mutation("draft"))
            }
            CAP_DELETE => {
                let key = arg_string(arguments, "rule")?;
                let index = rule_key_to_index(&key)?;
                let snapshot = self.load_snapshot()?;
                let rules = snapshot.rules.map_err(|()| Self::broken_error())?;
                if index >= rules.len() {
                    return Err(Self::validation_error(
                        "This rule no longer exists. Reload the page and try again.",
                    ));
                }
                let object = draft_map_mut(draft);
                object.insert("selected".to_owned(), json!(key));
                object.insert("dialog".to_owned(), json!(DIALOG_DELETE));
                object.insert("rule_index".to_owned(), json!(index));
                object.remove("rule_mode");
                object.remove("rule_form");
                Ok(InvokeResult::mutation("draft"))
            }
            CAP_CANCEL => {
                let object = draft_map_mut(draft);
                object.remove("dialog");
                object.remove("rule_mode");
                object.remove("rule_index");
                object.remove("rule_form");
                Ok(InvokeResult::mutation("draft"))
            }
            _ => Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown security capability `{capability}`"),
            )),
        }
    }

    fn validate(&self, draft: &Value) -> Result<ValidationResult, ProtocolError> {
        let result = match dialog_kind(draft) {
            Some(DIALOG_RULE) => view_rule_form(draft)
                .to_rule()
                .map(|_| ())
                .map_err(Self::validation_error),
            Some(DIALOG_DELETE) => Ok(()),
            _ => {
                let snapshot = self.load_snapshot()?;
                match snapshot.rules {
                    Ok(_) => Ok(()),
                    Err(()) => Err(Self::broken_error()),
                }
            }
        };
        match result {
            Ok(()) => Ok(ValidationResult {
                valid: true,
                errors: Vec::new(),
                warnings: Vec::new(),
                draft_revision: "draft".to_owned(),
            }),
            Err(error) if error.code == ErrorCode::Validation => Ok(ValidationResult {
                valid: false,
                errors: vec![ValidationIssue {
                    path: None,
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
        let Some((change, _rules)) = self.draft_change(draft)? else {
            return Ok(empty_plan());
        };
        let (action, before, after) = match &change {
            PendingChange::Add(rule) => ("add", None, Some(json!(rule.summary()))),
            PendingChange::Edit { before, after, .. } => {
                if before == after {
                    return Ok(empty_plan());
                }
                (
                    "edit",
                    Some(json!(before.summary())),
                    Some(json!(after.summary())),
                )
            }
            PendingChange::Delete { rule, .. } => ("delete", Some(json!(rule.summary())), None),
        };
        Ok(ModulePlan {
            diff: vec![PlanDiffEntry {
                target: "firewall.rule".to_owned(),
                action: action.to_owned(),
                field: Some("rule".to_owned()),
                before: before.clone(),
                after: after.clone(),
                sensitive: false,
            }],
            steps: vec![PlanStep {
                step_id: "security.firewall".to_owned(),
                owner: "raven-module-security".to_owned(),
                target: "firewall.rule".to_owned(),
                action: action.to_owned(),
                field: Some("rule".to_owned()),
                before,
                after,
                sensitive: false,
                semantics: TransactionSemantics::Compensating,
                resources: vec!["firewall.rules".to_owned()],
                depends_on: Vec::new(),
            }],
            targets: vec!["firewall.rule".to_owned()],
            warnings: Vec::new(),
            semantics: TransactionSemantics::Compensating,
            confirmation: None,
        })
    }

    fn prepare(&mut self, _draft: &Value, _steps: &[PlanStep]) -> Result<Value, ProtocolError> {
        Ok(json!({"rules": self.backend.read_rules()?}))
    }

    fn apply(
        &mut self,
        draft: &Value,
        _steps: &[PlanStep],
        _prepared: &Value,
    ) -> Result<ModuleApplied, ProtocolError> {
        let Some((change, mut rules)) = self.draft_change(draft)? else {
            return Ok(ModuleApplied {
                applied: true,
                message: None,
            });
        };
        match change {
            PendingChange::Add(rule) => rules.insert(0, rule),
            PendingChange::Edit {
                index,
                before,
                after,
            } => {
                if rules.get(index) != Some(&before) {
                    return Err(ProtocolError::new(
                        ErrorCode::Conflict,
                        "The firewall changed. Reload the page and try again.",
                    ));
                }
                rules[index] = after;
            }
            PendingChange::Delete { index, rule } => {
                if rules.get(index) != Some(&rule) {
                    return Err(ProtocolError::new(
                        ErrorCode::Conflict,
                        "The firewall changed. Reload the page and try again.",
                    ));
                }
                rules.remove(index);
            }
        }
        let rules = serialize_rules(&rules).map_err(Self::validation_error)?;
        Self::validate_rules(&rules)
            .map_err(|error| ProtocolError::new(ErrorCode::Apply, error.message))?;
        self.backend.write_rules(Some(&rules))?;
        let after = self.backend.read_rules()?;
        if after.as_deref() != Some(rules.as_str()) {
            return Err(ProtocolError::new(
                ErrorCode::Apply,
                "firewall rules verification failed after apply",
            ));
        }
        Ok(ModuleApplied {
            applied: true,
            message: None,
        })
    }

    fn compensate(&mut self, prepared: &Value) -> Result<(), ProtocolError> {
        match prepared.get("rules") {
            Some(Value::String(rules)) => self.backend.write_rules(Some(rules)),
            Some(Value::Null) => self.backend.write_rules(None),
            _ => Err(ProtocolError::new(
                ErrorCode::Rollback,
                "missing firewall rules snapshot",
            )),
        }
    }
}

fn empty_plan() -> ModulePlan {
    ModulePlan {
        diff: Vec::new(),
        steps: Vec::new(),
        targets: Vec::new(),
        warnings: Vec::new(),
        semantics: TransactionSemantics::Atomic,
        confirmation: None,
    }
}

fn revision_for(rules: Option<&str>) -> String {
    let mut hash = 0xcbf29ce484222325_u64;
    if let Some(rules) = rules {
        for byte in rules.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
    } else {
        for byte in b"missing" {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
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
