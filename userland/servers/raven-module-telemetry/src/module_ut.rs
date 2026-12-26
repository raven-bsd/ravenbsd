// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use raven_setup::registry::SetupModule;
use raven_setup::sdk::view::{
    DROPDOWN_EXTENSION, DROPDOWN_FEATURE, EPHEMERAL_EXTENSION, IMMEDIATE_ACTION_EXTENSION,
    INLINE_ACTION_EXTENSION, TONE_EXTENSION,
};
use raven_setup::session::ViewNode;
use raven_setup::wire::{ErrorCode, ProtocolError};
use raven_syslogd::RotationConfig;

use super::{
    LiveTelemetryBackend, LogFileStatus, LogService, MachineProfile, RotationSettings,
    TelemetryBackend, TelemetryModule, TelemetryStatus, suggest_rotation,
};

#[derive(Clone)]
struct MemoryBackend {
    state: Arc<Mutex<MemoryState>>,
}

struct MemoryState {
    status: TelemetryStatus,
    calls: Vec<String>,
    status_calls: usize,
    fail_apply: bool,
}

impl MemoryBackend {
    fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(MemoryState {
                status: sample_status(),
                calls: Vec::new(),
                status_calls: 0,
                fail_apply: false,
            })),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.state.lock().expect("state").calls.clone()
    }

    fn status_calls(&self) -> usize {
        self.state.lock().expect("state").status_calls
    }

    fn set_failure(&self, fail: bool) {
        self.state.lock().expect("state").fail_apply = fail;
    }
}

impl TelemetryBackend for MemoryBackend {
    fn status(&self) -> Result<TelemetryStatus, ProtocolError> {
        let mut state = self.state.lock().expect("state");
        state.status_calls += 1;
        Ok(state.status.clone())
    }

    fn apply_logging(
        &mut self,
        enabled: bool,
        rotation: RotationConfig,
        current: &TelemetryStatus,
    ) -> Result<(), ProtocolError> {
        let mut state = self.state.lock().expect("state");
        state.calls.push(format!(
            "apply enabled={enabled} rotate={} copies={} runtime={:?}",
            rotation.rotate_after_mb, rotation.keep_copies, current.syslogd.runtime
        ));
        if state.fail_apply {
            return Err(ProtocolError::new(
                ErrorCode::Apply,
                "simulated logging apply failure",
            ));
        }
        state.status.syslogd.enabled = enabled;
        state.status.rotation = RotationSettings::from(rotation);
        if state.status.syslogd.runtime.is_some() {
            state.status.syslogd.runtime =
                Some(if enabled { "running" } else { "stopped" }.to_owned());
        }
        Ok(())
    }

    fn snapshot(&self) -> Result<Value, ProtocolError> {
        let state = self.state.lock().expect("state");
        Ok(json!({
            "enabled": state.status.syslogd.enabled,
            "rotation": state.status.rotation,
            "runtime": state.status.syslogd.runtime,
        }))
    }

    fn restore(&mut self, snapshot: &Value) -> Result<(), ProtocolError> {
        let mut state = self.state.lock().expect("state");
        state.calls.push("restore".to_owned());
        if let Some(enabled) = snapshot.get("enabled").and_then(Value::as_bool) {
            state.status.syslogd.enabled = enabled;
        }
        if let Some(rotation) = snapshot.get("rotation") {
            state.status.rotation = serde_json::from_value::<RotationSettings>(rotation.clone())
                .map_err(|error| {
                    ProtocolError::new(
                        ErrorCode::Rollback,
                        format!("invalid rotation snapshot: {error}"),
                    )
                })?;
        }
        state.status.syslogd.runtime = snapshot
            .get("runtime")
            .and_then(Value::as_str)
            .map(str::to_owned);
        Ok(())
    }
}

fn sample_status() -> TelemetryStatus {
    TelemetryStatus {
        logd: LogService {
            configured: true,
            enabled: true,
            required: true,
            exec: Some("/usr/libexec/logd".to_owned()),
            runtime: Some("running".to_owned()),
        },
        syslogd: LogService {
            configured: true,
            enabled: true,
            required: false,
            exec: Some("/usr/libexec/syslogd".to_owned()),
            runtime: Some("running".to_owned()),
        },
        files: vec![
            LogFileStatus {
                path: "/var/log/messages".to_owned(),
                current_bytes: Some(13_442),
                backup_count: 2,
                backup_bytes: 1_468_006,
            },
            LogFileStatus {
                path: "/var/log/auth.log".to_owned(),
                current_bytes: Some(0),
                backup_count: 0,
                backup_bytes: 0,
            },
        ],
        rotation: RotationSettings {
            rotate_after_mb: 5,
            keep_copies: 3,
        },
        machine: MachineProfile {
            memory_bytes: Some(512 * 1024 * 1024),
            cpus: Some(4),
            storage_total_bytes: Some(8 * 1024 * 1024 * 1024),
            storage_free_bytes: Some(8 * 1024 * 1024 * 1024),
        },
        opentelemetry: false,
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

fn all_text(nodes: &[ViewNode]) -> String {
    let mut out = String::new();
    for node in nodes {
        if let Some(label) = &node.label {
            out.push_str(label);
            out.push(' ');
        }
        if let Some(title) = &node.title {
            out.push_str(title);
            out.push(' ');
        }
        if let Some(help) = &node.help {
            out.push_str(help);
            out.push(' ');
        }
        if let Some(value) = &node.value {
            out.push_str(&value.to_string());
            out.push(' ');
        }
        out.push_str(&all_text(&node.children));
    }
    out
}

#[test]
fn maps_logging_status_and_omits_opentelemetry_capability() {
    let module = TelemetryModule::new(MemoryBackend::new());
    let descriptor = module.descriptor().expect("descriptor");
    assert_eq!(descriptor.id, "telemetry");
    let ids: Vec<&str> = descriptor
        .capabilities
        .iter()
        .map(|capability| capability.id.as_str())
        .collect();
    assert_eq!(
        ids,
        vec![
            "telemetry.status",
            "telemetry.logging.toggle",
            "telemetry.rotation.edit",
            "telemetry.rotation.configure",
            "telemetry.rotation.cancel"
        ]
    );
    assert!(
        descriptor
            .capabilities
            .iter()
            .all(|capability| !capability.id.contains("otel"))
    );
    let probe = module.probe().expect("probe");
    assert_eq!(probe.persistent["persistent_logging"], true);
    assert_eq!(probe.persistent["rotate_after_mb"], 5);
    assert_eq!(probe.persistent["keep_copies"], 3);
    assert_eq!(probe.observed["opentelemetry"], false);
    assert_eq!(probe.observed["logd"]["exec"], "/usr/libexec/logd");
    assert_eq!(probe.observed["logd"]["required"], true);
    assert_eq!(probe.observed["logd"]["runtime"], "running");
}

#[test]
fn page_shows_friendly_status_files_and_disabled_opentelemetry() {
    let module = TelemetryModule::new(MemoryBackend::new());
    let probe = module.probe().expect("probe");
    let view = module.view(&probe.persistent, "telemetry").expect("view");
    assert_eq!(view.title.as_deref(), Some("System > Telemetry"));

    let save = find_node(&view.nodes, "telemetry_save_logs").expect("save action");
    assert_eq!(save.label.as_deref(), Some("Save logs: On"));
    assert!(!save.extensions.contains_key(INLINE_ACTION_EXTENSION));
    assert_eq!(
        save.extensions.get(IMMEDIATE_ACTION_EXTENSION),
        Some(&json!(true))
    );
    let rotation = find_node(&view.nodes, "telemetry_rotation_edit").expect("rotation action");
    assert_eq!(rotation.label.as_deref(), Some("Edit rotation"));
    assert!(!rotation.extensions.contains_key(INLINE_ACTION_EXTENSION));
    let action_order: Vec<&str> = view
        .nodes
        .iter()
        .filter(|node| node.kind == raven_setup::session::ViewNodeKind::Action)
        .filter_map(|node| node.label.as_deref())
        .collect();
    assert_eq!(action_order, vec!["Save logs: On", "Edit rotation"]);

    let logd = find_node(&view.nodes, "telemetry_logd").expect("logd row");
    assert_eq!(logd.label.as_deref(), Some("Live log buffer (logd)"));
    assert_eq!(logd.value, Some(json!("Always on · required")));
    let syslogd = find_node(&view.nodes, "telemetry_syslogd").expect("syslogd row");
    assert_eq!(syslogd.label.as_deref(), Some("Saved logs (syslogd)"));
    assert_eq!(syslogd.value, Some(json!("Running")));
    let otel = find_node(&view.nodes, "telemetry_opentelemetry").expect("otel row");
    assert_eq!(otel.label.as_deref(), Some("OpenTelemetry"));
    assert_eq!(otel.value, Some(json!("Disabled")));
    assert_eq!(otel.extensions.get(TONE_EXTENSION), Some(&json!("muted")));

    let text = all_text(&view.nodes);
    assert!(!text.contains("planned"));
    assert!(!text.contains("0.2.0"));
    assert!(!text.contains("logd="));
    assert!(!text.contains("opentelemetry="));

    let files = find_node(&view.nodes, "telemetry_log_files").expect("files table");
    let rows = files
        .value
        .as_ref()
        .and_then(Value::as_array)
        .expect("rows");
    assert_eq!(rows[0], json!(["File", "Current", "Old copies"]));
    assert_eq!(
        rows[1],
        json!(["/var/log/messages", "13 KB", "2 copies · 1.4 MB"])
    );
    assert_eq!(rows[2], json!(["/var/log/auth.log", "0 B", "—"]));

    let size = find_node(&view.nodes, "telemetry_rotation_size").expect("size summary");
    assert_eq!(size.value, Some(json!("5 MB per file")));
    let copies = find_node(&view.nodes, "telemetry_rotation_copies").expect("copies summary");
    assert_eq!(copies.value, Some(json!("3 copies per file")));
    let limit = find_node(&view.nodes, "telemetry_rotation_limit").expect("limit summary");
    assert_eq!(limit.value, Some(json!("Up to 40 MB")));
}

#[test]
fn rotation_dialog_uses_dropdowns_suggest_prefill_and_empty_custom_fields() {
    let mut module = TelemetryModule::new(MemoryBackend::new());
    let probe = module.probe().expect("probe");
    let mut draft = probe.persistent.clone();
    module
        .invoke(&mut draft, "telemetry.rotation.edit", &json!({}))
        .expect("open rotation editor");
    let view = module.view(&draft, "telemetry").expect("dialog view");
    let dialog = find_node(&view.nodes, "telemetry_rotation_dialog").expect("dialog");
    assert_eq!(dialog.title.as_deref(), Some("Edit log rotation"));
    let size_choice =
        find_node(&dialog.children, "telemetry_rotation_size_choice").expect("size dropdown");
    assert_eq!(
        size_choice.extensions.get(DROPDOWN_EXTENSION),
        Some(&json!(true))
    );
    assert_eq!(
        size_choice.extensions.get(EPHEMERAL_EXTENSION),
        Some(&json!(true))
    );
    assert_eq!(
        size_choice.required,
        Some(vec![DROPDOWN_FEATURE.to_owned()])
    );
    let fallback = size_choice.fallback.as_deref().expect("radio fallback");
    assert_eq!(fallback.id, "telemetry_rotation_size_choice_fallback");
    assert!(!fallback.extensions.contains_key(DROPDOWN_EXTENSION));
    let options = size_choice
        .extensions
        .get("x-setup-options")
        .and_then(Value::as_array)
        .expect("options");
    let labels: Vec<&str> = options.iter().filter_map(Value::as_str).collect();
    assert_eq!(
        labels,
        vec!["1 MB", "5 MB", "10 MB", "25 MB", "Suggest", "Custom..."]
    );
    assert!(
        find_node(&dialog.children, "telemetry_rotation_size_value").is_none(),
        "preset selection hides the custom input"
    );

    module
        .invoke(
            &mut draft,
            "telemetry.rotation.configure",
            &json!({"rotate_size_choice": "Suggest"}),
        )
        .expect("select suggest");
    let view = module.view(&draft, "telemetry").expect("suggest view");
    let dialog = find_node(&view.nodes, "telemetry_rotation_dialog").expect("dialog");
    let size_choice =
        find_node(&dialog.children, "telemetry_rotation_size_choice").expect("size dropdown");
    assert_eq!(size_choice.value, Some(json!("Suggest")));
    let size_value =
        find_node(&dialog.children, "telemetry_rotation_size_value").expect("prefilled size input");
    assert_eq!(size_value.value, Some(json!(5)));
    assert!(
        size_value
            .help
            .as_deref()
            .is_some_and(|help| help.contains("capabilities"))
    );
    let space = find_node(&dialog.children, "telemetry_rotation_space").expect("space limit");
    assert_eq!(space.value, Some(json!("Up to 40 MB")));

    module
        .invoke(
            &mut draft,
            "telemetry.rotation.configure",
            &json!({"keep_copies_choice": "Suggest"}),
        )
        .expect("suggest copies");
    let view = module
        .view(&draft, "telemetry")
        .expect("copies suggest view");
    let dialog = find_node(&view.nodes, "telemetry_rotation_dialog").expect("dialog");
    let copies_value = find_node(&dialog.children, "telemetry_rotation_copies_value")
        .expect("prefilled copies input");
    assert_eq!(copies_value.value, Some(json!(3)));
    assert!(
        copies_value
            .help
            .as_deref()
            .is_some_and(|help| help.contains("capabilities"))
    );

    module
        .invoke(
            &mut draft,
            "telemetry.rotation.configure",
            &json!({"rotate_size_choice": "Custom..."}),
        )
        .expect("select custom size");
    let view = module.view(&draft, "telemetry").expect("custom view");
    let dialog = find_node(&view.nodes, "telemetry_rotation_dialog").expect("dialog");
    let size_value =
        find_node(&dialog.children, "telemetry_rotation_size_value").expect("empty size input");
    assert_eq!(size_value.value, Some(json!("")));
    assert!(
        size_value
            .help
            .as_deref()
            .is_some_and(|help| help.contains("megabytes"))
    );
    let validation = module.validate(&draft).expect("validation");
    assert!(!validation.valid);
    assert!(
        validation
            .errors
            .iter()
            .any(|issue| issue.message.contains("rotation size"))
    );
    let error = module
        .plan(&probe, &draft)
        .expect_err("empty custom size blocks planning");
    assert_eq!(error.code, ErrorCode::Validation);

    module
        .invoke(
            &mut draft,
            "telemetry.rotation.configure",
            &json!({"rotate_after_mb": 12}),
        )
        .expect("custom size");
    let view = module.view(&draft, "telemetry").expect("custom size view");
    let dialog = find_node(&view.nodes, "telemetry_rotation_dialog").expect("dialog");
    let size_value =
        find_node(&dialog.children, "telemetry_rotation_size_value").expect("size input");
    assert_eq!(size_value.value, Some(json!(12)));
    let space = find_node(&dialog.children, "telemetry_rotation_space").expect("space limit");
    assert_eq!(space.value, Some(json!("Up to 96 MB")));
    assert!(
        size_value
            .help
            .as_deref()
            .is_some_and(|help| help.contains("megabytes") && !help.contains("capabilities"))
    );

    // Editing a prefilled suggestion turns it into an explicit custom value.
    module
        .invoke(
            &mut draft,
            "telemetry.rotation.configure",
            &json!({"rotate_size_choice": "Suggest"}),
        )
        .expect("suggest again");
    module
        .invoke(
            &mut draft,
            "telemetry.rotation.configure",
            &json!({"rotate_after_mb": 10}),
        )
        .expect("edit suggested value");
    let view = module
        .view(&draft, "telemetry")
        .expect("edited suggest view");
    let dialog = find_node(&view.nodes, "telemetry_rotation_dialog").expect("dialog");
    let size_choice =
        find_node(&dialog.children, "telemetry_rotation_size_choice").expect("size dropdown");
    assert_eq!(size_choice.value, Some(json!("Custom...")));

    // Reject unsupported service toggles through the rotation capability.
    let error = module
        .invoke(
            &mut draft,
            "telemetry.rotation.configure",
            &json!({"logd": false}),
        )
        .expect_err("logd is not configurable");
    assert_eq!(error.code, ErrorCode::Validation);
}

#[test]
fn validation_does_not_fetch_backend_status() {
    let backend = MemoryBackend::new();
    let mut module = TelemetryModule::new(backend.clone());
    let probe = module.probe().expect("probe");
    let mut draft = probe.persistent.clone();
    module
        .invoke(&mut draft, "telemetry.rotation.edit", &json!({}))
        .expect("open rotation editor");
    let calls_after_invoke = backend.status_calls();
    assert_eq!(calls_after_invoke, 2, "probe and edit each observe status");
    let validation = module.validate(&draft).expect("validation");
    assert!(validation.valid);
    assert_eq!(
        backend.status_calls(),
        calls_after_invoke,
        "draft validation must stay local"
    );
    module
        .invoke(
            &mut draft,
            "telemetry.rotation.configure",
            &json!({"rotate_after_mb": 101}),
        )
        .expect("stage invalid size");
    let validation = module.validate(&draft).expect("invalid validation");
    assert!(!validation.valid);
    assert_eq!(
        backend.status_calls(),
        calls_after_invoke,
        "invalid draft validation must stay local"
    );
}

#[test]
fn rotation_choices_validate_bounds_and_total_space() {
    let mut module = TelemetryModule::new(MemoryBackend::new());
    let probe = module.probe().expect("probe");
    let mut draft = probe.persistent.clone();
    module
        .invoke(&mut draft, "telemetry.rotation.edit", &json!({}))
        .expect("open rotation editor");
    module
        .invoke(
            &mut draft,
            "telemetry.rotation.configure",
            &json!({"rotate_size_choice": "Custom..."}),
        )
        .expect("custom size");
    module
        .invoke(
            &mut draft,
            "telemetry.rotation.configure",
            &json!({"rotate_after_mb": 100}),
        )
        .expect("large custom size");
    module
        .invoke(
            &mut draft,
            "telemetry.rotation.configure",
            &json!({"keep_copies_choice": "Custom..."}),
        )
        .expect("custom copies");
    module
        .invoke(
            &mut draft,
            "telemetry.rotation.configure",
            &json!({"keep_copies": 10}),
        )
        .expect("many copies");
    let validation = module.validate(&draft).expect("validation");
    assert!(!validation.valid);
    assert!(
        validation
            .errors
            .iter()
            .any(|issue| issue.message.contains("maximum"))
    );
    let view = module.view(&draft, "telemetry").expect("invalid view");
    let dialog = find_node(&view.nodes, "telemetry_rotation_dialog").expect("dialog");
    let space = find_node(&dialog.children, "telemetry_rotation_space").expect("space limit");
    assert!(
        space
            .value
            .as_ref()
            .and_then(Value::as_str)
            .is_some_and(|text| text.contains("maximum"))
    );
    assert_eq!(space.extensions.get(TONE_EXTENSION), Some(&json!("error")));
}

#[test]
fn suggest_rotation_uses_machine_capabilities_and_storage() {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;
    let pi = MachineProfile {
        memory_bytes: Some(512 * MIB),
        cpus: Some(4),
        storage_total_bytes: Some(8 * GIB),
        storage_free_bytes: Some(8 * GIB),
    };
    let suggested = suggest_rotation(&pi);
    assert_eq!(suggested.rotate_after_mb, 5);
    assert_eq!(suggested.keep_copies, 3);

    let tight = MachineProfile {
        memory_bytes: Some(512 * MIB),
        cpus: Some(4),
        storage_total_bytes: Some(100 * MIB),
        storage_free_bytes: Some(4 * MIB),
    };
    let suggested = suggest_rotation(&tight);
    assert_eq!(suggested.rotate_after_mb, 1);
    assert_eq!(suggested.keep_copies, 1);

    let server = MachineProfile {
        memory_bytes: Some(16 * GIB),
        cpus: Some(8),
        storage_total_bytes: Some(200 * GIB),
        storage_free_bytes: Some(100 * GIB),
    };
    let suggested = suggest_rotation(&server);
    assert_eq!(suggested.rotate_after_mb, 25);
    assert_eq!(suggested.keep_copies, 5);

    let unknown = MachineProfile::default();
    let suggested = suggest_rotation(&unknown);
    assert_eq!(suggested, RotationConfig::default());
}

#[test]
fn applies_and_compensates_logging_and_rotation_changes() {
    let backend = MemoryBackend::new();
    let mut module = TelemetryModule::new(backend.clone());
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(&mut draft, "telemetry.logging.toggle", &json!({}))
        .expect("toggle logs");
    assert_eq!(draft["persistent_logging"], false);
    let plan = module.plan(&base, &draft).expect("plan");
    assert_eq!(plan.steps.len(), 1);
    assert_eq!(plan.diff[0].target, "saved_logs");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module.apply(&draft, &plan.steps, &prepared).expect("apply");
    let after = module.probe().expect("after");
    assert_eq!(after.persistent["persistent_logging"], false);
    assert_eq!(after.observed["syslogd"]["runtime"], "stopped");
    module.compensate(&prepared).expect("compensate");
    let restored = module.probe().expect("restored");
    assert_eq!(restored.persistent["persistent_logging"], true);
    assert_eq!(restored.observed["syslogd"]["runtime"], "running");
    assert_eq!(backend.calls().len(), 2);

    // Rotation changes while the dialog is open.
    let mut draft = restored.persistent.clone();
    module
        .invoke(&mut draft, "telemetry.rotation.edit", &json!({}))
        .expect("open editor");
    module
        .invoke(
            &mut draft,
            "telemetry.rotation.configure",
            &json!({"rotate_size_choice": "10 MB", "keep_copies_choice": "3"}),
        )
        .expect("configure rotation");
    let plan = module.plan(&restored, &draft).expect("rotation plan");
    assert_eq!(plan.steps.len(), 1);
    assert_eq!(plan.diff[0].target, "log_rotation.rotate_after");
    let prepared = module
        .prepare(&draft, &plan.steps)
        .expect("prepare rotation");
    module
        .apply(&draft, &plan.steps, &prepared)
        .expect("apply rotation");
    let after = module.probe().expect("after rotation");
    assert_eq!(after.persistent["rotate_after_mb"], 10);
    assert_eq!(after.persistent["keep_copies"], 3);
    module.compensate(&prepared).expect("compensate rotation");
    let restored = module.probe().expect("restored rotation");
    assert_eq!(restored.persistent["rotate_after_mb"], 5);

    let mut draft = restored.persistent.clone();
    module
        .invoke(&mut draft, "telemetry.rotation.edit", &json!({}))
        .expect("open editor for copies");
    module
        .invoke(
            &mut draft,
            "telemetry.rotation.configure",
            &json!({"keep_copies_choice": "5"}),
        )
        .expect("configure copies");
    let plan = module.plan(&restored, &draft).expect("copies plan");
    assert_eq!(plan.steps.len(), 1);
    assert_eq!(plan.diff[0].target, "log_rotation.keep_copies");
}

#[test]
fn logs_cannot_be_changed_through_rotation_or_while_editor_is_open() {
    let backend = MemoryBackend::new();
    let mut module = TelemetryModule::new(backend);
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(&mut draft, "telemetry.rotation.edit", &json!({}))
        .expect("open editor");
    let error = module
        .invoke(&mut draft, "telemetry.logging.toggle", &json!({}))
        .expect_err("toggle blocked by dialog");
    assert_eq!(error.code, ErrorCode::Validation);
    module
        .invoke(&mut draft, "telemetry.rotation.cancel", &json!({}))
        .expect("cancel editor");
    assert!(draft.get("dialog").is_none());
    let view = module.view(&draft, "telemetry").expect("closed view");
    assert!(find_node(&view.nodes, "telemetry_rotation_dialog").is_none());
}

#[test]
fn live_backend_reads_and_updates_files_under_root() {
    let root = std::env::temp_dir().join(format!("raven-module-telemetry-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let services = root.join("etc/services.d");
    std::fs::create_dir_all(&services).expect("dirs");
    std::fs::write(
        services.join("logd.toml"),
        "name = \"logd\"\ndescription = \"log sink\"\nexec = \"/usr/libexec/logd\"\n",
    )
    .expect("logd");
    std::fs::write(
        services.join("syslogd.toml"),
        "name = \"syslogd\"\ndescription = \"system log daemon\"\nexec = \"/usr/libexec/syslogd\"\nrequired = false\n",
    )
    .expect("syslogd");
    // Unrelated manifests must not be parsed by the telemetry observation path.
    let unrelated = services.join("unrelated.toml");
    std::fs::write(&unrelated, "not valid toml [[[").expect("unrelated");
    let log_dir = root.join("var/log");
    std::fs::create_dir_all(&log_dir).expect("log dir");
    std::fs::write(log_dir.join("messages"), vec![b'x'; 100]).expect("messages");
    std::fs::write(log_dir.join("messages.1"), vec![b'x'; 10]).expect("messages.1");
    std::fs::write(log_dir.join("messages.2"), vec![b'x'; 5]).expect("messages.2");
    std::fs::write(log_dir.join("auth.log"), b"").expect("auth.log");
    let conf = root.join("etc/raven/conf.d");
    std::fs::create_dir_all(&conf).expect("conf");
    std::fs::write(
        conf.join("syslogd.toml"),
        RotationConfig::new(5, 3).expect("policy").render(),
    )
    .expect("rotation config");
    std::fs::create_dir_all(root.join("proc")).expect("proc");
    std::fs::write(
        root.join("proc/meminfo"),
        "MemTotal:         524288 kB\nMemFree:          100000 kB\n",
    )
    .expect("meminfo");
    std::fs::write(
        root.join("proc/stat"),
        "cpu  1 0 1 0 0 0 0 0 0 0\ncpu0 1 0 1 0 0 0 0 0 0 0\ncpu1 1 0 1 0 0 0 0 0 0 0\n",
    )
    .expect("stat");

    let mut backend = LiveTelemetryBackend::at(&root);
    let status = backend.status().expect("status");
    assert!(status.logd.configured && status.logd.enabled && status.logd.required);
    assert!(status.syslogd.configured && status.syslogd.enabled);
    assert!(!status.syslogd.required);
    assert_eq!(status.rotation.rotate_after_mb, 5);
    assert_eq!(status.rotation.keep_copies, 3);
    assert_eq!(status.files[0].current_bytes, Some(100));
    assert_eq!(status.files[0].backup_count, 2);
    assert_eq!(status.files[0].backup_bytes, 15);
    assert_eq!(status.files[1].current_bytes, Some(0));
    assert_eq!(status.machine.memory_bytes, Some(512 * 1024 * 1024));
    assert_eq!(status.machine.cpus, Some(2));
    std::fs::remove_file(&unrelated).expect("remove unrelated manifest");

    let snapshot = backend.snapshot().expect("snapshot");
    backend
        .apply_logging(false, RotationConfig::new(10, 2).expect("policy"), &status)
        .expect("apply");
    let after = backend.status().expect("after");
    assert!(!after.syslogd.enabled);
    assert_eq!(after.rotation.rotate_after_mb, 10);
    assert_eq!(after.rotation.keep_copies, 2);
    let enable =
        std::fs::read_to_string(root.join("etc/raven/services.enable")).expect("services enable");
    assert!(!enable.lines().any(|line| line == "syslogd"));
    let rotation =
        std::fs::read_to_string(root.join("etc/raven/conf.d/syslogd.toml")).expect("rotation file");
    assert!(rotation.contains("rotate_after = \"10 MiB\""));
    assert!(rotation.contains("keep_copies = 2"));

    backend.restore(&snapshot).expect("restore");
    let restored = backend.status().expect("restored");
    assert!(restored.syslogd.enabled);
    assert_eq!(restored.rotation.rotate_after_mb, 5);
    assert_eq!(restored.rotation.keep_copies, 3);
    assert!(!root.join("etc/raven/services.enable").exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn backend_failure_propagates_during_apply() {
    let backend = MemoryBackend::new();
    backend.set_failure(true);
    let mut module = TelemetryModule::new(backend);
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(&mut draft, "telemetry.logging.toggle", &json!({}))
        .expect("toggle");
    let plan = module.plan(&base, &draft).expect("plan");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    let error = module
        .apply(&draft, &plan.steps, &prepared)
        .expect_err("apply failure");
    assert_eq!(error.code, ErrorCode::Apply);
    let _ = PathBuf::new();
}
