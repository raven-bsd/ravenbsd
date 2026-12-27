// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use serde_json::{Value, json};

use super::*;
use crate::live::{InterfaceStatus, LiveState, RouteStatus};
use crate::wifi::{WifiNetwork, WifiStatus, network_label};
use raven_config::{NetworkConfig, NetworkMode, StaticNetwork};
use raven_setup::registry::SetupModule;
use raven_setup::wire::ErrorCode;

#[derive(Clone, Default)]
struct ConnectCall {
    ssid: Vec<u8>,
    passphrase: String,
    frequency: Option<u16>,
}

#[derive(Clone)]
struct MemoryBackend {
    config: Arc<Mutex<NetworkConfig>>,
    fail: Arc<AtomicBool>,
    live: Arc<Mutex<LiveState>>,
    wifi: Arc<Mutex<WifiStatus>>,
    country: Arc<Mutex<Option<String>>>,
    calls: Arc<Mutex<Vec<String>>>,
    connect: Arc<Mutex<Option<ConnectCall>>>,
}

impl MemoryBackend {
    fn new(config: NetworkConfig) -> Self {
        Self {
            config: Arc::new(Mutex::new(config)),
            fail: Arc::new(AtomicBool::new(false)),
            live: Arc::new(Mutex::new(LiveState::unavailable("not configured"))),
            wifi: Arc::new(Mutex::new(WifiStatus::unavailable("not configured"))),
            country: Arc::new(Mutex::new(None)),
            calls: Arc::new(Mutex::new(Vec::new())),
            connect: Arc::new(Mutex::new(None)),
        }
    }

    fn with_live(self, live: LiveState) -> Self {
        *self.live.lock().expect("live") = live;
        self
    }

    fn with_wifi(self, wifi: WifiStatus) -> Self {
        *self.wifi.lock().expect("wifi") = wifi;
        self
    }

    fn record(&self, call: &str) {
        self.calls.lock().expect("calls").push(call.to_owned());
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

    fn snapshot(&self) -> Result<Value, raven_setup::wire::ProtocolError> {
        Ok(json!({
            "config": config_to_json(&self.config.lock().expect("config")),
            "wifi_country": *self.country.lock().expect("country"),
        }))
    }

    fn restore(&self, snapshot: &Value) -> Result<(), raven_setup::wire::ProtocolError> {
        let config = json_to_config(&snapshot["config"])?;
        *self.config.lock().expect("config") = config;
        *self.country.lock().expect("country") = snapshot
            .get("wifi_country")
            .and_then(Value::as_str)
            .map(str::to_owned);
        Ok(())
    }

    fn live_state(&self) -> Result<LiveState, raven_setup::wire::ProtocolError> {
        Ok(self.live.lock().expect("live").clone())
    }

    fn wifi_status(&self) -> Result<WifiStatus, raven_setup::wire::ProtocolError> {
        Ok(self.wifi.lock().expect("wifi").clone())
    }

    fn wifi_country(&self) -> Option<String> {
        self.country.lock().expect("country").clone()
    }

    fn wifi_set_country(&self, country: Option<&str>) -> Result<(), raven_setup::wire::ProtocolError> {
        *self.country.lock().expect("country") = country.map(str::to_owned);
        Ok(())
    }

    fn wifi_scan(&self) -> Result<(), raven_setup::wire::ProtocolError> {
        self.record("scan");
        self.wifi.lock().expect("wifi").state = "scanning".to_owned();
        Ok(())
    }

    fn wifi_connect(
        &self,
        ssid: &[u8],
        passphrase: &str,
        frequency: Option<u16>,
    ) -> Result<(), raven_setup::wire::ProtocolError> {
        self.record("connect");
        wifi::validate_passphrase(passphrase)
            .map_err(|message| ProtocolError::new(ErrorCode::Validation, message))?;
        *self.connect.lock().expect("connect") = Some(ConnectCall {
            ssid: ssid.to_vec(),
            passphrase: passphrase.to_owned(),
            frequency,
        });
        let mut status = self.wifi.lock().expect("wifi");
        status.state = "connected".to_owned();
        status.channel = Some(6);
        status.frequency_mhz = frequency;
        status.current_ssid = Some(ssid.to_vec());
        if !status.saved_networks.iter().any(|saved| saved == ssid) {
            status.saved_networks.push(ssid.to_vec());
        }
        status.networks.clear();
        Ok(())
    }

    fn wifi_disconnect(&self) -> Result<(), raven_setup::wire::ProtocolError> {
        self.record("disconnect");
        self.wifi.lock().expect("wifi").state = "idle".to_owned();
        Ok(())
    }

    fn wifi_reconnect(&self) -> Result<(), raven_setup::wire::ProtocolError> {
        self.record("reconnect");
        self.wifi.lock().expect("wifi").state = "authenticating".to_owned();
        Ok(())
    }

    fn wifi_forget(&self, ssid: Option<&[u8]>) -> Result<(), raven_setup::wire::ProtocolError> {
        self.record(if ssid.is_some() { "forget-saved" } else { "forget" });
        let mut wifi = self.wifi.lock().expect("wifi");
        match ssid {
            Some(target) => {
                wifi.saved_networks.retain(|saved| saved.as_slice() != target);
                if wifi.current_ssid.as_deref() == Some(target) {
                    wifi.current_ssid = None;
                    wifi.state = "idle".to_owned();
                }
            }
            None => {
                if let Some(current) = wifi.current_ssid.take() {
                    wifi.saved_networks.retain(|saved| saved != &current);
                }
                wifi.state = "idle".to_owned();
            }
        }
        Ok(())
    }
}

fn static_config() -> NetworkConfig {
    let mut config = NetworkConfig::dhcp(Some("raven".to_owned()));
    config.interfaces.insert(
        "eth0".to_owned(),
        ConfigInterface {
            mode: NetworkMode::Static,
            static_network: Some(StaticNetwork {
                address: "192.168.1.10".parse().expect("address"),
                prefix: 24,
                gateway: Some("192.168.1.1".parse().expect("gateway")),
                dns: vec!["1.1.1.1".parse().expect("dns")],
            }),
        },
    );
    config
        .interfaces
        .insert("wlan0".to_owned(), ConfigInterface::dhcp());
    config
}

fn live_fixture() -> LiveState {
    LiveState {
        available: true,
        detail: None,
        interfaces: vec![
            InterfaceStatus {
                name: "lo".to_owned(),
                up: true,
                link_up: true,
                loopback: true,
                address: "127.0.0.1".to_owned(),
                prefix: 8,
                mtu: 65535,
                mac: "00:00:00:00:00:00".to_owned(),
            },
            InterfaceStatus {
                name: "eth0".to_owned(),
                up: true,
                link_up: true,
                loopback: false,
                address: "192.168.2.194".to_owned(),
                prefix: 24,
                mtu: 1500,
                mac: "dc:a6:32:00:00:01".to_owned(),
            },
            InterfaceStatus {
                name: "wlan0".to_owned(),
                up: true,
                link_up: false,
                loopback: false,
                address: "0.0.0.0".to_owned(),
                prefix: 0,
                mtu: 1500,
                mac: "dc:a6:32:00:00:02".to_owned(),
            },
        ],
        routes: vec![RouteStatus {
            destination: "0.0.0.0".to_owned(),
            prefix: 0,
            gateway: Some("192.168.2.1".to_owned()),
            interface: "eth0".to_owned(),
        }],
    }
}

fn wifi_fixture() -> WifiStatus {
    let ssid = b"Home Net".to_vec();
    let guest = b"Guest".to_vec();
    WifiStatus {
        available: true,
        detail: None,
        state: "idle".to_owned(),
        channel: None,
        frequency_mhz: None,
        current_ssid: None,
        saved_networks: Vec::new(),
        networks: vec![
            WifiNetwork {
                label: network_label(&ssid, 2437),
                ssid,
                rssi_dbm: -52,
                channel: 6,
                frequency_mhz: 2437,
                security: "WPA2".to_owned(),
                supported: true,
            },
            WifiNetwork {
                label: network_label(&guest, 5180),
                ssid: guest,
                rssi_dbm: -70,
                channel: 36,
                frequency_mhz: 5180,
                security: "Unsupported".to_owned(),
                supported: false,
            },
        ],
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
fn pages_show_live_network_state_and_editable_configuration() {
    let backend = MemoryBackend::new(static_config()).with_live(live_fixture());
    let mut module = NetworkModule::new(backend);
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
    assert_eq!(probe.persistent["hostname"], "raven");
    assert_eq!(
        probe.persistent["interfaces"]["eth0"]["address"],
        "192.168.1.10"
    );
    assert_eq!(probe.persistent["interfaces"]["wlan0"]["mode"], "dhcp");
    assert_eq!(probe.observed["live"]["available"], true);
    assert_eq!(probe.running["available"], true);
    let mut draft = probe.persistent.clone();

    let interfaces = module.view(&draft, "interfaces").expect("interfaces");
    let text = serde_json::to_string(&interfaces).expect("view json");
    assert!(text.contains("192.168.2.194/24"));
    assert!(text.contains("wlan0"));
    assert!(text.contains("Configure eth0"));
    assert!(text.contains("Configure wlan0"));
    assert!(text.contains("boot"));
    let wlan_mode = find_node(&interfaces.nodes, "network_wlan0_mode").expect("mode field");
    assert_eq!(wlan_mode.value, Some(json!("dhcp")));
    assert_eq!(
        wlan_mode.extensions[BINDING_EXTENSION],
        json!({"capability": CAP_CONFIGURE, "argument": "mode", "base": {"interface": "wlan0"}})
    );

    let dns = module.view(&draft, "dns").expect("dns");
    assert!(serde_json::to_string(&dns).unwrap().contains("1.1.1.1"));
    let routing = module.view(&draft, "routing").expect("routing");
    let routing_text = serde_json::to_string(&routing).unwrap();
    assert!(routing_text.contains("0.0.0.0/0"));
    assert!(routing_text.contains("192.168.2.1"));
    let mptcp = module.view(&draft, "mptcp").expect("mptcp");
    let mptcp_node = find_node(&mptcp.nodes, "network_mptcp_enabled").expect("mptcp");
    assert_eq!(mptcp_node.kind, ViewNodeKind::Boolean);
    assert_eq!(mptcp_node.value, Some(json!(true)));

    module
        .invoke(
            &mut draft,
            CAP_CONFIGURE,
            &json!({"hostname": "raven2", "mptcp": false}),
        )
        .expect("configure");
    assert_eq!(draft["hostname"], "raven2");
    assert_eq!(draft["mptcp"], false);
}

#[test]
fn per_interface_configuration_validates_diffs_and_compensates() {
    let backend = MemoryBackend::new(static_config()).with_live(live_fixture());
    let mut module = NetworkModule::new(backend.clone());
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(
            &mut draft,
            CAP_CONFIGURE,
            &json!({
                "interface": "wlan0",
                "mode": "static",
                "address": "192.168.2.50",
                "prefix": 24,
                "gateway": "192.168.2.1",
                "dns": "1.1.1.1, 9.9.9.9"
            }),
        )
        .expect("configure wlan0");
    assert_eq!(draft["interfaces"]["wlan0"]["mode"], "static");
    assert_eq!(draft["interfaces"]["wlan0"]["address"], "192.168.2.50");
    assert_eq!(draft["interfaces"]["wlan0"]["dns"], json!(["1.1.1.1", "9.9.9.9"]));
    assert_eq!(draft["interfaces"]["eth0"]["address"], "192.168.1.10");
    assert!(module.validate(&draft).expect("validate").valid);
    let plan = module.plan(&base, &draft).expect("plan");
    assert!(plan.steps.len() == 1);
    assert!(
        plan.diff
            .iter()
            .any(|entry| entry.target == "network.interfaces.wlan0.address")
    );
    assert!(plan.warnings.iter().any(|warning| warning.contains("next boot")));
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module.apply(&draft, &plan.steps, &prepared).expect("apply");
    assert_eq!(
        module.probe().expect("after").persistent["interfaces"]["wlan0"]["mode"],
        "static"
    );
    assert_eq!(
        backend
            .read_config()
            .expect("config")
            .interface("wlan0")
            .unwrap()
            .static_network
            .as_ref()
            .unwrap()
            .address,
        "192.168.2.50".parse::<Ipv4Addr>().unwrap()
    );
    module.compensate(&prepared).expect("compensate");
    assert_eq!(
        module.probe().expect("restored").persistent["interfaces"]["wlan0"]["mode"],
        "dhcp"
    );

    let error = module
        .invoke(
            &mut draft,
            CAP_CONFIGURE,
            &json!({"interface": "wlan0", "mode": "bogus"}),
        )
        .expect_err("invalid mode");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = module
        .invoke(
            &mut draft,
            CAP_CONFIGURE,
            &json!({"interface": "wlan0", "address": "not-an-ip"}),
        )
        .expect_err("invalid address");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = module
        .invoke(&mut draft, CAP_CONFIGURE, &json!({"unknown": true}))
        .expect_err("unknown field");
    assert_eq!(error.code, ErrorCode::Validation);
}

#[test]
fn wifi_scan_select_connect_never_exposes_passphrase_in_state() {
    let backend = MemoryBackend::new(static_config())
        .with_live(live_fixture())
        .with_wifi(wifi_fixture());
    let mut module = NetworkModule::new(backend.clone());
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();

    let view = module.view(&draft, "wifi").expect("wifi view");
    let text = serde_json::to_string(&view).expect("view json");
    assert!(text.contains("Home Net (2437 MHz)"));
    assert!(text.contains("Guest (5180 MHz)"));
    assert!(text.contains("WPA2"));
    let table = find_node(&view.nodes, "network_wifi_networks").expect("network table");
    assert_eq!(
        table.extensions[SELECTION_EXTENSION]["capability"],
        json!(CAP_WIFI_SELECT)
    );
    module.invoke(&mut draft, CAP_WIFI_SCAN, &json!({})).expect("scan");
    assert_eq!(module.wifi_or_unavailable().state, "scanning");
    *backend.wifi.lock().expect("wifi") = wifi_fixture();

    let error = module
        .invoke(
            &mut draft,
            CAP_WIFI_SELECT,
            &json!({"network": "Guest (5180 MHz)"}),
        )
        .expect_err("unsupported network");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = module
        .invoke(
            &mut draft,
            CAP_WIFI_SELECT,
            &json!({"network": "Missing (2437 MHz)"}),
        )
        .expect_err("missing network");
    assert_eq!(error.code, ErrorCode::Validation);

    module
        .invoke(
            &mut draft,
            CAP_WIFI_SELECT,
            &json!({"network": "Home Net (2437 MHz)"}),
        )
        .expect("select");
    assert_eq!(draft["wifi_dialog"], "connect");
    assert_eq!(draft["wifi_selected"], "Home Net (2437 MHz)");
    let dialog = module.view(&draft, "wifi").expect("dialog view");
    let dialog_text = serde_json::to_string(&dialog).expect("dialog json");
    assert!(dialog_text.contains("network_wifi_passphrase"));
    assert!(find_node(&dialog.nodes, "network_wifi_dialogs").is_some());

    let passphrase = "correct horse battery";
    let error = module
        .invoke(&mut draft, CAP_WIFI_CONFIGURE, &json!({"passphrase": "short"}))
        .expect_err("short passphrase");
    assert_eq!(error.code, ErrorCode::Validation);
    assert!(!error.message.contains("short"));
    module
        .invoke(
            &mut draft,
            CAP_WIFI_CONFIGURE,
            &json!({"passphrase": passphrase}),
        )
        .expect("stage passphrase");
    assert!(!serde_json::to_string(&draft).unwrap().contains(passphrase));
    assert!(
        !serde_json::to_string(&module.view(&draft, "wifi").unwrap())
            .unwrap()
            .contains(passphrase)
    );
    assert!(
        !serde_json::to_string(&module.validate(&draft).unwrap())
            .unwrap()
            .contains(passphrase)
    );
    let plan = module.plan(&base, &draft).expect("empty plan");
    assert!(plan.steps.is_empty());
    assert!(!serde_json::to_string(&plan).unwrap().contains(passphrase));

    module.invoke(&mut draft, CAP_WIFI_CONNECT, &json!({})).expect("connect");
    let call = backend.connect.lock().expect("connect").clone().expect("recorded");
    assert_eq!(call.ssid, b"Home Net");
    assert_eq!(call.passphrase, passphrase);
    assert_eq!(call.frequency, Some(2437));
    assert!(draft.get("wifi_dialog").is_none());
    assert_eq!(draft["wifi_active_ssid"], "Home Net (2437 MHz)");
    assert!(!serde_json::to_string(&draft).unwrap().contains(passphrase));
    assert_eq!(module.wifi_or_unavailable().state, "connected");

    let connected = module.view(&draft, "wifi").expect("connected view");
    let connected_text = serde_json::to_string(&connected).unwrap();
    assert!(connected_text.contains("Connected"));
    assert!(connected_text.contains("ch 6 · 2437 MHz"));
    assert!(!connected_text.contains(passphrase));

    module.invoke(&mut draft, CAP_WIFI_DISCONNECT, &json!({})).expect("disconnect");
    module.invoke(&mut draft, CAP_WIFI_FORGET, &json!({})).expect("forget");
    let calls = backend.calls.lock().expect("calls").clone();
    assert_eq!(calls, vec!["scan", "connect", "disconnect", "forget"]);
    assert!(draft.get("wifi_active_ssid").is_none());
}

#[test]
fn wifi_connected_view_shows_ssid_and_saved_profiles_without_no_networks_banner() {
    let mut wifi = wifi_fixture();
    wifi.state = "connected".to_owned();
    wifi.channel = Some(6);
    wifi.frequency_mhz = Some(2437);
    wifi.current_ssid = Some(b"Home Net".to_vec());
    wifi.saved_networks = vec![b"Home Net".to_vec(), b"Guest House".to_vec()];
    wifi.networks.clear();
    let backend = MemoryBackend::new(static_config())
        .with_live(live_fixture())
        .with_wifi(wifi);
    let mut module = NetworkModule::new(backend.clone());
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    let view = module.view(&draft, "wifi").expect("wifi view");
    let text = serde_json::to_string(&view).expect("view json");
    assert!(text.contains("Connected"));
    assert!(text.contains("Home Net"));
    assert!(text.contains("Guest House"));
    assert!(!text.contains("No networks found"));
    let saved = find_node(&view.nodes, "network_wifi_saved").expect("saved table");
    assert_eq!(
        saved.extensions[DELETE_EXTENSION]["capability"],
        json!(CAP_WIFI_FORGET)
    );
    module
        .invoke(
            &mut draft,
            CAP_WIFI_FORGET,
            &json!({"network": "Guest House"}),
        )
        .expect("forget saved");
    {
        let status = backend.wifi.lock().expect("wifi");
        assert_eq!(status.saved_networks, vec![b"Home Net".to_vec()]);
        assert_eq!(status.current_ssid, Some(b"Home Net".to_vec()));
    }
    module
        .invoke(&mut draft, CAP_WIFI_DISCONNECT, &json!({}))
        .expect("disconnect");
    {
        let status = backend.wifi.lock().expect("wifi");
        assert_eq!(status.state, "idle");
        assert_eq!(status.saved_networks, vec![b"Home Net".to_vec()]);
    }
    let disconnected = module.view(&draft, "wifi").expect("disconnected view");
    let disconnected_text = serde_json::to_string(&disconnected).expect("view json");
    assert!(disconnected_text.contains("Reconnect"));
    assert!(disconnected_text.contains("Home Net"));
    module
        .invoke(&mut draft, CAP_WIFI_FORGET, &json!({}))
        .expect("forget current");
    let status = backend.wifi.lock().expect("wifi");
    assert!(status.saved_networks.is_empty());
    assert!(status.current_ssid.is_none());
    assert_eq!(
        backend.calls.lock().expect("calls").as_slice(),
        &["forget-saved", "disconnect", "forget"]
    );
}

#[test]
fn wifi_country_edits_validate_plan_apply_and_compensate() {
    let backend = MemoryBackend::new(static_config()).with_wifi(wifi_fixture());
    let mut module = NetworkModule::new(backend.clone());
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    let error = module
        .invoke(&mut draft, CAP_CONFIGURE, &json!({"country": "us"}))
        .expect_err("lowercase country");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = module
        .invoke(&mut draft, CAP_CONFIGURE, &json!({"country": "USA"}))
        .expect_err("three letters");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = module
        .invoke(&mut draft, CAP_CONFIGURE, &json!({"country": "US 1000"}))
        .expect_err("revision too large");
    assert_eq!(error.code, ErrorCode::Validation);
    module
        .invoke(&mut draft, CAP_CONFIGURE, &json!({"country": "US 0"}))
        .expect("configure country");
    assert_eq!(draft["wifi_country_input"], "US 0");
    let view = module.view(&draft, "wifi").expect("wifi view");
    let country = find_node(&view.nodes, "network_wifi_country").expect("country field");
    assert_eq!(country.value, Some(json!("US 0")));
    assert!(find_node(&view.nodes, "network_wifi_country_save").is_some());
    assert!(
        module
            .validate(&draft)
            .expect("validate")
            .warnings
            .iter()
            .any(|warning| warning.message.contains("next boot"))
    );
    module
        .invoke(&mut draft, CAP_WIFI_COUNTRY_SAVE, &json!({}))
        .expect("country action");
    let plan = module.plan(&base, &draft).expect("plan");
    assert_eq!(plan.steps.len(), 1);
    assert_eq!(plan.steps[0].step_id, "network.wifi_country");
    assert_eq!(
        plan.diff
            .iter()
            .find(|entry| entry.target == "network.wifi_country")
            .expect("country diff")
            .after,
        Some(json!("US 0"))
    );
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module.apply(&draft, &plan.steps, &prepared).expect("apply");
    assert_eq!(backend.wifi_country().as_deref(), Some("US 0"));
    module.compensate(&prepared).expect("compensate");
    assert_eq!(backend.wifi_country(), None);

    module
        .invoke(&mut draft, CAP_CONFIGURE, &json!({"country": ""}))
        .expect("clear country");
    assert_eq!(draft["wifi_country_input"], "");
    let plan = module.plan(&base, &draft).expect("empty plan");
    assert!(plan.steps.is_empty());
}

#[test]
fn wifi_cancel_clears_staged_secret_and_unavailable_page_is_honest() {
    let backend = MemoryBackend::new(static_config()).with_wifi(wifi_fixture());
    let mut module = NetworkModule::new(backend.clone());
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(
            &mut draft,
            CAP_WIFI_SELECT,
            &json!({"network": "Home Net (2437 MHz)"}),
        )
        .expect("select");
    module
        .invoke(&mut draft, CAP_WIFI_CONFIGURE, &json!({"passphrase": "password1"}))
        .expect("password");
    module.invoke(&mut draft, CAP_WIFI_CANCEL, &json!({})).expect("cancel");
    assert!(draft.get("wifi_dialog").is_none());
    let error = module
        .invoke(&mut draft, CAP_WIFI_CONNECT, &json!({}))
        .expect_err("no dialog");
    assert_eq!(error.code, ErrorCode::Validation);

    let unavailable = NetworkModule::new(MemoryBackend::new(NetworkConfig::dhcp(None)));
    let base = unavailable.probe().expect("probe");
    let view = unavailable.view(&base.persistent, "wifi").expect("wifi");
    let text = serde_json::to_string(&view).unwrap();
    assert!(text.contains("not configured"));
    assert!(find_node(&view.nodes, "network_wifi_networks").is_none());
}

#[test]
fn live_backend_reads_legacy_file_and_writes_per_interface_drop_in() {
    let root = std::env::temp_dir().join(format!(
        "raven-module-network-live-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(root.join("etc/raven/conf.d")).unwrap();
    std::fs::write(
        root.join("etc/raven/conf.d/network.toml"),
        "[network]\nhostname = \"legacy\"\nmode = \"static\"\n\
         [network.static]\naddress = \"10.0.2.15\"\nprefix = 24\n",
    )
    .unwrap();
    let backend = LiveNetworkBackend::at(&root);
    let config = backend.read_config().expect("read legacy");
    assert_eq!(config.interface("eth0").unwrap().mode, NetworkMode::Static);
    let mut module = NetworkModule::new(backend);
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(
            &mut draft,
            CAP_CONFIGURE,
            &json!({"interface": "eth0", "address": "10.0.2.16"}),
        )
        .expect("configure");
    let plan = module.plan(&base, &draft).expect("plan");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module.apply(&draft, &plan.steps, &prepared).expect("apply");
    let text = std::fs::read_to_string(root.join("etc/raven/conf.d/network.toml")).unwrap();
    assert!(text.contains("[network.interface.eth0]"));
    assert!(text.contains("[network.interface.eth0.static]"));
    assert!(text.contains("address = \"10.0.2.16\""));
    assert!(!text.contains("mode = \"dhcp\"\n[network.static]"));
    module
        .invoke(&mut draft, CAP_CONFIGURE, &json!({"country": "US 100"}))
        .expect("configure country");
    assert!(!module.view(&draft, "wifi").unwrap().nodes.is_empty());
    let plan = module.plan(&base, &draft).expect("plan country");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare country");
    module.apply(&draft, &plan.steps, &prepared).expect("apply country");
    let country_path = root.join("etc/raven/wifi-country");
    assert_eq!(std::fs::read_to_string(&country_path).unwrap(), "US 100\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&country_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644);
    }
    assert_eq!(backend_wifi_country(&root), Some("US 100".to_owned()));
    module.compensate(&prepared).expect("compensate country");
    assert!(!country_path.exists());
    let _ = std::fs::remove_dir_all(root);
}

fn backend_wifi_country(root: &std::path::Path) -> Option<String> {
    std::fs::read_to_string(root.join("etc/raven/wifi-country"))
        .ok()
        .map(|text| text.trim().to_owned())
}
