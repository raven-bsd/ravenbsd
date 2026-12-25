// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::json;

use super::{LiveTelemetryBackend, LogService, TelemetryBackend, TelemetryModule, TelemetryStatus};
use raven_setup::registry::SetupModule;
use raven_setup::wire::ErrorCode;

#[derive(Clone)]
struct MemoryBackend {
    status: Arc<Mutex<TelemetryStatus>>,
    calls: Arc<Mutex<Vec<(String, bool)>>>,
    fail: Arc<Mutex<bool>>,
}

impl MemoryBackend {
    fn new() -> Self {
        Self {
            status: Arc::new(Mutex::new(TelemetryStatus {
                logd: LogService {
                    configured: true,
                    enabled: true,
                    exec: Some("/sbin/logd".to_owned()),
                },
                syslogd: LogService {
                    configured: true,
                    enabled: false,
                    exec: Some("/sbin/syslogd".to_owned()),
                },
                opentelemetry: false,
            })),
            calls: Arc::new(Mutex::new(Vec::new())),
            fail: Arc::new(Mutex::new(false)),
        }
    }
}

impl TelemetryBackend for MemoryBackend {
    fn status(&self) -> Result<TelemetryStatus, raven_setup::wire::ProtocolError> {
        Ok(self.status.lock().expect("status").clone())
    }

    fn set_service(
        &self,
        name: &str,
        enabled: bool,
    ) -> Result<(), raven_setup::wire::ProtocolError> {
        if *self.fail.lock().expect("fail") {
            return Err(raven_setup::wire::ProtocolError::new(
                ErrorCode::Apply,
                "simulated service enable failure",
            ));
        }
        {
            let mut status = self.status.lock().expect("status");
            match name {
                "logd" => status.logd.enabled = enabled,
                "syslogd" => status.syslogd.enabled = enabled,
                _ => {
                    return Err(raven_setup::wire::ProtocolError::new(
                        ErrorCode::Usage,
                        "unknown service",
                    ));
                }
            }
        }
        self.calls
            .lock()
            .expect("calls")
            .push((name.to_owned(), enabled));
        Ok(())
    }
}

#[test]
fn maps_logging_status_and_omits_opentelemetry_capability() {
    let mut module = TelemetryModule::new(MemoryBackend::new());
    let descriptor = module.descriptor().expect("descriptor");
    assert_eq!(descriptor.id, "telemetry");
    assert!(
        descriptor
            .capabilities
            .iter()
            .all(|capability| !capability.id.contains("otel"))
    );
    let probe = module.probe().expect("probe");
    assert_eq!(probe.persistent["logd"], true);
    assert_eq!(probe.persistent["syslogd"], false);
    assert_eq!(probe.observed["opentelemetry"], false);
    assert_eq!(probe.observed["logd"]["exec"], "/sbin/logd");
    let mut draft = probe.persistent.clone();
    let error = module
        .invoke(&mut draft, "telemetry.otel", &json!({}))
        .expect_err("OTel unsupported");
    assert_eq!(error.code, ErrorCode::Unavailable);
    let view = module.view(&probe.persistent, "telemetry").expect("view");
    assert!(
        view.nodes[0]
            .children
            .iter()
            .any(|node| node.id == "telemetry_logd")
    );
    assert!(
        view.nodes[0]
            .children
            .iter()
            .any(|node| node.id == "telemetry_syslogd")
    );
}

#[test]
fn validates_and_applies_logging_service_changes_with_compensation() {
    let backend = MemoryBackend::new();
    let mut module = TelemetryModule::new(backend.clone());
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    let error = module
        .invoke(&mut draft, "telemetry.services", &json!({}))
        .expect_err("empty");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = module
        .invoke(&mut draft, "telemetry.services", &json!({"bad": true}))
        .expect_err("unknown key");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = module
        .invoke(&mut draft, "telemetry.services", &json!({"logd": "yes"}))
        .expect_err("bad type");
    assert_eq!(error.code, ErrorCode::Validation);

    module
        .invoke(
            &mut draft,
            "telemetry.services",
            &json!({"logd": false, "syslogd": true}),
        )
        .expect("invoke");
    let plan = module.plan(&base, &draft).expect("plan");
    assert_eq!(plan.steps.len(), 2);
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module.apply(&draft, &plan.steps, &prepared).expect("apply");
    let after = module.probe().expect("after");
    assert_eq!(after.persistent["logd"], false);
    assert_eq!(after.persistent["syslogd"], true);
    module.compensate(&prepared).expect("compensate");
    let restored = module.probe().expect("restored");
    assert_eq!(restored.persistent["logd"], true);
    assert_eq!(restored.persistent["syslogd"], false);
    assert_eq!(backend.calls.lock().expect("calls").len(), 4);
}

#[test]
fn live_backend_reads_and_updates_enable_file_under_root() {
    let root = std::env::temp_dir().join(format!("raven-module-telemetry-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let services = root.join("etc/services.d");
    std::fs::create_dir_all(&services).expect("dirs");
    std::fs::write(
        services.join("logd.toml"),
        "name = \"logd\"\ndescription = \"log sink\"\nexec = \"/sbin/logd\"\n",
    )
    .expect("logd");
    std::fs::write(
        services.join("syslogd.toml"),
        "name = \"syslogd\"\ndescription = \"system log daemon\"\nexec = \"/sbin/syslogd\"\n",
    )
    .expect("syslogd");
    let backend = LiveTelemetryBackend::at(&root);
    let status = backend.status().expect("status");
    assert!(status.logd.configured && status.logd.enabled);
    assert!(status.syslogd.configured && status.syslogd.enabled);
    backend.set_service("logd", false).expect("disable");
    let after = backend.status().expect("after");
    assert!(!after.logd.enabled);
    assert!(after.syslogd.enabled);
    let enable = std::fs::read_to_string(root.join("etc/raven/services.enable")).expect("file");
    assert!(!enable.lines().any(|line| line == "logd"));
    assert!(enable.lines().any(|line| line == "syslogd"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn backend_failure_propagates_during_apply() {
    let backend = MemoryBackend::new();
    *backend.fail.lock().expect("fail") = true;
    let mut module = TelemetryModule::new(backend);
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(&mut draft, "telemetry.services", &json!({"syslogd": true}))
        .expect("invoke");
    let plan = module.plan(&base, &draft).expect("plan");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    let error = module
        .apply(&draft, &plan.steps, &prepared)
        .expect_err("failure");
    assert_eq!(error.code, ErrorCode::Apply);
    let _ = PathBuf::new();
}
