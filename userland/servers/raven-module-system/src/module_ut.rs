// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::json;

use super::{SystemBackend, SystemInfo, SystemModule, validate_hostname};
use raven_setup::registry::SetupModule;
use raven_setup::wire::ErrorCode;

#[derive(Clone)]
struct MemoryBackend {
    info: Arc<Mutex<SystemInfo>>,
    writes: Arc<Mutex<Vec<String>>>,
    fail_write: Arc<Mutex<bool>>,
}

impl MemoryBackend {
    fn new() -> Self {
        let mut os_release = BTreeMap::new();
        os_release.insert("ID".to_owned(), "ravenbsd".to_owned());
        os_release.insert("PRETTY_NAME".to_owned(), "RavenBSD 0.1.0".to_owned());
        Self {
            info: Arc::new(Mutex::new(SystemInfo {
                hostname: "raven".to_owned(),
                uname: "RavenBSD\nraven\n0.1\nRavenBSD 0.1\nx86_64".to_owned(),
                version: "RavenBSD 0.1".to_owned(),
                kernel: "RavenBSD 0.1 test".to_owned(),
                uptime: 42,
                os_release,
            })),
            writes: Arc::new(Mutex::new(Vec::new())),
            fail_write: Arc::new(Mutex::new(false)),
        }
    }

    fn external_hostname(&self, value: &str) {
        self.info.lock().expect("info").hostname = value.to_owned();
    }
}

impl SystemBackend for MemoryBackend {
    fn read_info(&self) -> Result<SystemInfo, raven_setup::wire::ProtocolError> {
        Ok(self.info.lock().expect("info").clone())
    }

    fn write_hostname(&self, hostname: &str) -> Result<(), raven_setup::wire::ProtocolError> {
        if *self.fail_write.lock().expect("fail") {
            return Err(raven_setup::wire::ProtocolError::new(
                ErrorCode::Apply,
                "simulated sysd write failure",
            ));
        }
        self.info.lock().expect("info").hostname = hostname.to_owned();
        self.writes
            .lock()
            .expect("writes")
            .push(hostname.to_owned());
        Ok(())
    }
}

#[test]
fn system_info_maps_sys_fields_and_os_release_and_view_binds_hostname() {
    let backend = MemoryBackend::new();
    let module = SystemModule::new(backend);
    let descriptor = module.descriptor().expect("descriptor");
    assert_eq!(descriptor.id, "system");
    assert_eq!(descriptor.pages[0].id, "general");
    let probe = module.probe().expect("probe");
    assert_eq!(probe.persistent["hostname"], "raven");
    assert_eq!(
        probe.observed["uname"],
        "RavenBSD\nraven\n0.1\nRavenBSD 0.1\nx86_64"
    );
    assert_eq!(probe.observed["os_release"]["ID"], "ravenbsd");
    assert_eq!(probe.observed["uptime"], 42);
    let view = module
        .view(&json!({"hostname": "raven"}), "general")
        .expect("view");
    let children = &view.nodes[0].children;
    let hostname = children
        .iter()
        .find(|node| node.id == "system_hostname")
        .expect("hostname field");
    assert_eq!(
        hostname.extensions.get(raven_setup::sdk::BINDING_EXTENSION),
        Some(&json!({"capability": "system.hostname", "argument": "hostname"}))
    );
    assert!(children.iter().any(|node| node.id == "system_os_release"));
}

#[test]
fn hostname_validation_rejects_invalid_values_and_external_change_updates_revision() {
    let backend = MemoryBackend::new();
    let mut module = SystemModule::new(backend.clone());
    for value in ["", "bad/host", "bad host", "bad\tname", &"a".repeat(65)] {
        assert!(validate_hostname(value).is_err(), "accepted {value:?}");
    }
    let mut draft = json!({"hostname": "raven"});
    let error = module
        .invoke(
            &mut draft,
            "system.hostname",
            &json!({"hostname": "bad/host"}),
        )
        .expect_err("invalid hostname");
    assert_eq!(error.code, ErrorCode::Validation);
    let validation = module
        .validate(&json!({"hostname": "bad/host"}))
        .expect("validate");
    assert!(!validation.valid);
    assert_eq!(validation.errors[0].path.as_deref(), Some("hostname"));

    let before = module.probe().expect("probe").revision;
    backend.external_hostname("changed");
    let after = module.probe().expect("probe").revision;
    assert_ne!(before, after);
}

#[test]
fn plan_apply_and_compensate_update_hostname_through_backend() {
    let backend = MemoryBackend::new();
    let mut module = SystemModule::new(backend.clone());
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    let result = module
        .invoke(
            &mut draft,
            "system.hostname",
            &json!({"hostname": "raven-setup"}),
        )
        .expect("invoke");
    assert!(result.draft_revision.is_some());
    let plan = module.plan(&base, &draft).expect("plan");
    assert_eq!(
        plan.semantics,
        raven_setup::transaction::TransactionSemantics::Compensating
    );
    assert_eq!(plan.diff[0].before, Some(json!("raven")));
    assert_eq!(plan.diff[0].after, Some(json!("raven-setup")));
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    let applied = module.apply(&draft, &plan.steps, &prepared).expect("apply");
    assert!(applied.applied);
    assert_eq!(
        module.probe().expect("after").persistent["hostname"],
        "raven-setup"
    );
    module.compensate(&prepared).expect("compensate");
    assert_eq!(
        module.probe().expect("restored").persistent["hostname"],
        "raven"
    );
    assert_eq!(
        backend.writes.lock().expect("writes").as_slice(),
        &["raven-setup".to_owned(), "raven".to_owned()]
    );
}

#[test]
fn backend_failure_propagates_and_unchanged_plan_is_empty() {
    let backend = MemoryBackend::new();
    *backend.fail_write.lock().expect("fail") = true;
    let mut module = SystemModule::new(backend);
    let base = module.probe().expect("probe");
    let unchanged = module.plan(&base, &base.persistent).expect("no-op plan");
    assert!(unchanged.steps.is_empty());
    let draft = json!({"hostname": "raven-setup"});
    let prepared = module.prepare(&draft, &[]).expect("prepare");
    let error = module
        .apply(&draft, &[], &prepared)
        .expect_err("backend failure");
    assert_eq!(error.code, ErrorCode::Apply);
}
