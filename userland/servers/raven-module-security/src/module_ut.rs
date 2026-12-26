// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::{
    BROKEN_MESSAGE, CAP_ADD, CAP_CANCEL, CAP_CONFIGURE, CAP_DELETE, CAP_EDIT, CAP_TOGGLE,
    LiveSecurityBackend, SecurityBackend, SecurityModule,
};
use crate::firewall::{DISABLED_MARKER, RuleService, parse_document, parse_rules};
use raven_setup::catalog::CapabilityKind;
use raven_setup::registry::SetupModule;
use raven_setup::session::{ViewNode, ViewNodeKind};
use raven_setup::wire::ErrorCode;

#[derive(Default)]
struct MemoryState {
    rules: Mutex<Option<String>>,
    reloads: Mutex<Vec<Option<String>>>,
    fail_write: AtomicBool,
    fail_reload: AtomicBool,
    unsupported_reload: AtomicBool,
}

#[derive(Clone)]
struct MemoryBackend {
    state: Arc<MemoryState>,
}

impl MemoryBackend {
    fn new(initial: Option<&str>) -> Self {
        Self {
            state: Arc::new(MemoryState {
                rules: Mutex::new(initial.map(str::to_owned)),
                reloads: Mutex::new(Vec::new()),
                fail_write: AtomicBool::new(false),
                fail_reload: AtomicBool::new(false),
                unsupported_reload: AtomicBool::new(false),
            }),
        }
    }

    fn rules(&self) -> Option<String> {
        self.state.rules.lock().expect("rules").clone()
    }

    fn reloads(&self) -> Vec<Option<String>> {
        self.state.reloads.lock().expect("reloads").clone()
    }

    fn set_fail_reload(&self, fail: bool) {
        self.state.fail_reload.store(fail, Ordering::SeqCst);
    }

    fn set_unsupported_reload(&self, unsupported: bool) {
        self.state
            .unsupported_reload
            .store(unsupported, Ordering::SeqCst);
    }
}

impl SecurityBackend for MemoryBackend {
    fn read_rules(&self) -> Result<Option<String>, raven_setup::wire::ProtocolError> {
        Ok(self.rules())
    }

    fn write_rules(&self, rules: Option<&str>) -> Result<(), raven_setup::wire::ProtocolError> {
        if self.state.fail_write.load(Ordering::SeqCst) {
            return Err(raven_setup::wire::ProtocolError::new(
                ErrorCode::Apply,
                "simulated write failure",
            ));
        }
        *self.state.rules.lock().expect("rules") = rules.map(str::to_owned);
        Ok(())
    }

    fn reload_rules(&self) -> Result<(), raven_setup::wire::ProtocolError> {
        if self.state.unsupported_reload.load(Ordering::SeqCst) {
            return Err(raven_setup::wire::ProtocolError::new(
                ErrorCode::Unsupported,
                "simulated unsupported reload",
            ));
        }
        if self.state.fail_reload.load(Ordering::SeqCst) {
            return Err(raven_setup::wire::ProtocolError::new(
                ErrorCode::Apply,
                "simulated reload failure",
            ));
        }
        self.state
            .reloads
            .lock()
            .expect("reloads")
            .push(self.rules());
        Ok(())
    }
}

fn memory(initial: Option<&str>) -> MemoryBackend {
    MemoryBackend::new(initial)
}

fn default_rules() -> String {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../profiles/0.1.0-ufs.d/pf.conf");
    std::fs::read_to_string(path).expect("read profile pf.conf")
}

fn find_node<'a>(nodes: &'a [ViewNode], id: &str) -> Option<&'a ViewNode> {
    for node in nodes {
        if node.id == id {
            return Some(node);
        }
        if let Some(found) = find_node(&node.children, id) {
            return Some(found);
        }
    }
    None
}

fn node_text(node: &ViewNode) -> String {
    let mut text = String::new();
    if let Some(label) = &node.label {
        text.push_str(label);
    }
    if let Some(title) = &node.title {
        text.push_str(title);
    }
    if let Some(help) = &node.help {
        text.push_str(help);
    }
    if let Some(value) = &node.value {
        text.push_str(&value.to_string());
    }
    for child in &node.children {
        text.push_str(&node_text(child));
    }
    text
}

fn all_text(view: &raven_setup::session::View) -> String {
    view.nodes
        .iter()
        .map(node_text)
        .collect::<Vec<_>>()
        .join("\n")
}

fn open_add(module: &mut SecurityModule, draft: &mut Value) {
    module
        .invoke(draft, CAP_ADD, &json!({}))
        .expect("open add dialog");
}

fn configure(module: &mut SecurityModule, draft: &mut Value, arguments: Value) {
    module
        .invoke(draft, CAP_CONFIGURE, &arguments)
        .expect("configure rule");
}

#[test]
fn descriptor_has_one_visual_page_and_no_rbac_or_one_time_query() {
    let module = SecurityModule::new(memory(Some(&default_rules())));
    let descriptor = module.descriptor().expect("descriptor");
    assert_eq!(descriptor.id, "security");
    assert_eq!(descriptor.pages.len(), 1);
    assert_eq!(descriptor.pages[0].id, "firewall");
    assert_eq!(descriptor.pages[0].title, "Firewall");
    assert_eq!(
        descriptor
            .capabilities
            .iter()
            .map(|capability| capability.id.as_str())
            .collect::<Vec<_>>(),
        vec![
            CAP_ADD,
            CAP_EDIT,
            CAP_CONFIGURE,
            CAP_DELETE,
            CAP_CANCEL,
            CAP_TOGGLE
        ]
    );
    assert!(
        descriptor
            .capabilities
            .iter()
            .all(|capability| capability.kind == CapabilityKind::Mutation)
    );
    let text = serde_json::to_string(&descriptor).expect("descriptor json");
    assert!(!text.contains("access_control"));
    assert!(!text.contains("RBAC"));
    assert!(
        !text.contains("security.firewall\""),
        "no standalone status query"
    );

    let probe = module.probe().expect("probe");
    assert_eq!(probe.observed["status"], "ok");
    assert_eq!(probe.observed["enabled"], true);
    assert!(
        probe.observed["rules"]
            .as_array()
            .is_some_and(|rules| rules.len() == 20)
    );
}

#[test]
fn firewall_page_is_a_full_table_with_modal_editor_and_plain_language() {
    let backend = default_rules();
    let mut module = SecurityModule::new(memory(Some(&backend)));
    let probe = module.probe().expect("probe");
    let mut draft = probe.persistent.clone();
    let view = module.view(&draft, "firewall").expect("view");
    assert_eq!(view.title.as_deref(), Some("Security > Firewall"));

    let add = find_node(&view.nodes, "firewall_add").expect("add action");
    assert_eq!(add.kind, ViewNodeKind::Action);
    assert_eq!(
        add.extensions.get("x-setup-inline-action"),
        Some(&json!(true))
    );
    assert!(!add.extensions.contains_key("x-setup-immediate"));

    let toggle = find_node(&view.nodes, "firewall_toggle").expect("toggle action");
    assert_eq!(toggle.label.as_deref(), Some("Firewall: ON · turn off"));
    assert_eq!(
        toggle.extensions.get("x-setup-inline-action"),
        Some(&json!(true))
    );
    assert_eq!(
        toggle.extensions.get("x-setup-immediate"),
        Some(&json!(true))
    );

    let table = find_node(&view.nodes, "firewall_rules").expect("rules table");
    assert_eq!(table.kind, ViewNodeKind::Table);
    assert!(table.extensions.contains_key("x-setup-table-fill"));
    assert!(table.extensions.contains_key("x-setup-delete"));
    let selection = table
        .extensions
        .get("x-setup-selection")
        .expect("selection binding");
    assert_eq!(selection["capability"], CAP_EDIT);
    assert_eq!(selection["argument"], "rule");
    let rows = table
        .value
        .as_ref()
        .and_then(Value::as_array)
        .expect("rows");
    assert_eq!(rows.len(), 21, "header plus 20 visual rules");
    assert_eq!(
        rows[0],
        json!(["#", "Action", "Dir", "Network", "Service", "From/To"])
    );
    let table_text = table.value.as_ref().expect("table value").to_string();
    for raw in ["pass ", "block ", "proto ", "quick", "keep state", "port "] {
        assert!(!table_text.contains(raw), "raw syntax leaked: {raw}");
    }
    assert!(
        table
            .help
            .as_deref()
            .unwrap_or("")
            .contains("top to bottom")
    );
    assert!(
        table
            .help
            .as_deref()
            .unwrap_or("")
            .contains("unmatched is blocked")
    );

    let normal_text = all_text(&view);
    assert!(!normal_text.contains("pf.conf"));
    assert!(!normal_text.contains("RBAC"));
    assert!(!normal_text.contains("Access Control"));

    open_add(&mut module, &mut draft);
    let dialog_view = module.view(&draft, "firewall").expect("dialog view");
    let dialog = find_node(&dialog_view.nodes, "firewall_rule_dialog").expect("rule dialog");
    assert_eq!(dialog.kind, ViewNodeKind::Dialogs);
    assert_eq!(dialog.title.as_deref(), Some("New rule"));
    assert!(find_node(&dialog.children, "firewall_apply").is_some());
    let cancel = find_node(&dialog.children, "firewall_cancel").expect("cancel");
    assert_eq!(
        cancel.extensions.get("x-setup-dialog-cancel"),
        Some(&json!(true))
    );
    let action = find_node(&dialog.children, "firewall_rule_action").expect("action field");
    assert_eq!(action.label.as_deref(), Some("Action"));
    assert_eq!(
        action.extensions.get("x-setup-options"),
        Some(&json!(["Allow", "Block"]))
    );
    let service = find_node(&dialog.children, "firewall_rule_service").expect("service field");
    assert_eq!(
        service.extensions.get("x-setup-options"),
        Some(&json!([
            "Any traffic",
            "SSH",
            "HTTP",
            "HTTPS",
            "DNS",
            "NTP",
            "DHCP",
            "Ping",
            "Custom TCP port",
            "Custom UDP port"
        ]))
    );
    let dialog_text = all_text(&dialog_view);
    assert!(!dialog_text.contains("pf.conf"));
    assert!(!dialog_text.contains("proto "));
    assert!(!dialog_text.contains("quick"));
}

#[test]
fn add_edit_delete_apply_and_compensate_keep_visual_and_plain_plan_previews() {
    let original =
        "pass in quick on eth0 proto tcp from any to any port 22 keep state\nblock all\n";
    let backend = memory(Some(original));
    let mut module = SecurityModule::new(backend.clone());
    let probe = module.probe().expect("probe");
    let mut draft = probe.persistent.clone();

    open_add(&mut module, &mut draft);
    configure(
        &mut module,
        &mut draft,
        json!({
            "action": "Allow",
            "direction": "Incoming",
            "network": "Wired",
            "service": "HTTPS",
            "port": "",
            "source": "",
            "destination": ""
        }),
    );
    let plan = module.plan(&probe, &draft).expect("plan add");
    assert_eq!(plan.diff.len(), 1);
    let after = plan.diff[0]
        .after
        .as_ref()
        .expect("after")
        .as_str()
        .unwrap();
    assert!(after.contains("Allow incoming HTTPS on Wired"));
    let plan_text = serde_json::to_string(&plan).expect("plan json");
    assert!(!plan_text.contains("pass "));
    assert!(!plan_text.contains("proto "));
    assert!(!plan_text.contains("pf.conf"));
    assert_eq!(plan.steps[0].resources, vec!["firewall.rules"]);
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    let prepared_before = prepared.clone();
    module
        .apply(&draft, &plan.steps, &prepared)
        .expect("apply add");
    let stored = module.probe().expect("after add").persistent;
    let rules = parse_rules(backend.rules().expect("config").as_str()).expect("parse stored");
    assert_eq!(rules.len(), 2);
    assert_eq!(rules[0].service, RuleService::Https);
    assert_eq!(rules[0].action_label(), "Allow");
    assert_eq!(stored["rules"][0]["service"], "https");
    let reloads = backend.reloads();
    assert_eq!(reloads.len(), 1);
    let reloaded = parse_document(reloads[0].as_deref().expect("reloaded text")).unwrap();
    assert!(reloaded.enabled);
    assert_eq!(reloaded.rules[0].service, RuleService::Https);

    let mut draft = module.probe().expect("reprobe").persistent;
    module
        .invoke(&mut draft, CAP_EDIT, &json!({"rule": "2"}))
        .expect("edit rule 2");
    let edit_view = module.view(&draft, "firewall").expect("edit view");
    let edit_dialog = find_node(&edit_view.nodes, "firewall_rule_dialog").unwrap();
    assert_eq!(edit_dialog.title.as_deref(), Some("Edit rule · 2"));
    configure(
        &mut module,
        &mut draft,
        json!({"action": "Block", "service": "Custom TCP port", "port": "8080"}),
    );
    let edit_plan = module.plan(&probe, &draft).expect("plan edit");
    assert_eq!(edit_plan.diff.len(), 1);
    assert!(
        edit_plan.diff[0]
            .before
            .as_ref()
            .unwrap()
            .as_str()
            .unwrap()
            .contains("SSH")
    );
    let edit_after = edit_plan.diff[0].after.as_ref().unwrap().as_str().unwrap();
    assert!(
        edit_after.contains("Block incoming TCP 8080"),
        "unexpected edit summary: {edit_after}"
    );
    module
        .apply(&draft, &edit_plan.steps, &prepared)
        .expect("apply edit");
    let stored_rules = parse_rules(backend.rules().expect("config").as_str()).unwrap();
    assert_eq!(stored_rules[1].action_label(), "Block");
    assert_eq!(stored_rules[1].service_label(), "TCP 8080");
    assert_eq!(backend.reloads().len(), 2);

    let mut draft = module.probe().expect("reprobe").persistent;
    module
        .invoke(&mut draft, CAP_DELETE, &json!({"rule": "2"}))
        .expect("delete request");
    let delete_view = module.view(&draft, "firewall").expect("delete view");
    let delete_dialog = find_node(&delete_view.nodes, "firewall_delete_dialog").unwrap();
    assert_eq!(delete_dialog.title.as_deref(), Some("Delete rule"));
    assert!(find_node(&delete_dialog.children, "firewall_delete_no").is_some());
    assert!(find_node(&delete_dialog.children, "firewall_delete_yes").is_some());

    module
        .invoke(&mut draft, CAP_CANCEL, &json!({}))
        .expect("cancel delete");
    module
        .plan(&module.probe().unwrap(), &draft)
        .expect("cancelled plan");
    assert_eq!(
        parse_rules(backend.rules().expect("config").as_str())
            .unwrap()
            .len(),
        2
    );
    assert_eq!(backend.reloads().len(), 2, "cancel does not reload");

    module
        .invoke(&mut draft, CAP_DELETE, &json!({"rule": "2"}))
        .expect("delete request again");
    let delete_plan = module
        .plan(&module.probe().unwrap(), &draft)
        .expect("delete plan");
    assert_eq!(delete_plan.diff[0].action, "delete");
    assert!(delete_plan.diff[0].after.is_none());
    module
        .apply(&draft, &delete_plan.steps, &prepared)
        .expect("apply delete");
    assert_eq!(
        parse_rules(backend.rules().expect("config").as_str())
            .unwrap()
            .len(),
        1
    );
    assert_eq!(backend.reloads().len(), 3);

    module.compensate(&prepared_before).expect("compensate");
    assert_eq!(backend.rules().as_deref(), Some(original));
    assert_eq!(backend.reloads().len(), 4);
    assert_eq!(
        backend.reloads().last().cloned().flatten().as_deref(),
        Some(original)
    );
}

#[test]
fn toggle_off_and_on_preserve_rules_and_reload_live() {
    let original =
        "pass in quick on eth0 proto tcp from any to any port 22 keep state\nblock all\n";
    let backend = memory(Some(original));
    let mut module = SecurityModule::new(backend.clone());
    let probe = module.probe().expect("probe");
    let mut draft = probe.persistent.clone();

    module
        .invoke(&mut draft, CAP_TOGGLE, &json!({}))
        .expect("toggle off");
    let plan = module.plan(&probe, &draft).expect("off plan");
    assert_eq!(plan.diff[0].target, "firewall.enabled");
    assert_eq!(plan.diff[0].before, Some(json!("Enabled")));
    assert_eq!(plan.diff[0].after, Some(json!("Disabled")));
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module
        .apply(&draft, &plan.steps, &prepared)
        .expect("apply off");
    let off_probe = module.probe().expect("probe off");
    assert_eq!(off_probe.observed["enabled"], false);
    let off_draft = off_probe.persistent.clone();
    let view = module.view(&off_draft, "firewall").expect("off view");
    let toggle = find_node(&view.nodes, "firewall_toggle").expect("toggle");
    assert_eq!(toggle.label.as_deref(), Some("Firewall: OFF · turn on"));
    let table = find_node(&view.nodes, "firewall_rules").expect("table");
    assert!(
        table
            .help
            .as_deref()
            .unwrap_or("")
            .contains("Firewall is OFF")
    );

    let stored = parse_document(backend.rules().expect("config").as_str()).unwrap();
    assert!(!stored.enabled);
    assert_eq!(stored.rules.len(), 1, "rules are preserved while disabled");
    assert!(backend.rules().unwrap().starts_with(DISABLED_MARKER));
    assert!(
        backend.reloads()[0]
            .as_deref()
            .unwrap()
            .contains(DISABLED_MARKER)
    );

    // Editing a rule while disabled keeps the firewall disabled and preserves its new rule.
    let mut draft = module.probe().expect("reprobe off").persistent;
    open_add(&mut module, &mut draft);
    configure(
        &mut module,
        &mut draft,
        json!({"service": "HTTPS", "network": "Wired"}),
    );
    let edit_plan = module.plan(&module.probe().unwrap(), &draft).expect("plan");
    module
        .apply(&draft, &edit_plan.steps, &prepared)
        .expect("apply while off");
    let stored = parse_document(backend.rules().expect("config").as_str()).unwrap();
    assert!(!stored.enabled);
    assert_eq!(stored.rules.len(), 2);
    assert_eq!(stored.rules[0].service, RuleService::Https);

    let mut draft = module.probe().expect("reprobe off 2").persistent;
    module
        .invoke(&mut draft, CAP_TOGGLE, &json!({}))
        .expect("toggle on");
    let on_plan = module
        .plan(&module.probe().unwrap(), &draft)
        .expect("on plan");
    assert_eq!(on_plan.diff[0].before, Some(json!("Disabled")));
    assert_eq!(on_plan.diff[0].after, Some(json!("Enabled")));
    module
        .apply(&draft, &on_plan.steps, &prepared)
        .expect("apply on");
    let stored = parse_document(backend.rules().expect("config").as_str()).unwrap();
    assert!(stored.enabled);
    assert_eq!(stored.rules.len(), 2);
    assert!(!backend.rules().unwrap().contains(DISABLED_MARKER));
    assert_eq!(backend.reloads().len(), 3);
    let on_view = module
        .view(&module.probe().unwrap().persistent, "firewall")
        .expect("on view");
    assert_eq!(
        find_node(&on_view.nodes, "firewall_toggle")
            .unwrap()
            .label
            .as_deref(),
        Some("Firewall: ON · turn off")
    );
}

#[test]
fn reload_failure_leaves_apply_failed_and_compensation_restores_old_policy() {
    let original =
        "pass in quick on eth0 proto tcp from any to any port 22 keep state\nblock all\n";
    let backend = memory(Some(original));
    let mut module = SecurityModule::new(backend.clone());
    let probe = module.probe().expect("probe");
    let mut draft = probe.persistent.clone();
    open_add(&mut module, &mut draft);
    configure(
        &mut module,
        &mut draft,
        json!({"service": "HTTPS", "direction": "Outgoing"}),
    );
    let plan = module.plan(&probe, &draft).expect("plan");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    backend.set_fail_reload(true);
    let error = module
        .apply(&draft, &plan.steps, &prepared)
        .expect_err("reload fails");
    assert_eq!(error.code, ErrorCode::Apply);
    assert!(backend.rules().unwrap().contains("port 443"));
    assert!(backend.reloads().is_empty());

    backend.set_fail_reload(false);
    module.compensate(&prepared).expect("compensate");
    assert_eq!(backend.rules().as_deref(), Some(original));
    assert_eq!(backend.reloads().len(), 1);
    assert_eq!(backend.reloads()[0].as_deref(), Some(original));
}

#[test]
fn old_netd_unsupported_reload_rolls_back_without_second_reload_failure() {
    let original =
        "pass in quick on eth0 proto tcp from any to any port 22 keep state\nblock all\n";
    let backend = memory(Some(original));
    let mut module = SecurityModule::new(backend.clone());
    let probe = module.probe().expect("probe");
    let mut draft = probe.persistent.clone();
    open_add(&mut module, &mut draft);
    configure(
        &mut module,
        &mut draft,
        json!({"service": "HTTPS", "direction": "Outgoing"}),
    );
    let plan = module.plan(&probe, &draft).expect("plan");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    backend.set_unsupported_reload(true);
    let error = module
        .apply(&draft, &plan.steps, &prepared)
        .expect_err("reload unsupported");
    assert_eq!(error.code, ErrorCode::Unsupported);
    assert!(error.message.contains("unsupported reload"));
    module
        .compensate(&prepared)
        .expect("old policy already active");
    assert_eq!(backend.rules().as_deref(), Some(original));
    assert!(backend.reloads().is_empty());
}

#[test]
fn broken_external_config_shows_exact_message_and_blocks_editing() {
    let mut module = SecurityModule::new(memory(Some("block everything nonsense\n")));
    let probe = module.probe().expect("probe");
    assert_eq!(probe.observed["status"], "broken");
    assert_eq!(probe.observed["rules"], json!([]));
    let mut draft = probe.persistent.clone();
    let view = module.view(&draft, "firewall").expect("broken view");
    assert_eq!(view.nodes.len(), 1);
    assert_eq!(view.nodes[0].kind, ViewNodeKind::Help);
    let help = node_text(&view.nodes[0]);
    assert!(help.contains("Editing is disabled"));
    assert!(!all_text(&view).contains("block everything"));
    let validation = module.validate(&draft).expect("validate broken");
    assert!(!validation.valid);
    assert_eq!(validation.errors[0].message, BROKEN_MESSAGE);
    let stale_ok_draft = json!({"status": "ok", "enabled": true, "rules": []});
    let validation = module.validate(&stale_ok_draft).expect("validate reload");
    assert!(!validation.valid);
    assert_eq!(validation.errors[0].message, BROKEN_MESSAGE);

    let error = module
        .invoke(&mut draft, CAP_ADD, &json!({}))
        .expect_err("add blocked");
    assert_eq!(error.code, ErrorCode::Validation);
    assert_eq!(error.message, BROKEN_MESSAGE);
    let error = module
        .invoke(&mut draft, CAP_TOGGLE, &json!({}))
        .expect_err("toggle blocked");
    assert_eq!(error.message, BROKEN_MESSAGE);

    let missing = SecurityModule::new(memory(None));
    let probe = missing.probe().expect("missing probe");
    assert_eq!(probe.observed["status"], "broken");
    assert_eq!(
        missing.validate(&probe.persistent).unwrap().errors[0].message,
        BROKEN_MESSAGE
    );

    let tampered = format!("{DISABLED_MARKER}\nblock all\n");
    let broken = SecurityModule::new(memory(Some(&tampered)));
    let probe = broken.probe().expect("tampered probe");
    assert_eq!(probe.observed["status"], "broken");
}

#[test]
fn form_validation_reports_plain_messages_without_raw_syntax() {
    let mut module = SecurityModule::new(memory(Some(
        "pass quick on eth0 proto tcp from any to any port 22 keep state\nblock all\n",
    )));
    let mut draft = module.probe().expect("probe").persistent;
    open_add(&mut module, &mut draft);
    let error = module
        .invoke(
            &mut draft,
            CAP_CONFIGURE,
            &json!({"source": "not an address"}),
        )
        .expect_err("invalid source");
    assert_eq!(error.code, ErrorCode::Validation);
    assert!(
        error
            .message
            .contains("From must be a single IP address or network")
    );
    assert!(!error.message.contains("pf.conf"));

    let mut draft = module.probe().expect("reprobe").persistent;
    open_add(&mut module, &mut draft);
    configure(
        &mut module,
        &mut draft,
        json!({"service": "DHCP", "direction": "Both"}),
    );
    let validation = module.validate(&draft).expect("validate");
    assert!(!validation.valid);
    assert_eq!(
        validation.errors[0].message,
        "DHCP rules must be Incoming or Outgoing."
    );
    let error = module
        .plan(&module.probe().unwrap(), &draft)
        .expect_err("plan");
    assert_eq!(error.code, ErrorCode::Validation);
    assert!(!error.message.contains("pf.conf"));
}

#[test]
fn unchanged_edit_has_an_empty_plan() {
    let config = "pass quick on eth0 proto tcp from any to any port 22 keep state\nblock all\n";
    let mut module = SecurityModule::new(memory(Some(config)));
    let probe = module.probe().expect("probe");
    let mut draft = probe.persistent.clone();
    module
        .invoke(&mut draft, CAP_EDIT, &json!({"rule": "1"}))
        .expect("edit");
    let plan = module.plan(&probe, &draft).expect("plan");
    assert!(plan.steps.is_empty());
    assert!(plan.diff.is_empty());
}

#[test]
fn edit_apply_compensates_and_reloads() {
    let original =
        "pass in quick on eth0 proto tcp from any to any port 22 keep state\nblock all\n";
    let backend = memory(Some(original));
    let mut module = SecurityModule::new(backend.clone());
    let probe = module.probe().expect("probe");
    let mut draft = probe.persistent.clone();
    module
        .invoke(&mut draft, CAP_EDIT, &json!({"rule": "1"}))
        .expect("edit");
    configure(
        &mut module,
        &mut draft,
        json!({"action": "Block", "network": "Any interface", "service": "SSH"}),
    );
    let plan = module.plan(&probe, &draft).expect("plan");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module.apply(&draft, &plan.steps, &prepared).expect("apply");
    assert_eq!(backend.reloads().len(), 1);
    module.compensate(&prepared).expect("compensate");
    assert_eq!(backend.rules().as_deref(), Some(original));
    assert_eq!(
        module.probe().expect("probe").persistent["rules"][0]["network"],
        "wired"
    );
}

#[test]
fn live_file_backend_roundtrips_and_removes_ruleset() {
    let root = std::env::temp_dir().join(format!("raven-module-security-{}", std::process::id()));
    let path = root.join("pf.conf");
    let _ = std::fs::remove_dir_all(&root);
    let backend = LiveSecurityBackend::at(&path);
    assert_eq!(backend.read_rules().expect("empty"), None);
    backend
        .write_rules(Some("pass quick all\nblock all\n"))
        .expect("write");
    assert_eq!(
        backend.read_rules().expect("read").as_deref(),
        Some("pass quick all\nblock all\n")
    );
    backend.write_rules(None).expect("remove");
    assert_eq!(backend.read_rules().expect("gone"), None);
    let _ = std::fs::remove_dir_all(&root);
}
