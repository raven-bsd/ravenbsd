// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::sync::{Arc, Mutex};

use serde_json::json;

use super::{LiveServicesBackend, ServiceAction, ServiceInfo, ServicesBackend, ServicesModule};
use raven_setup::registry::SetupModule;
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
                    configured: true,
                    enabled: true,
                    exec: Some("/sbin/logd".to_owned()),
                    args: Vec::new(),
                    state: "running".to_owned(),
                    handle: Some(7),
                    restarts: 1,
                    generation: Some(2),
                },
                ServiceInfo {
                    name: "syslogd".to_owned(),
                    configured: true,
                    enabled: false,
                    exec: Some("/sbin/syslogd".to_owned()),
                    args: vec!["-s".to_owned()],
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

#[test]
fn maps_status_lists_services_and_rejects_invalid_service() {
    let mut module = ServicesModule::new(MemoryBackend::new());
    let descriptor = module.descriptor().expect("descriptor");
    assert_eq!(descriptor.id, "services");
    assert_eq!(descriptor.pages[0].id, "services");
    let probe = module.probe().expect("probe");
    assert_eq!(probe.persistent["services"][0]["name"], "logd");
    assert_eq!(probe.persistent["services"][0]["state"], "running");
    assert_eq!(probe.persistent["services"][0]["restarts"], 1);
    let mut draft = probe.persistent.clone();
    let list = module
        .invoke(&mut draft, "services.list", &json!({}))
        .expect("list");
    assert_eq!(
        list.result.expect("result")["services"][1]["name"],
        "syslogd"
    );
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
    assert!(
        view.nodes[0]
            .children
            .iter()
            .any(|node| node.id == "service_0")
    );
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
    let after = module.probe().expect("after");
    assert_eq!(after.persistent["services"][1]["state"], "running");
    assert_eq!(after.persistent["services"][1]["handle"], 8);
    module.compensate(&prepared).expect("compensate");
    assert_eq!(
        module.probe().expect("restored").persistent["services"][1]["state"],
        "stopped"
    );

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
    let after_enable = module.probe().expect("after enable");
    assert_eq!(after_enable.persistent["services"][1]["enabled"], true);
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
    assert_eq!(
        module.probe().expect("after restart").persistent["services"][0]["generation"],
        3
    );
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
        "name = \"logd\"\nexec = \"/sbin/logd\"\n",
    )
    .expect("logd manifest");
    std::fs::write(
        services_dir.join("syslogd.toml"),
        "name = \"syslogd\"\nexec = \"/sbin/syslogd\"\nenable = false\n",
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
