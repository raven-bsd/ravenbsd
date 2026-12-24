// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use super::{LiveSecurityBackend, SecurityBackend, SecurityModule};
use raven_setup::registry::SetupModule;
use raven_setup::wire::ErrorCode;

struct MemoryBackend {
    rules: std::sync::Mutex<Option<String>>,
    fail: std::sync::atomic::AtomicBool,
}

impl SecurityBackend for MemoryBackend {
    fn read_rules(&self) -> Result<Option<String>, raven_setup::wire::ProtocolError> {
        Ok(self.rules.lock().expect("rules").clone())
    }

    fn write_rules(&self, rules: Option<&str>) -> Result<(), raven_setup::wire::ProtocolError> {
        if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(raven_setup::wire::ProtocolError::new(
                ErrorCode::Apply,
                "simulated write failure",
            ));
        }
        *self.rules.lock().expect("rules") = rules.map(str::to_owned);
        Ok(())
    }
}

fn backend(initial: Option<&str>) -> MemoryBackend {
    MemoryBackend {
        rules: std::sync::Mutex::new(initial.map(str::to_owned)),
        fail: std::sync::atomic::AtomicBool::new(false),
    }
}

#[test]
fn firewall_rules_validate_through_pfctl_and_rbac_is_honestly_unsupported() {
    let mut module = SecurityModule::new(backend(Some("pass in all\n")));
    let descriptor = module.descriptor().expect("descriptor");
    assert_eq!(descriptor.id, "security");
    assert!(descriptor.configuration.supports_confirmed_commit);
    assert!(
        descriptor
            .capabilities
            .iter()
            .find(|capability| capability.id == "security.rules")
            .and_then(|capability| capability.confirmed_commit.as_ref())
            .is_some_and(|confirmed| confirmed.supported)
    );
    assert_eq!(descriptor.pages.len(), 2);
    let probe = module.probe().expect("probe");
    assert_eq!(probe.observed["valid"], true);
    assert_eq!(probe.observed["access_control"], "unavailable");
    let mut draft = probe.persistent.clone();
    let error = module
        .invoke(
            &mut draft,
            "security.rules",
            &json!({"rules": "block everything nonsense"}),
        )
        .expect_err("invalid pf.conf");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = module
        .invoke(&mut draft, "security.rbac", &json!({}))
        .expect_err("rbac unavailable");
    assert_eq!(error.code, ErrorCode::Unsupported);
    let validation = module
        .validate(&json!({"rules": "pass in all"}))
        .expect("validate");
    assert!(validation.valid);
    assert_eq!(validation.warnings[0].code.as_deref(), Some("unsupported"));
    let access = module
        .view(&probe.persistent, "access_control")
        .expect("view");
    assert!(
        access.nodes[0].children[0]
            .value
            .as_ref()
            .unwrap()
            .as_str()
            .unwrap()
            .contains("unavailable")
    );
}

#[test]
fn firewall_apply_compensates_and_propagates_backend_errors() {
    let backend = backend(Some("pass in all\n"));
    let mut module = SecurityModule::new(backend);
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(
            &mut draft,
            "security.rules",
            &json!({"rules": "block in all\n"}),
        )
        .expect("invoke");
    let plan = module.plan(&base, &draft).expect("plan");
    assert_eq!(plan.steps.len(), 1);
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module.apply(&draft, &plan.steps, &prepared).expect("apply");
    assert_eq!(
        module.probe().expect("after").persistent["rules"],
        "block in all\n"
    );
    module.compensate(&prepared).expect("compensate");
    assert_eq!(
        module.probe().expect("restored").persistent["rules"],
        "pass in all\n"
    );
    let mut module = SecurityModule::new(backend_with_failure());
    let base = module.probe().expect("probe");
    let draft = json!({"rules": "pass in all\n"});
    let prepared = module.prepare(&draft, &[]).expect("prepare");
    let error = module.apply(&draft, &[], &prepared).expect_err("failure");
    assert_eq!(error.code, ErrorCode::Apply);
    let _ = base;
}

fn backend_with_failure() -> MemoryBackend {
    let value = backend(Some("pass in all\n"));
    value.fail.store(true, std::sync::atomic::Ordering::SeqCst);
    value
}

#[test]
fn live_file_backend_roundtrips_and_removes_ruleset() {
    let root = std::env::temp_dir().join(format!("raven-module-security-{}", std::process::id()));
    let path = root.join("pf.conf");
    let _ = std::fs::remove_dir_all(&root);
    let backend = LiveSecurityBackend::at(&path);
    assert_eq!(backend.read_rules().expect("empty"), None);
    backend.write_rules(Some("pass in all\n")).expect("write");
    assert_eq!(
        backend.read_rules().expect("read").as_deref(),
        Some("pass in all\n")
    );
    backend.write_rules(None).expect("remove");
    assert_eq!(backend.read_rules().expect("gone"), None);
    let _ = std::fs::remove_dir_all(&root);
}
