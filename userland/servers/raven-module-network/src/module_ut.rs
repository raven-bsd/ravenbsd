// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use serde_json::json;

use super::{LiveNetworkBackend, NetworkBackend, NetworkModule, config_to_json, json_to_config};
use raven_config::{NetworkConfig, NetworkMode, StaticNetwork};
use raven_setup::registry::SetupModule;
use raven_setup::wire::ErrorCode;

#[derive(Clone)]
struct MemoryBackend {
    config: Arc<Mutex<NetworkConfig>>,
    fail: Arc<AtomicBool>,
}

impl MemoryBackend {
    fn new(config: NetworkConfig) -> Self {
        Self {
            config: Arc::new(Mutex::new(config)),
            fail: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl NetworkBackend for MemoryBackend {
    fn read_config(&self) -> Result<NetworkConfig, raven_setup::wire::ProtocolError> {
        Ok(self.config.lock().expect("config").clone())
    }

    fn write_config(&self, config: &NetworkConfig) -> Result<(), raven_setup::wire::ProtocolError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(raven_setup::wire::ProtocolError::new(
                ErrorCode::Apply,
                "simulated network write failure",
            ));
        }
        *self.config.lock().expect("config") = config.clone();
        Ok(())
    }

    fn snapshot(&self) -> Result<serde_json::Value, raven_setup::wire::ProtocolError> {
        Ok(json!({"config": config_to_json(&self.config.lock().expect("config"))}))
    }

    fn restore(
        &self,
        snapshot: &serde_json::Value,
    ) -> Result<(), raven_setup::wire::ProtocolError> {
        let config = json_to_config(&snapshot["config"])?;
        *self.config.lock().expect("config") = config;
        Ok(())
    }
}

fn static_config() -> NetworkConfig {
    NetworkConfig {
        mptcp: true,
        hostname: Some("raven".to_owned()),
        mode: NetworkMode::Static,
        static_network: Some(StaticNetwork {
            address: "192.168.1.10".parse().expect("address"),
            prefix: 24,
            gateway: Some("192.168.1.1".parse().expect("gateway")),
            dns: vec!["1.1.1.1".parse().expect("dns")],
        }),
    }
}

#[test]
fn all_pages_share_one_draft_and_report_honest_unsupported_slices() {
    let mut module = NetworkModule::new(MemoryBackend::new(static_config()));
    let descriptor = module.descriptor().expect("descriptor");
    assert_eq!(
        descriptor
            .pages
            .iter()
            .map(|page| page.id.as_str())
            .collect::<Vec<_>>(),
        vec!["interfaces", "wifi", "dns", "routing", "mptcp"]
    );
    let probe = module.probe().expect("probe");
    assert_eq!(probe.persistent["mode"], "static");
    assert_eq!(probe.persistent["address"], "192.168.1.10");
    assert_eq!(probe.persistent["dns"][0], "1.1.1.1");
    let mut draft = probe.persistent.clone();
    for page in ["interfaces", "wifi", "dns", "routing", "mptcp"] {
        assert!(!module.view(&draft, page).expect("view").nodes.is_empty());
    }
    assert!(
        module.view(&draft, "wifi").expect("wifi").nodes[0].children[0]
            .value
            .as_ref()
            .and_then(|value| value.as_str())
            .unwrap()
            .contains("unavailable")
    );
    module
        .invoke(
            &mut draft,
            "network.configure",
            &json!({"hostname": "raven2", "mptcp": false}),
        )
        .expect("configure");
    assert_eq!(draft["hostname"], "raven2");
    assert_eq!(draft["mptcp"], false);
    let error = module
        .invoke(&mut draft, "network.wifi", &json!({"ssid": "x"}))
        .expect_err("live wifi unsupported");
    assert_eq!(error.code, ErrorCode::Unsupported);
    let error = module
        .invoke(&mut draft, "network.configure", &json!({"mode": "bogus"}))
        .expect_err("invalid mode");
    assert_eq!(error.code, ErrorCode::Validation);
}

#[test]
fn invalid_config_and_apply_compensation_are_checked() {
    let backend = MemoryBackend::new(static_config());
    let mut module = NetworkModule::new(backend.clone());
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    let error = module
        .invoke(
            &mut draft,
            "network.configure",
            &json!({"address": "not-an-ip"}),
        )
        .expect_err("invalid address");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = module
        .invoke(&mut draft, "network.configure", &json!({"unknown": true}))
        .expect_err("unknown field");
    assert_eq!(error.code, ErrorCode::Validation);
    module
        .invoke(
            &mut draft,
            "network.configure",
            &json!({"hostname": "newhost"}),
        )
        .expect("configure");
    assert!(module.validate(&draft).expect("validate").valid);
    let plan = module.plan(&base, &draft).expect("plan");
    assert!(plan.steps.len() == 1);
    assert!(plan.warnings.iter().any(|w| w.contains("not verified")));
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module.apply(&draft, &plan.steps, &prepared).expect("apply");
    assert_eq!(
        module.probe().expect("after").persistent["hostname"],
        "newhost"
    );
    module.compensate(&prepared).expect("compensate");
    assert_eq!(
        module.probe().expect("restored").persistent["hostname"],
        "raven"
    );
    backend.fail.store(true, Ordering::SeqCst);
    let error = module
        .apply(&draft, &plan.steps, &prepared)
        .expect_err("failure");
    assert_eq!(error.code, ErrorCode::Apply);
}

#[test]
fn external_change_updates_revision_and_live_backend_roundtrips_drop_in() {
    let root = std::env::temp_dir().join(format!("raven-module-network-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let backend = LiveNetworkBackend::at(&root);
    let initial = backend.read_config().expect("initial");
    assert_eq!(initial.mode, NetworkMode::Dhcp);
    let mut module = NetworkModule::new(LiveNetworkBackend::at(&root));
    let first = module.probe().expect("probe").revision;
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(
            &mut draft,
            "network.configure",
            &json!({
                "mode": "static",
                "hostname": "raven",
                "mptcp": true,
                "address": "10.0.0.2",
                "prefix": 24,
                "gateway": "10.0.0.1",
                "dns": ["9.9.9.9"]
            }),
        )
        .expect("configure");
    let plan = module.plan(&base, &draft).expect("plan");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module.apply(&draft, &plan.steps, &prepared).expect("apply");
    let read = backend.read_config().expect("read");
    assert_eq!(read.mode, NetworkMode::Static);
    assert_eq!(read.hostname.as_deref(), Some("raven"));
    let second = module.probe().expect("probe").revision;
    assert_ne!(first, second);
    module.compensate(&prepared).expect("compensate");
    assert_eq!(
        backend.read_config().expect("restored").mode,
        NetworkMode::Dhcp
    );
    let _ = std::fs::remove_dir_all(&root);
}
