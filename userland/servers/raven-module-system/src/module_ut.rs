// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::json;

use super::{
    SystemBackend, SystemInfo, SystemModule, format_kernel, format_os_name, format_os_version,
    format_uptime, parse_os_release, parse_uname, validate_hostname,
};
use raven_setup::registry::SetupModule;
use raven_setup::session::ViewNodeKind;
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
        os_release.insert("VERSION_ID".to_owned(), "0.1.0".to_owned());
        Self {
            info: Arc::new(Mutex::new(SystemInfo {
                hostname: "raven".to_owned(),
                uname: "RavenBSD\nraven\n0.1\nRavenBSD 0.1 (BASE) #1: test\nx86_64".to_owned(),
                version: "RavenBSD 0.1".to_owned(),
                kernel: "RavenBSD 0.1 test".to_owned(),
                uptime: 46_310,
                machine_id: Some("0123456789abcdef0123456789abcdef".to_owned()),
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
        "RavenBSD\nraven\n0.1\nRavenBSD 0.1 (BASE) #1: test\nx86_64"
    );
    assert_eq!(probe.observed["os_release"]["ID"], "ravenbsd");
    assert_eq!(
        probe.observed["machine_id"],
        "0123456789abcdef0123456789abcdef"
    );
    assert_eq!(probe.observed["uptime"], 46_310);
    let view = module
        .view(&json!({"hostname": "raven"}), "general")
        .expect("view");
    let sections: Vec<_> = view
        .nodes
        .iter()
        .filter(|node| node.kind == ViewNodeKind::Section)
        .map(|node| node.title.as_deref().unwrap_or(""))
        .collect();
    assert_eq!(sections, ["Host", "Operating system", "Kernel", "Runtime"]);
    let host = &view.nodes[0].children;
    let hostname = host
        .iter()
        .find(|node| node.id == "system_hostname")
        .expect("hostname field");
    assert_eq!(hostname.kind, ViewNodeKind::Text);
    assert_eq!(
        hostname.extensions.get(raven_setup::sdk::BINDING_EXTENSION),
        Some(&json!({"capability": "system.hostname", "argument": "hostname"}))
    );
    assert!(hostname.help.is_some());
    let machine_id = host
        .iter()
        .find(|node| node.id == "system_machine_id")
        .expect("machine id");
    assert_eq!(machine_id.kind, ViewNodeKind::ReadOnly);
    assert_eq!(
        machine_id.value,
        Some(json!("0123456789abcdef0123456789abcdef"))
    );
    assert!(
        hostname
            .extensions
            .contains_key(raven_setup::sdk::BINDING_EXTENSION)
    );
    let nodes: Vec<_> = view
        .nodes
        .iter()
        .flat_map(|node| node.children.iter())
        .collect();
    for id in [
        "system_os_release",
        "system_os_version",
        "system_kernel",
        "system_kernel_build",
        "system_architecture",
        "system_uptime",
    ] {
        let node = nodes
            .iter()
            .find(|node| node.id == id)
            .unwrap_or_else(|| panic!("missing {id}"));
        assert_eq!(node.kind, ViewNodeKind::ReadOnly, "{id}");
        assert!(node.extensions.is_empty(), "{id}");
    }
    let value = |id: &str| {
        nodes
            .iter()
            .find(|node| node.id == id)
            .and_then(|node| node.value.as_ref())
            .cloned()
            .expect("node value")
    };
    assert_eq!(value("system_os_release"), json!("RavenBSD 0.1.0"));
    assert_eq!(value("system_os_version"), json!("0.1.0"));
    assert_eq!(value("system_kernel"), json!("RavenBSD 0.1"));
    assert_eq!(
        value("system_kernel_build"),
        json!("RavenBSD 0.1 (BASE) #1: test")
    );
    assert_eq!(value("system_architecture"), json!("x86_64"));
    assert_eq!(value("system_uptime"), json!("12h 51m"));
    assert!(
        view.nodes
            .iter()
            .any(|node| node.id == "system_apply_hostname")
    );
}

#[test]
fn os_release_parsing_honors_quotes_comments_and_escapes() {
    let fields = parse_os_release(
        "# comment\nNAME=\"RavenBSD\"\nID=ravenbsd\nPRETTY_NAME=\"Raven \\\"BSD\\\" 0.1\"\nVERSION='0.1.0'\nEMPTY=\n",
    );
    assert_eq!(fields["NAME"], "RavenBSD");
    assert_eq!(fields["ID"], "ravenbsd");
    assert_eq!(fields["PRETTY_NAME"], "Raven \"BSD\" 0.1");
    assert_eq!(fields["VERSION"], "0.1.0");
    assert_eq!(fields["EMPTY"], "");
    assert_eq!(format_os_name(&fields), "Raven \"BSD\" 0.1");
    assert_eq!(format_os_version(&fields), "0.1.0");
    assert_eq!(format_os_name(&BTreeMap::new()), "unavailable");
    assert_eq!(format_os_version(&BTreeMap::new()), "unavailable");
}

#[test]
fn uname_uptime_and_missing_machine_id_fallbacks_are_clean() {
    let uname = parse_uname("RavenBSD\nraven\n0.1\n#1: build\naarch64\n");
    assert_eq!(format_kernel(&uname, "fallback"), "RavenBSD 0.1");
    assert_eq!(uname.version, "#1: build");
    assert_eq!(uname.machine, "aarch64");
    assert_eq!(format_uptime(0), "0s");
    assert_eq!(format_uptime(42), "42s");
    assert_eq!(format_uptime(125), "2m");
    assert_eq!(format_uptime(3_661), "1h 1m");
    assert_eq!(format_uptime(90_061), "1d 1h 1m");

    let backend = MemoryBackend::new();
    backend.info.lock().expect("info").machine_id = None;
    let module = SystemModule::new(backend);
    let view = module
        .view(&json!({"hostname": "raven"}), "general")
        .expect("view");
    let machine_id = view.nodes[0]
        .children
        .iter()
        .find(|node| node.id == "system_machine_id")
        .expect("machine id");
    assert_eq!(machine_id.value, Some(json!("not generated")));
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
