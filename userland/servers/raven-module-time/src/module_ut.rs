// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::sync::{Arc, Mutex};

use serde_json::json;

use super::{
    ClockState, LiveTimeBackend, NtpStatus, TimeBackend, TimeConfig, TimeModule,
    format_local_human, format_utc, zone_state,
};
use crate::zones;
use raven_setup::registry::SetupModule;
use raven_setup::sdk::view::{
    APPLY_ACTION_EXTENSION, BINDING_EXTENSION, OPTIONS_EXTENSION, PICKER_EXTENSION,
};
use raven_setup::session::{ViewNode, ViewNodeKind};
use raven_setup::wire::ErrorCode;

#[derive(Clone)]
struct MemoryBackend {
    clock: Arc<Mutex<i64>>,
    config: Arc<Mutex<TimeConfig>>,
    ntp_configured: Arc<Mutex<bool>>,
    ntp_enabled: Arc<Mutex<bool>>,
    ntp_runtime: Arc<Mutex<Option<String>>>,
    fail: Arc<Mutex<bool>>,
    writes: Arc<Mutex<usize>>,
}

impl MemoryBackend {
    fn new() -> Self {
        Self {
            clock: Arc::new(Mutex::new(1_700_000_000)),
            config: Arc::new(Mutex::new(TimeConfig {
                timezone: "UTC".to_owned(),
                ntp_servers: vec![
                    "time.cloudflare.com".to_owned(),
                    "time.google.com".to_owned(),
                ],
            })),
            ntp_configured: Arc::new(Mutex::new(true)),
            ntp_enabled: Arc::new(Mutex::new(true)),
            ntp_runtime: Arc::new(Mutex::new(Some("running".to_owned()))),
            fail: Arc::new(Mutex::new(false)),
            writes: Arc::new(Mutex::new(0)),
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

    fn read_config(&self) -> Result<TimeConfig, raven_setup::wire::ProtocolError> {
        Ok(self.config.lock().expect("config").clone())
    }

    fn ntp_status(&self) -> Result<NtpStatus, raven_setup::wire::ProtocolError> {
        Ok(NtpStatus {
            configured: *self.ntp_configured.lock().expect("configured"),
            enabled: *self.ntp_enabled.lock().expect("enabled"),
            runtime: self.ntp_runtime.lock().expect("runtime").clone(),
        })
    }

    fn write_config(
        &mut self,
        config: &TimeConfig,
        ntp_enabled: bool,
        _tzif: &[u8],
    ) -> Result<(), raven_setup::wire::ProtocolError> {
        if *self.fail.lock().expect("fail") {
            return Err(raven_setup::wire::ProtocolError::new(
                ErrorCode::Apply,
                "simulated config failure",
            ));
        }
        *self.config.lock().expect("config") = config.clone();
        *self.ntp_enabled.lock().expect("enabled") = ntp_enabled;
        *self.writes.lock().expect("writes") += 1;
        if ntp_enabled {
            *self.ntp_runtime.lock().expect("runtime") = Some("running".to_owned());
        } else {
            *self.ntp_runtime.lock().expect("runtime") = Some("stopped".to_owned());
        }
        Ok(())
    }

    fn snapshot(&self) -> Result<serde_json::Value, raven_setup::wire::ProtocolError> {
        let config = self.config.lock().expect("config").clone();
        Ok(json!({
            "clock_seconds": *self.clock.lock().expect("clock"),
            "timezone": config.timezone,
            "ntp_servers": config.ntp_servers,
            "ntp_enabled": *self.ntp_enabled.lock().expect("enabled"),
            "ntp_runtime": *self.ntp_runtime.lock().expect("runtime"),
        }))
    }

    fn restore(
        &mut self,
        snapshot: &serde_json::Value,
    ) -> Result<(), raven_setup::wire::ProtocolError> {
        if snapshot
            .get("restore_clock")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true)
            && let Some(seconds) = snapshot
                .get("clock_seconds")
                .and_then(serde_json::Value::as_i64)
        {
            *self.clock.lock().expect("clock") = seconds;
        }
        *self.config.lock().expect("config") = TimeConfig {
            timezone: snapshot
                .get("timezone")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("UTC")
                .to_owned(),
            ntp_servers: snapshot
                .get("ntp_servers")
                .and_then(serde_json::Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
        };
        *self.ntp_enabled.lock().expect("enabled") = snapshot
            .get("ntp_enabled")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        *self.ntp_runtime.lock().expect("runtime") = snapshot
            .get("ntp_runtime")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        Ok(())
    }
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
fn renders_human_time_timezone_choices_and_friendly_network_time() {
    let mut module = TimeModule::new(MemoryBackend::new());
    let descriptor = module.descriptor().expect("descriptor");
    assert_eq!(descriptor.id, "time");
    assert_eq!(descriptor.pages[0].id, "date_time");
    let capability_ids: Vec<&str> = descriptor
        .capabilities
        .iter()
        .map(|capability| capability.id.as_str())
        .collect();
    assert!(capability_ids.contains(&"time.status"));
    assert!(capability_ids.contains(&"time.zones"));
    assert!(capability_ids.contains(&"time.configure"));
    assert!(!capability_ids.contains(&"time.set"));

    let probe = module.probe().expect("probe");
    assert_eq!(probe.persistent["timezone"], "UTC");
    assert_eq!(probe.persistent["date"], "2023-11-14");
    assert_eq!(probe.persistent["time"], "22:13:20");
    assert_eq!(probe.persistent["clock_edited"], false);
    let view = module.view(&probe.persistent, "date_time").expect("view");
    let local_date = find_node(&view.nodes, "time_local_date").expect("local date");
    assert_eq!(local_date.kind, ViewNodeKind::ReadOnly);
    assert!(
        local_date
            .value
            .as_ref()
            .and_then(serde_json::Value::as_str)
            .is_some_and(|text| text.contains("Tuesday, 14 November 2023"))
    );
    let local_time = find_node(&view.nodes, "time_local_time").expect("local time");
    assert!(
        local_time
            .value
            .as_ref()
            .and_then(serde_json::Value::as_str)
            .is_some_and(|text| text.contains("22:13:20") && text.contains("UTC+00:00"))
    );
    let utc = find_node(&view.nodes, "time_utc").expect("utc");
    assert!(
        utc.value
            .as_ref()
            .and_then(serde_json::Value::as_str)
            .is_some_and(|text| text.contains("2023-11-14 22:13:20 UTC"))
    );
    let date = find_node(&view.nodes, "time_date").expect("date");
    assert_eq!(date.kind, ViewNodeKind::Text);
    assert!(date.extensions.contains_key(BINDING_EXTENSION));
    let picker = date
        .extensions
        .get(PICKER_EXTENSION)
        .expect("datetime picker metadata");
    assert_eq!(picker["kind"], "datetime");
    assert_eq!(picker["date_field"], "time_date");
    assert_eq!(picker["time_field"], "time_time");
    assert_eq!(picker["context_field"], "time_timezone");
    assert_eq!(picker["today"], "2023-11-14");
    assert!(
        find_node(&view.nodes, "time_time")
            .expect("time")
            .extensions
            .contains_key(PICKER_EXTENSION)
    );
    let timezone = find_node(&view.nodes, "time_timezone").expect("timezone");
    assert_eq!(timezone.kind, ViewNodeKind::Choice);
    assert!(
        timezone
            .extensions
            .get(OPTIONS_EXTENSION)
            .and_then(serde_json::Value::as_array)
            .is_some_and(|zones| zones.iter().any(|zone| zone == "Europe/Helsinki"))
    );
    let sync = find_node(&view.nodes, "time_ntp_enabled").expect("sync");
    assert_eq!(sync.kind, ViewNodeKind::Boolean);
    let status = find_node(&view.nodes, "time_ntp_status").expect("status");
    assert!(
        status
            .value
            .as_ref()
            .and_then(serde_json::Value::as_str)
            .is_some_and(|text| text.contains("Running"))
    );
    let apply = find_node(&view.nodes, "time_apply").expect("apply");
    assert_eq!(
        apply.extensions.get(APPLY_ACTION_EXTENSION),
        Some(&json!(true))
    );
    let rendered = serde_json::to_string(&view).expect("render");
    for forbidden in ["Unix seconds", "Observed clock", "SNTP", "configured=true"] {
        assert!(
            !rendered.contains(forbidden),
            "unexpected `{forbidden}` in view"
        );
    }

    let mut draft = probe.persistent.clone();
    let zones_result = module
        .invoke(&mut draft, "time.zones", &json!({}))
        .expect("zones");
    let zone_names = zones_result.result.expect("result")["zones"]
        .as_array()
        .expect("array")
        .clone();
    assert!(zone_names.iter().any(|zone| zone == "Europe/Helsinki"));
    assert!(zone_names.iter().any(|zone| zone == "America/New_York"));
}

#[test]
fn timezone_only_change_shifts_display_without_resetting_clock() {
    let backend = MemoryBackend::new();
    let module = TimeModule::new(backend.clone());
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    let mut module = module;
    module
        .invoke(
            &mut draft,
            "time.configure",
            &json!({"timezone": "Europe/Helsinki"}),
        )
        .expect("timezone");
    assert_eq!(draft["date"], "2023-11-15");
    assert_eq!(draft["time"], "00:13:20");
    assert_eq!(draft["clock_edited"], false);
    let view = module.view(&draft, "date_time").expect("view");
    let local_date = find_node(&view.nodes, "time_local_date").expect("local date");
    assert!(
        local_date
            .value
            .as_ref()
            .and_then(serde_json::Value::as_str)
            .is_some_and(|text| text.contains("Wednesday, 15 November 2023"))
    );
    let local_time = find_node(&view.nodes, "time_local_time").expect("local time");
    assert!(
        local_time
            .value
            .as_ref()
            .and_then(serde_json::Value::as_str)
            .is_some_and(|text| text.contains("00:13:20")
                && text.contains("EET")
                && text.contains("UTC+02:00"))
    );
    let plan = module.plan(&base, &draft).expect("plan");
    assert_eq!(plan.steps.len(), 1);
    assert_eq!(plan.steps[0].target, "time.timezone");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module.apply(&draft, &plan.steps, &prepared).expect("apply");
    assert_eq!(*backend.clock.lock().expect("clock"), 1_700_000_000);
    assert_eq!(
        backend.read_config().expect("config").timezone,
        "Europe/Helsinki"
    );
    module.compensate(&prepared).expect("compensate");
    assert_eq!(backend.read_config().expect("config").timezone, "UTC");
}

#[test]
fn stages_clock_timezone_and_network_time_and_compensates() {
    let backend = MemoryBackend::new();
    *backend.ntp_enabled.lock().expect("enabled") = false;
    *backend.ntp_runtime.lock().expect("runtime") = Some("stopped".to_owned());
    let mut module = TimeModule::new(backend.clone());
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(
            &mut draft,
            "time.configure",
            &json!({
                "timezone": "Europe/Helsinki",
                "date": "2026-07-01",
                "time": "12:00:00",
                "ntp_enabled": true,
                "ntp_servers": "time.google.com, 192.0.2.1"
            }),
        )
        .expect("configure");
    let validation = module.validate(&draft).expect("validate");
    assert!(validation.valid, "{:?}", validation.errors);
    assert!(
        validation
            .warnings
            .iter()
            .any(|warning| warning.message.contains("manual clock"))
    );
    let plan = module.plan(&base, &draft).expect("plan");
    assert!(plan.steps.iter().any(|step| step.target == "time.clock"));
    assert!(plan.steps.iter().any(|step| step.target == "time.timezone"));
    assert!(
        plan.steps
            .iter()
            .any(|step| step.target == "time.network_time")
    );
    assert!(
        plan.steps
            .iter()
            .any(|step| step.target == "time.ntp_servers")
    );
    assert_eq!(plan.warnings.len(), 1);
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module.apply(&draft, &plan.steps, &prepared).expect("apply");
    // 2026-07-01 12:00:00 EEST (UTC+03:00) is 09:00:00 UTC.
    assert_eq!(*backend.clock.lock().expect("clock"), 1_782_896_400);
    let config = backend.read_config().expect("config");
    assert_eq!(config.timezone, "Europe/Helsinki");
    assert_eq!(
        config.ntp_servers,
        vec!["time.google.com".to_owned(), "192.0.2.1".to_owned()]
    );
    assert!(backend.ntp_status().expect("ntp").enabled);
    module.compensate(&prepared).expect("compensate");
    assert_eq!(*backend.clock.lock().expect("clock"), 1_700_000_000);
    let restored = backend.read_config().expect("restored config");
    assert_eq!(restored.timezone, "UTC");
    assert_eq!(
        restored.ntp_servers,
        vec![
            "time.cloudflare.com".to_owned(),
            "time.google.com".to_owned()
        ]
    );
    assert!(!backend.ntp_status().expect("restored ntp").enabled);
}

#[test]
fn validates_dates_times_dst_gaps_zones_and_servers() {
    let mut module = TimeModule::new(MemoryBackend::new());
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();

    for arguments in [
        json!({"date": "2026-02-30"}),
        json!({"date": "26-02-03"}),
        json!({"time": "24:00:00"}),
        json!({"time": "12:60:00"}),
        json!({"timezone": "Mars/Olympus"}),
        json!({"ntp_servers": "bad host!"}),
    ] {
        let mut candidate = base.persistent.clone();
        let error = module
            .invoke(&mut candidate, "time.configure", &arguments)
            .expect_err("invalid configure");
        assert_eq!(error.code, ErrorCode::Validation);
    }

    draft["date"] = json!("2026-03-08");
    draft["time"] = json!("02:30:00");
    draft["timezone"] = json!("America/New_York");
    draft["clock_edited"] = json!(true);
    let validation = module.validate(&draft).expect("validate gap");
    assert!(!validation.valid);
    assert!(
        validation
            .errors
            .iter()
            .any(|issue| issue.message.contains("does not exist"))
    );

    draft["date"] = json!("2026-03-08");
    draft["time"] = json!("03:30:00");
    let validation = module.validate(&draft).expect("validate valid");
    assert!(validation.valid, "{:?}", validation.errors);

    draft["ntp_servers"] = json!("");
    let validation = module.validate(&draft).expect("validate empty servers");
    assert!(!validation.valid);
    assert!(
        validation
            .errors
            .iter()
            .any(|issue| issue.path.as_deref() == Some("ntp_servers"))
    );
}

#[test]
fn revision_tracks_persistent_time_config_not_live_clock() {
    let backend = MemoryBackend::new();
    let module = TimeModule::new(backend.clone());
    let first = module.probe().expect("probe");
    *backend.clock.lock().expect("clock") += 3600;
    *backend.ntp_runtime.lock().expect("runtime") = Some("stopped".to_owned());
    assert_eq!(
        module.probe().expect("clock drift").revision,
        first.revision
    );

    *backend.ntp_enabled.lock().expect("enabled") = false;
    assert_ne!(module.probe().expect("ntp change").revision, first.revision);

    *backend.ntp_enabled.lock().expect("enabled") = true;
    backend.config.lock().expect("config").timezone = "Europe/Helsinki".to_owned();
    assert_ne!(
        module.probe().expect("zone change").revision,
        first.revision
    );
}

#[test]
fn timezone_conversion_handles_winter_summer_and_human_format() {
    let winter = zone_state("Europe/Helsinki").expect("zone");
    assert_eq!(format_utc(1_767_225_600), "2026-01-01 00:00:00 UTC");
    let formatted = format_local_human(1_767_225_600, &winter, "Europe/Helsinki");
    assert!(formatted.contains("Thursday, 01 January 2026"));
    assert!(formatted.contains("02:00:00"));
    assert!(formatted.contains("EET"));
    assert!(formatted.contains("UTC+02:00"));

    let summer = format_local_human(1_782_864_000, &winter, "Europe/Helsinki");
    assert!(summer.contains("03:00:00"));
    assert!(summer.contains("EEST"));
    assert!(summer.contains("UTC+03:00"));

    let parsed = super::local_to_epoch(&winter, "2026-07-01", "12:00:00", "Europe/Helsinki")
        .expect("local to epoch");
    assert_eq!(parsed, 1_782_896_400);
    assert!(zones::find("Europe/Helsinki").is_some());
}

#[test]
fn live_backend_reads_and_updates_timezone_and_sntpd_settings() {
    let root = std::env::temp_dir().join(format!("raven-module-time-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let services = root.join("etc/services.d");
    std::fs::create_dir_all(&services).expect("dirs");
    std::fs::write(
        services.join("sntpd.toml"),
        "name = \"sntpd\"\ndescription = \"SNTP clock daemon\"\nexec = \"/usr/libexec/sntpd\"\nargs = [\"sntpd\", \"time.cloudflare.com\", \"time.google.com\"]\n",
    )
    .expect("manifest");
    let mut backend = LiveTimeBackend::at(&root);
    let config = backend.read_config().expect("config");
    assert_eq!(config.timezone, "UTC");
    assert_eq!(
        config.ntp_servers,
        vec![
            "time.cloudflare.com".to_owned(),
            "time.google.com".to_owned()
        ]
    );
    let ntp = backend.ntp_status().expect("ntp");
    assert!(ntp.configured && ntp.enabled && ntp.runtime.is_none());

    let snapshot = backend.snapshot().expect("snapshot");
    let helsinki = zones::find("Europe/Helsinki").expect("zone");
    backend
        .write_config(
            &TimeConfig {
                timezone: "Europe/Helsinki".to_owned(),
                ntp_servers: vec!["time.google.com".to_owned()],
            },
            false,
            helsinki.bytes,
        )
        .expect("write config");
    assert_eq!(
        std::fs::read(root.join("etc/localtime")).expect("localtime"),
        helsinki.bytes
    );
    let time_toml =
        std::fs::read_to_string(root.join("etc/raven/conf.d/time.toml")).expect("time.toml");
    assert!(time_toml.contains("Europe/Helsinki"));
    let manifest =
        std::fs::read_to_string(root.join("etc/services.d/sntpd.toml")).expect("manifest");
    assert!(manifest.contains("time.google.com"));
    assert!(!manifest.contains("time.cloudflare.com"));
    let after = backend.read_config().expect("after");
    assert_eq!(after.timezone, "Europe/Helsinki");
    assert_eq!(after.ntp_servers, vec!["time.google.com".to_owned()]);
    assert!(!backend.ntp_status().expect("after ntp").enabled);

    let mut snapshot = snapshot;
    snapshot["restore_clock"] = json!(false);
    backend.restore(&snapshot).expect("restore");
    let restored = backend.read_config().expect("restored");
    assert_eq!(restored.timezone, "UTC");
    assert_eq!(
        restored.ntp_servers,
        vec![
            "time.cloudflare.com".to_owned(),
            "time.google.com".to_owned()
        ]
    );
    assert!(!root.join("etc/localtime").exists());
    assert!(!root.join("etc/raven/conf.d/time.toml").exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn backend_failures_are_reported() {
    let backend = MemoryBackend::new();
    *backend.fail.lock().expect("fail") = true;
    let mut module = TimeModule::new(backend);
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(
            &mut draft,
            "time.configure",
            &json!({"date": "2026-05-01", "time": "12:00:00"}),
        )
        .expect("configure");
    let plan = module.plan(&base, &draft).expect("plan");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    let error = module
        .apply(&draft, &plan.steps, &prepared)
        .expect_err("failure");
    assert_eq!(error.code, ErrorCode::Apply);
}
