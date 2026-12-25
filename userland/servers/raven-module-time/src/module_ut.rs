// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::json;

use super::{ClockState, LiveTimeBackend, NtpStatus, TimeBackend, TimeModule};
use raven_setup::registry::SetupModule;
use raven_setup::wire::ErrorCode;

#[derive(Clone)]
struct MemoryBackend {
    clock: Arc<Mutex<i64>>,
    ntp: NtpStatus,
    fail: Arc<Mutex<bool>>,
}

impl MemoryBackend {
    fn new() -> Self {
        Self {
            clock: Arc::new(Mutex::new(1_700_000_000)),
            ntp: NtpStatus {
                configured: true,
                enabled: true,
                args: vec!["time.cloudflare.com".to_owned()],
            },
            fail: Arc::new(Mutex::new(false)),
        }
    }
}

impl TimeBackend for MemoryBackend {
    fn read_clock(&self) -> Result<ClockState, raven_setup::wire::ProtocolError> {
        Ok(ClockState {
            unix_seconds: *self.clock.lock().expect("clock"),
            nanoseconds: 0,
        })
    }

    fn set_clock(&self, unix_seconds: i64) -> Result<(), raven_setup::wire::ProtocolError> {
        if *self.fail.lock().expect("fail") {
            return Err(raven_setup::wire::ProtocolError::new(
                ErrorCode::Apply,
                "simulated clock failure",
            ));
        }
        *self.clock.lock().expect("clock") = unix_seconds;
        Ok(())
    }

    fn ntp_status(&self) -> Result<NtpStatus, raven_setup::wire::ProtocolError> {
        Ok(self.ntp.clone())
    }
}

#[test]
fn maps_clock_and_sntp_state_and_omits_timezone_authority() {
    let mut module = TimeModule::new(MemoryBackend::new());
    let descriptor = module.descriptor().expect("descriptor");
    assert_eq!(descriptor.id, "time");
    assert_eq!(descriptor.pages[0].id, "date_time");
    assert!(
        descriptor
            .capabilities
            .iter()
            .all(|capability| capability.id != "time.timezone")
    );
    let probe = module.probe().expect("probe");
    assert_eq!(probe.persistent["unix_seconds"], 1_700_000_000);
    assert_eq!(probe.observed["ntp"]["enabled"], true);
    assert_eq!(probe.observed["timezone"], "unsupported");
    let status = module
        .invoke(&mut probe.persistent.clone(), "time.status", &json!({}))
        .expect("query");
    assert_eq!(status.result.expect("result")["ntp"]["configured"], true);
    let error = module
        .invoke(&mut probe.persistent.clone(), "time.timezone", &json!({}))
        .expect_err("timezone unavailable");
    assert_eq!(error.code, ErrorCode::Unsupported);
}

#[test]
fn validates_time_input_and_applies_with_compensation() {
    let backend = MemoryBackend::new();
    let mut module = TimeModule::new(backend.clone());
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    let error = module
        .invoke(&mut draft, "time.set", &json!({"unix_seconds": -1}))
        .expect_err("negative invalid");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = module
        .invoke(&mut draft, "time.set", &json!({"unix_seconds": "now"}))
        .expect_err("wrong type");
    assert_eq!(error.code, ErrorCode::Validation);
    let validation = module
        .validate(&json!({"unix_seconds": 5}))
        .expect("validate");
    assert!(validation.valid);
    assert_eq!(validation.warnings[0].code.as_deref(), Some("unsupported"));

    module
        .invoke(
            &mut draft,
            "time.set",
            &json!({"unix_seconds": 1_800_000_000}),
        )
        .expect("invoke");
    let plan = module.plan(&base, &draft).expect("plan");
    assert_eq!(plan.steps.len(), 1);
    assert!(
        plan.warnings
            .iter()
            .any(|warning| warning.contains("timezone"))
    );
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module.apply(&draft, &plan.steps, &prepared).expect("apply");
    assert_eq!(*backend.clock.lock().expect("clock"), 1_800_000_000);
    module.compensate(&prepared).expect("compensate");
    assert_eq!(*backend.clock.lock().expect("clock"), 1_700_000_000);
}

#[test]
fn backend_failure_propagates_and_live_backend_reads_sntpd_manifest() {
    let root = std::env::temp_dir().join(format!("raven-module-time-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let services = root.join("etc/services.d");
    std::fs::create_dir_all(&services).expect("dirs");
    std::fs::write(
        services.join("sntpd.toml"),
        "name = \"sntpd\"\ndescription = \"SNTP clock daemon\"\nexec = \"/sbin/sntpd\"\nargs = [\"sntpd\", \"time.google.com\"]\n",
    )
    .expect("manifest");
    let live = LiveTimeBackend::at(&root);
    let status = live.ntp_status().expect("ntp");
    assert!(status.configured && status.enabled);
    assert!(status.args.iter().any(|arg| arg == "time.google.com"));
    let _ = std::fs::remove_dir_all(&root);

    let backend = MemoryBackend::new();
    *backend.fail.lock().expect("fail") = true;
    let mut module = TimeModule::new(backend);
    let base = module.probe().expect("probe");
    let draft = json!({"unix_seconds": 1_800_000_000});
    let plan = module.plan(&base, &draft).expect("plan");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    let error = module
        .apply(&draft, &plan.steps, &prepared)
        .expect_err("failure");
    assert_eq!(error.code, ErrorCode::Apply);
    let _ = PathBuf::new();
}
