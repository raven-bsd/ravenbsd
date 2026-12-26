// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::sync::{Arc, Mutex};

use serde_json::json;

use super::{LiveServicesBackend, ServiceAction, ServiceInfo, ServicesBackend, ServicesModule};
use raven_setup::registry::SetupModule;
use raven_setup::sdk::view::{
    ABILITIES_EXTENSION, APPLY_ACTION_EXTENSION, EPHEMERAL_EXTENSION, SELECTION_EXTENSION,
};
use raven_setup::session::{ViewNode, ViewNodeKind};
use raven_setup::wire::ErrorCode;

#[derive(Clone)]
struct MemoryBackend {
    state: Arc<Mutex<Vec<ServiceInfo>>>,
    calls: Arc<Mutex<Vec<(String, ServiceAction)>>>,
    deny: Arc<Mutex<bool>>,
}

impl MemoryBackend {
    fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(vec![
                ServiceInfo {
                    name: "logd".to_owned(),
                    description: "Kernel and service log sink. Provides the log: scheme."
                        .to_owned(),
                    configured: true,
                    enabled: true,
                    required: true,
                    exec: Some("/usr/libexec/logd".to_owned()),
                    args: Vec::new(),
                    needs: Vec::new(),
                    provides: vec!["scheme:log".to_owned()],
                    restart_policy: "always".to_owned(),
                    max_restarts: 5,
                    restart_delay_ms: 200,
                    readiness: "scheme".to_owned(),
                    ready_timeout_ms: 5_000,
                    grants: vec!["initfs".to_owned()],
                    env_keys: vec!["RUST_LOG".to_owned()],
                    state: "running".to_owned(),
                    handle: Some(7),
                    restarts: 1,
                    generation: Some(2),
                },
                ServiceInfo {
                    name: "syslogd".to_owned(),
                    description: "System log daemon. Records logs and forwards them.".to_owned(),
                    configured: true,
                    enabled: false,
                    required: false,
                    exec: Some("/usr/libexec/syslogd".to_owned()),
                    args: vec!["-s".to_owned()],
                    needs: vec!["scheme:log".to_owned()],
                    provides: Vec::new(),
                    restart_policy: "on-failure".to_owned(),
                    max_restarts: 3,
                    restart_delay_ms: 250,
                    readiness: "none".to_owned(),
                    ready_timeout_ms: 1_000,
                    grants: Vec::new(),
                    env_keys: Vec::new(),
                    state: "stopped".to_owned(),
                    handle: None,
                    restarts: 0,
                    generation: Some(1),
                },
            ])),
            calls: Arc::new(Mutex::new(Vec::new())),
            deny: Arc::new(Mutex::new(false)),
        }
    }
}

impl ServicesBackend for MemoryBackend {
    fn list(&self) -> Result<Vec<ServiceInfo>, raven_setup::wire::ProtocolError> {
        Ok(self.state.lock().expect("state").clone())
    }

    fn control(
        &mut self,
        name: &str,
        action: ServiceAction,
    ) -> Result<(), raven_setup::wire::ProtocolError> {
        if *self.deny.lock().expect("deny") {
            return Err(raven_setup::wire::ProtocolError::new(
                ErrorCode::Denied,
                "simulated policy denial",
            ));
        }
        let mut state = self.state.lock().expect("state");
        let service = state
            .iter_mut()
            .find(|service| service.name == name)
            .ok_or_else(|| {
                raven_setup::wire::ProtocolError::new(ErrorCode::Validation, "unknown service")
            })?;
        match action {
            ServiceAction::Start => {
                service.state = "running".to_owned();
                service.handle = Some(8);
            }
            ServiceAction::Stop => {
                service.state = "stopped".to_owned();
                service.handle = None;
            }
            ServiceAction::Restart => {
                service.state = "running".to_owned();
                service.generation = Some(service.generation.unwrap_or(0) + 1);
                service.restarts += 1;
            }
            ServiceAction::Enable => service.enabled = true,
            ServiceAction::Disable => service.enabled = false,
        }
        self.calls
            .lock()
            .expect("calls")
            .push((name.to_owned(), action));
        Ok(())
    }

    fn snapshot(&self) -> Result<serde_json::Value, raven_setup::wire::ProtocolError> {
        let state = self.state.lock().expect("state").clone();
        Ok(json!({
            "services": state.iter().map(|service| serde_json::to_value(service).expect("json")).collect::<Vec<_>>()
        }))
    }

    fn restore(
        &mut self,
        snapshot: &serde_json::Value,
    ) -> Result<(), raven_setup::wire::ProtocolError> {
        let services: Vec<ServiceInfo> = serde_json::from_value(snapshot["services"].clone())
            .map_err(|error| {
                raven_setup::wire::ProtocolError::new(ErrorCode::Rollback, error.to_string())
            })?;
        *self.state.lock().expect("state") = services;
        Ok(())
    }
}

/// Mimics the live backend: `status()` refreshes the cached service's generation.
#[derive(Clone)]
struct CacheRefreshingBackend {
    inner: MemoryBackend,
}

impl ServicesBackend for CacheRefreshingBackend {
    fn list(&self) -> Result<Vec<ServiceInfo>, raven_setup::wire::ProtocolError> {
        self.inner.list()
    }

    fn status(&self, name: &str) -> Result<ServiceInfo, raven_setup::wire::ProtocolError> {
        let mut state = self.inner.state.lock().expect("state");
        let service = state
            .iter_mut()
            .find(|service| service.name == name)
            .ok_or_else(|| {
                raven_setup::wire::ProtocolError::new(ErrorCode::Validation, "unknown service")
            })?;
        service.generation = Some(service.generation.unwrap_or(0) + 1);
        Ok(service.clone())
    }

    fn control(
        &mut self,
        name: &str,
        action: ServiceAction,
    ) -> Result<(), raven_setup::wire::ProtocolError> {
        self.inner.control(name, action)
    }

    fn snapshot(&self) -> Result<serde_json::Value, raven_setup::wire::ProtocolError> {
        self.inner.snapshot()
    }

    fn restore(
        &mut self,
        snapshot: &serde_json::Value,
    ) -> Result<(), raven_setup::wire::ProtocolError> {
        self.inner.restore(snapshot)
    }
}

#[test]
fn descriptor_exposes_service_cli_commands() {
    let module = ServicesModule::new(MemoryBackend::new());
    let descriptor = module.descriptor().expect("descriptor");
    let names: Vec<&str> = descriptor
        .cli_commands
        .iter()
        .map(|command| command.name.as_str())
        .collect();
    assert_eq!(
        names,
        ["list", "status", "describe", "start", "stop", "restart", "enable", "disable"]
    );
    let restart = descriptor
        .cli_commands
        .iter()
        .find(|command| command.name == "restart")
        .expect("restart command");
    assert_eq!(restart.capability, "services.action");
    assert_eq!(restart.positional, ["name"]);
    assert_eq!(restart.defaults.get("action"), Some(&json!("restart")));
    let list = descriptor
        .cli_commands
        .iter()
        .find(|command| command.name == "list")
        .expect("list command");
    assert_eq!(list.capability, "services.list");
    assert!(list.positional.is_empty());
    assert!(list.defaults.is_empty());
}

#[test]
fn revision_ignores_runtime_refresh_and_tracks_persistent_enable_state() {
    let backend = MemoryBackend::new();
    let state = backend.state.clone();
    let mut module = ServicesModule::new(CacheRefreshingBackend {
        inner: backend.clone(),
    });
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(
            &mut draft,
            "services.toggle",
            &json!({"name": "logd", "field": "restart", "value": true}),
        )
        .expect("stage restart");
    let plan = module.plan(&base, &draft).expect("plan");
    assert_eq!(plan.steps.len(), 1);
    assert_eq!(plan.steps[0].action, "restart");
    // Planning called status(), which advanced the live generation. The class revision must
    // stay bound to persistent state so ControlPlane's pre-apply probe does not return ESTALE.
    assert_eq!(
        module.probe().expect("probe after plan").revision,
        base.revision
    );
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module
        .apply(&draft, &plan.steps, &prepared)
        .expect("apply restart");

    let after_apply = module.probe().expect("probe after apply");
    let revision = after_apply.revision.clone();
    {
        let mut state = state.lock().expect("state");
        state[0].state = "stopped".to_owned();
        state[0].handle = Some(4242);
        state[0].restarts += 5;
        state[0].generation = Some(99);
        state[1].state = "running".to_owned();
        state[1].generation = Some(100);
    }
    assert_eq!(
        module.probe().expect("runtime probe").revision,
        revision,
        "runtime observations must not change the class revision"
    );
    {
        let mut state = state.lock().expect("state");
        state[1].enabled = true;
    }
    assert_ne!(
        module.probe().expect("enable probe").revision,
        revision,
        "persistent enable state must change the class revision"
    );
    assert!(
        backend
            .calls
            .lock()
            .expect("calls")
            .contains(&("logd".to_owned(), ServiceAction::Restart))
    );
}

#[test]
fn maps_status_lists_services_and_rejects_invalid_service() {
    let mut module = ServicesModule::new(MemoryBackend::new());
    let descriptor = module.descriptor().expect("descriptor");
    assert_eq!(descriptor.id, "services");
    assert_eq!(descriptor.pages[0].id, "services");
    let probe = module.probe().expect("probe");
    assert_eq!(probe.persistent["selected"], "logd");
    assert_eq!(probe.persistent["filter"], "all");
    let mut draft = probe.persistent.clone();
    let list = module
        .invoke(&mut draft, "services.list", &json!({}))
        .expect("list");
    let listed = list.result.expect("result");
    assert_eq!(listed["services"][0]["name"], "logd");
    assert_eq!(listed["services"][0]["state"], "running");
    assert_eq!(listed["services"][0]["restarts"], 1);
    assert_eq!(listed["services"][1]["name"], "syslogd");
    let status = module
        .invoke(&mut draft, "services.status", &json!({"name": "syslogd"}))
        .expect("status");
    assert_eq!(status.result.expect("result")["enabled"], false);
    let error = module
        .invoke(&mut draft, "services.status", &json!({"name": "missing"}))
        .expect_err("unknown service");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = module
        .invoke(
            &mut draft,
            "services.action",
            &json!({"name": "bad/name", "action": "start"}),
        )
        .expect_err("invalid name");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = module
        .invoke(
            &mut draft,
            "services.action",
            &json!({"name": "logd", "action": "frobnicate"}),
        )
        .expect_err("invalid action");
    assert_eq!(error.code, ErrorCode::Validation);
    let view = module.view(&probe.persistent, "services").expect("view");
    let table = find_node(&view.nodes, "services_table").expect("services table");
    assert_eq!(table.kind, ViewNodeKind::Table);
    assert_eq!(
        table.value.as_ref().expect("rows")[0],
        json!(["Service", "State", "Enabled", "Restart", "Restarts"])
    );
    let state_cell = &table.value.as_ref().expect("rows")[1][1];
    assert_eq!(state_cell["text"], "running");
    assert_eq!(state_cell["checked"], true);
    assert_eq!(state_cell["tone"], "success");
    let enabled_cell = &table.value.as_ref().expect("rows")[1][2];
    assert_eq!(enabled_cell["checked"], true);
    assert_eq!(enabled_cell["tone"], "success");
    let selection = table
        .extensions
        .get(SELECTION_EXTENSION)
        .expect("selection");
    assert_eq!(selection["selected"], "logd");
    assert_eq!(selection["info_format"], "markdown");
    let abilities = table
        .extensions
        .get(ABILITIES_EXTENSION)
        .expect("abilities");
    assert_eq!(abilities["version"], 1);
    assert_eq!(abilities["kind"], "checkbox-table");
    assert_eq!(abilities["columns"][1]["kind"], "checkbox");
    assert_eq!(
        abilities["columns"][1]["toggle"]["capability"],
        "services.toggle"
    );
    assert_eq!(abilities["columns"][2]["kind"], "checkbox");
    assert_eq!(abilities["inspect"]["capability"], "services.describe");
    let filter = find_node(&view.nodes, "services_filter").expect("filter");
    assert_eq!(
        filter.extensions.get(EPHEMERAL_EXTENSION),
        Some(&json!(true))
    );
    let apply = find_node(&view.nodes, "services_apply").expect("apply action");
    assert_eq!(
        apply.extensions.get(APPLY_ACTION_EXTENSION),
        Some(&json!(true))
    );
    for removed in [
        "services_info",
        "services_start",
        "services_stop",
        "services_restart",
        "services_enable",
        "services_disable",
    ] {
        assert!(
            find_node(&view.nodes, removed).is_none(),
            "{removed} removed"
        );
    }
}

#[test]
fn checkbox_toggles_stage_plan_apply_and_revert_to_clean_state() {
    let mut module = ServicesModule::new(MemoryBackend::new());
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(
            &mut draft,
            "services.toggle",
            &json!({"name": "syslogd", "field": "state", "value": true}),
        )
        .expect("toggle state");
    module
        .invoke(
            &mut draft,
            "services.toggle",
            &json!({"name": "syslogd", "field": "enabled", "value": true}),
        )
        .expect("toggle enabled");
    let view = module.view(&draft, "services").expect("view");
    let table = find_node(&view.nodes, "services_table").expect("table");
    let rows = table
        .value
        .as_ref()
        .and_then(serde_json::Value::as_array)
        .expect("rows");
    let row = rows
        .iter()
        .find(|row| row[0]["text"] == "syslogd")
        .expect("syslogd row");
    assert_eq!(row[1]["checked"], true);
    assert_eq!(row[1]["text"], "stopped");
    assert_eq!(row[2]["checked"], true);
    let plan = module.plan(&base, &draft).expect("plan");
    assert_eq!(plan.steps.len(), 2);
    assert_eq!(plan.steps[0].action, "start");
    assert_eq!(plan.steps[1].action, "enable");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module.apply(&draft, &plan.steps, &prepared).expect("apply");
    let status = module
        .invoke(&mut draft, "services.status", &json!({"name": "syslogd"}))
        .expect("status");
    let status = status.result.expect("status result");
    assert_eq!(status["state"], "running");
    assert_eq!(status["enabled"], true);

    // A fresh probe/draft starts clean; restart is a one-shot neutral checkbox.
    draft = module.probe().expect("after apply").persistent.clone();
    assert_eq!(draft["pending"], json!({}));
    let view = module.view(&draft, "services").expect("clean view");
    let table = find_node(&view.nodes, "services_table").expect("table");
    assert_eq!(
        table.value.as_ref().expect("rows")[1][3]["checked"],
        false,
        "restart is off by default"
    );
    module
        .invoke(
            &mut draft,
            "services.toggle",
            &json!({"name": "syslogd", "field": "restart", "value": true}),
        )
        .expect("stage restart");
    let view = module.view(&draft, "services").expect("restart view");
    let table = find_node(&view.nodes, "services_table").expect("table");
    let restart_row = table
        .value
        .as_ref()
        .and_then(serde_json::Value::as_array)
        .expect("rows")
        .iter()
        .find(|row| row[0]["text"] == "syslogd")
        .expect("syslogd row");
    assert_eq!(restart_row[3]["checked"], true);
    let plan = module
        .plan(&module.probe().expect("probe"), &draft)
        .expect("plan");
    assert_eq!(plan.steps.len(), 1);
    assert_eq!(plan.steps[0].action, "restart");
    module
        .invoke(
            &mut draft,
            "services.toggle",
            &json!({"name": "syslogd", "field": "restart", "value": false}),
        )
        .expect("clear restart");
    assert!(
        module
            .plan(&module.probe().expect("probe"), &draft)
            .expect("plan")
            .steps
            .is_empty()
    );
    module
        .invoke(
            &mut draft,
            "services.toggle",
            &json!({"name": "syslogd", "field": "state", "value": false}),
        )
        .expect("stage stop");
    module
        .invoke(
            &mut draft,
            "services.toggle",
            &json!({"name": "syslogd", "field": "enabled", "value": false}),
        )
        .expect("stage disable");
    assert_eq!(
        module
            .plan(&module.probe().expect("probe"), &draft)
            .expect("plan")
            .steps
            .len(),
        2
    );
    module
        .invoke(
            &mut draft,
            "services.toggle",
            &json!({"name": "syslogd", "field": "state", "value": true}),
        )
        .expect("revert stop");
    module
        .invoke(
            &mut draft,
            "services.toggle",
            &json!({"name": "syslogd", "field": "enabled", "value": true}),
        )
        .expect("revert disable");
    assert!(
        module
            .plan(&module.probe().expect("probe"), &draft)
            .expect("plan")
            .steps
            .is_empty()
    );
    let error = module
        .invoke(
            &mut draft,
            "services.toggle",
            &json!({"name": "missing", "field": "state", "value": true}),
        )
        .expect_err("unknown service");
    assert_eq!(error.code, ErrorCode::Validation);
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

#[test]
fn manifest_descriptions_filter_selection_and_markdown_info_work() {
    let mut module = ServicesModule::new(MemoryBackend::new());
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    let described = module
        .invoke(&mut draft, "services.describe", &json!({"name": "logd"}))
        .expect("describe");
    let markdown = described.result.expect("result")["markdown"]
        .as_str()
        .expect("markdown")
        .to_owned();
    assert!(markdown.contains("# logd"), "{markdown}");
    assert!(
        markdown.contains("## What is this service doing?"),
        "{markdown}"
    );
    assert!(
        markdown.contains("Kernel and service log sink."),
        "{markdown}"
    );
    assert!(markdown.contains("## Do we need it?"), "{markdown}");
    assert!(markdown.contains("Needed by:** `syslogd`"), "{markdown}");
    assert!(markdown.contains("scheme:log"), "{markdown}");

    module
        .invoke(&mut draft, "services.filter", &json!({"filter": "stopped"}))
        .expect("filter");
    let filtered_probe = module.probe().expect("probe filtered");
    assert_eq!(filtered_probe.persistent["filter"], "stopped");
    assert_eq!(filtered_probe.persistent["selected"], "syslogd");
    let view = module
        .view(&filtered_probe.persistent, "services")
        .expect("view");
    let table = find_node(&view.nodes, "services_table").expect("table");
    let rows = table
        .value
        .as_ref()
        .and_then(serde_json::Value::as_array)
        .expect("rows");
    assert_eq!(rows.len(), 2, "header plus one stopped service");
    assert_eq!(rows[1][0]["text"], "syslogd");

    module
        .invoke(&mut draft, "services.select", &json!({"name": "logd"}))
        .expect("select");
    let selected_probe = module.probe().expect("probe selected");
    assert_eq!(selected_probe.persistent["selected"], "logd");
    assert_eq!(selected_probe.persistent["filter"], "stopped");

    // Applying an action keeps the selected service and the active filter.
    module
        .invoke(&mut draft, "services.action", &json!({"action": "enable"}))
        .expect("stage enable");
    let plan = module.plan(&selected_probe, &draft).expect("plan");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module.apply(&draft, &plan.steps, &prepared).expect("apply");
    let after = module.probe().expect("after");
    assert_eq!(after.persistent["selected"], "logd");
    assert_eq!(after.persistent["filter"], "stopped");

    let error = module
        .invoke(&mut draft, "services.filter", &json!({"filter": "bogus"}))
        .expect_err("bad filter");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = module
        .invoke(&mut draft, "services.describe", &json!({"name": "missing"}))
        .expect_err("unknown describe");
    assert_eq!(error.code, ErrorCode::Validation);
}

#[test]
fn lifecycle_enable_compensation_and_denied_transition_are_reported() {
    let backend = MemoryBackend::new();
    let mut module = ServicesModule::new(backend.clone());
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(
            &mut draft,
            "services.action",
            &json!({"name": "syslogd", "action": "start"}),
        )
        .expect("stage start");
    assert!(module.validate(&draft).expect("validate").valid);
    let plan = module.plan(&base, &draft).expect("plan");
    assert_eq!(plan.steps.len(), 1);
    assert_eq!(plan.steps[0].action, "start");
    assert!(plan.warnings[0].contains("progress"));
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module.apply(&draft, &plan.steps, &prepared).expect("apply");
    let status = module
        .invoke(&mut draft, "services.status", &json!({"name": "syslogd"}))
        .expect("status after start");
    let status = status.result.expect("status result");
    assert_eq!(status["state"], "running");
    assert_eq!(status["handle"], 8);
    module.compensate(&prepared).expect("compensate");
    let status = module
        .invoke(&mut draft, "services.status", &json!({"name": "syslogd"}))
        .expect("status after restore");
    assert_eq!(status.result.expect("status result")["state"], "stopped");

    // Ordered multi-action progress across enable and restart.
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(
            &mut draft,
            "services.action",
            &json!({"name": "syslogd", "action": "enable"}),
        )
        .expect("stage enable");
    let plan = module.plan(&base, &draft).expect("plan");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module
        .apply(&draft, &plan.steps, &prepared)
        .expect("apply enable");
    let status = module
        .invoke(&mut draft, "services.status", &json!({"name": "syslogd"}))
        .expect("status after enable");
    assert_eq!(status.result.expect("status result")["enabled"], true);
    let after_enable = module.probe().expect("after enable");
    let mut draft = after_enable.persistent.clone();
    module
        .invoke(
            &mut draft,
            "services.action",
            &json!({"name": "logd", "action": "restart"}),
        )
        .expect("stage restart");
    let plan = module.plan(&after_enable, &draft).expect("plan");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module
        .apply(&draft, &plan.steps, &prepared)
        .expect("apply restart");
    let status = module
        .invoke(&mut draft, "services.status", &json!({"name": "logd"}))
        .expect("status after restart");
    assert_eq!(status.result.expect("status result")["generation"], 3);
    let calls = backend.calls.lock().expect("calls").clone();
    assert_eq!(
        calls,
        vec![
            ("syslogd".to_owned(), ServiceAction::Start),
            ("syslogd".to_owned(), ServiceAction::Enable),
            ("logd".to_owned(), ServiceAction::Restart),
        ]
    );

    *backend.deny.lock().expect("deny") = true;
    let current = module.probe().expect("probe");
    let mut draft = current.persistent.clone();
    module
        .invoke(
            &mut draft,
            "services.action",
            &json!({"name": "logd", "action": "stop"}),
        )
        .expect("stage stop");
    let plan = module.plan(&current, &draft).expect("plan");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    let error = module
        .apply(&draft, &plan.steps, &prepared)
        .expect_err("denied");
    assert_eq!(error.code, ErrorCode::Denied);
}

#[test]
fn live_backend_reads_manifests_updates_enable_file_and_is_honest_about_host_lifecycle() {
    let root = std::env::temp_dir().join(format!("raven-module-services-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let services_dir = root.join("etc/services.d");
    std::fs::create_dir_all(&services_dir).expect("services dir");
    std::fs::write(
        services_dir.join("logd.toml"),
        "name = \"logd\"\ndescription = \"log sink\"\nexec = \"/usr/libexec/logd\"\n",
    )
    .expect("logd manifest");
    std::fs::write(
        services_dir.join("syslogd.toml"),
        "name = \"syslogd\"\ndescription = \"system log daemon\"\nexec = \"/usr/libexec/syslogd\"\nenable = false\n",
    )
    .expect("syslogd manifest");
    let mut backend = LiveServicesBackend::at(&root);
    let services = backend.list().expect("list");
    assert_eq!(services.len(), 2);
    assert_eq!(services[0].name, "logd");
    assert_eq!(services[0].state, "unavailable");
    assert!(services[0].enabled);
    backend
        .control("logd", ServiceAction::Disable)
        .expect("disable");
    assert!(!backend.status("logd").expect("status").enabled);
    backend
        .control("logd", ServiceAction::Enable)
        .expect("enable");
    assert!(backend.status("logd").expect("status").enabled);
    let snapshot = backend.snapshot().expect("snapshot");
    backend
        .control("logd", ServiceAction::Disable)
        .expect("disable again");
    backend.restore(&snapshot).expect("restore");
    assert!(backend.status("logd").expect("restored").enabled);
    let error = backend
        .control("missing", ServiceAction::Stop)
        .expect_err("unknown service");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = backend
        .control("logd", ServiceAction::Start)
        .expect_err("host lifecycle unsupported");
    assert_eq!(error.code, ErrorCode::Unsupported);
    let _ = std::fs::remove_dir_all(&root);
}
