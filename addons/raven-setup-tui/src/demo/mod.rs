// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Demo-only in-process class modules used by `--demo` for visual validation.
//!
//! These classes are not shipped Raven Setup modules: they exist only so the generic renderer can
//! be previewed across the planned navigation tree before the remaining real modules land.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use raven_setup::catalog::{
    CapabilityDescriptor, CapabilityKind, ClassDescriptor, ConfigurationDescriptor, ModuleKind,
    Navigation, PageDescriptor,
};
use raven_setup::control::ControlPlane;
use raven_setup::registry::{ModuleApplied, ModuleFactory, ModulePlan, SetupModule};
use raven_setup::sdk::ModuleManifest;
use raven_setup::session::{
    InvokeResult, PlanDiffEntry, PlanStep, ProbeResult, StateCategory, ValidationResult, View,
    ViewNode, ViewNodeKind,
};
use raven_setup::transaction::TransactionSemantics;
use raven_setup::wire::{ErrorCode, ProtocolError, ProtocolRange};
use serde_json::{Value, json};

use crate::view::{BINDING_EXTENSION, OPTIONS_EXTENSION};

#[derive(Clone)]
struct DemoState {
    persistent: Value,
    revision: String,
    generation: u64,
}

struct DemoModule {
    manifest: ModuleManifest,
    descriptor: ClassDescriptor,
    shared: Arc<Mutex<DemoState>>,
}

impl DemoModule {
    #[allow(clippy::too_many_arguments)]
    fn new(
        class: &str,
        category: &str,
        category_title: &str,
        title: &str,
        order: i32,
        pages: &[(&str, &str, i32)],
        capabilities: Vec<CapabilityDescriptor>,
        initial: Value,
    ) -> Self {
        let manifest = ModuleManifest {
            id: format!("demo-{class}"),
            kind: ModuleKind::Class,
            title: category_title.to_owned(),
            version: "0.1.0".to_owned(),
            disabled: false,
            class: Some(class.to_owned()),
            own_class: None,
            target_class: None,
            target_category: None,
            category: category.to_owned(),
            category_title: Some(category_title.to_owned()),
            navigation_order: order,
            mode: Some(class.to_owned()),
            protocol: ProtocolRange::CURRENT,
            executable: format!("demo-{class}"),
            service_identity: format!("demo-{class}"),
            service_args: Vec::new(),
            privileges: Vec::new(),
            capabilities: capabilities.iter().map(|cap| cap.id.clone()).collect(),
            dependencies: Vec::new(),
            provides: Vec::new(),
            resources: Vec::new(),
            packaging: None,
            pages: Vec::new(),
            capability_meta: Vec::new(),
        };
        let descriptor = ClassDescriptor {
            id: class.to_owned(),
            category: category.to_owned(),
            navigation: Navigation {
                category_title: category_title.to_owned(),
                order,
            },
            title: title.to_owned(),
            module: manifest.id.clone(),
            version: manifest.version.clone(),
            configuration: ConfigurationDescriptor {
                state_model: vec![
                    StateCategory::Observed,
                    StateCategory::Running,
                    StateCategory::Persistent,
                    StateCategory::Candidate,
                ],
                supports_confirmed_commit: false,
            },
            pages: pages
                .iter()
                .map(|(id, page_title, page_order)| PageDescriptor {
                    id: (*id).to_owned(),
                    title: (*page_title).to_owned(),
                    order: *page_order,
                })
                .collect(),
            capabilities,
            cli_commands: Vec::new(),
        };
        let mut module = Self {
            manifest,
            descriptor,
            shared: Arc::new(Mutex::new(DemoState {
                persistent: initial,
                revision: "demo-rev-1".to_owned(),
                generation: 1,
            })),
        };
        module.manifest.pages = module
            .descriptor
            .pages
            .iter()
            .map(|page| raven_setup::sdk::ManifestPage {
                id: page.id.clone(),
                title: page.title.clone(),
                order: page.order,
            })
            .collect();
        module.manifest.capability_meta = module
            .descriptor
            .capabilities
            .iter()
            .map(|capability| raven_setup::sdk::ManifestCapability {
                id: capability.id.clone(),
                kind: capability.kind,
                summary: capability.summary.clone(),
            })
            .collect();
        module
    }

    fn disabled(mut self) -> Self {
        self.manifest.disabled = true;
        self
    }

    fn factory(&self) -> Box<dyn ModuleFactory> {
        let manifest = self.manifest.clone();
        let descriptor = self.descriptor.clone();
        let shared = self.shared.clone();
        Box::new(move |_manifest: &ModuleManifest| {
            Ok(Box::new(DemoModule {
                manifest: manifest.clone(),
                descriptor: descriptor.clone(),
                shared: shared.clone(),
            }) as Box<dyn SetupModule>)
        })
    }
}

fn query(id: &str, summary: &str) -> CapabilityDescriptor {
    CapabilityDescriptor {
        id: id.to_owned(),
        kind: CapabilityKind::Query,
        summary: summary.to_owned(),
        schema: json!({"type":"object","properties":{},"additionalProperties":false}),
        semantics: None,
        confirmed_commit: None,
    }
}

fn mutation(id: &str, summary: &str, properties: Value, required: &[&str]) -> CapabilityDescriptor {
    CapabilityDescriptor {
        id: id.to_owned(),
        kind: CapabilityKind::Mutation,
        summary: summary.to_owned(),
        schema: json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false
        }),
        semantics: Some(TransactionSemantics::Compensating),
        confirmed_commit: None,
    }
}

fn node(id: &str, kind: ViewNodeKind, label: &str, value: Value) -> ViewNode {
    ViewNode {
        id: id.to_owned(),
        kind,
        label: Some(label.to_owned()),
        title: None,
        help: None,
        value: Some(value),
        children: Vec::new(),
        action: None,
        fallback: None,
        required: None,
        accessibility: None,
        extensions: BTreeMap::new(),
    }
}

fn help_node(id: &str, text: &str) -> ViewNode {
    let mut node = node(id, ViewNodeKind::Help, "", Value::Null);
    node.value = Some(json!(text));
    node
}

fn bound(mut node: ViewNode, capability: &str, argument: &str) -> ViewNode {
    node.extensions.insert(
        BINDING_EXTENSION.to_owned(),
        json!({"capability": capability, "argument": argument}),
    );
    node
}

fn static_options(mut node: ViewNode, options: &[&str]) -> ViewNode {
    node.extensions.insert(
        OPTIONS_EXTENSION.to_owned(),
        Value::Array(options.iter().map(|value| json!(value)).collect()),
    );
    node
}

fn action_node(id: &str, label: &str, capability: &str, arguments: Value) -> ViewNode {
    let mut node = node(id, ViewNodeKind::Action, label, Value::Null);
    node.action = Some(raven_setup::session::ActionBinding {
        capability: capability.to_owned(),
        arguments: Some(arguments),
    });
    node
}

fn section(id: &str, title: &str, children: Vec<ViewNode>) -> ViewNode {
    let mut node = node(id, ViewNodeKind::Section, title, Value::Null);
    node.title = Some(title.to_owned());
    node.label = None;
    node.children = children;
    node
}

fn str_state<'a>(draft: &'a Value, key: &str, fallback: &'a str) -> &'a str {
    draft.get(key).and_then(Value::as_str).unwrap_or(fallback)
}

fn bool_state(draft: &Value, key: &str, fallback: bool) -> bool {
    draft.get(key).and_then(Value::as_bool).unwrap_or(fallback)
}

fn int_state(draft: &Value, key: &str, fallback: i64) -> i64 {
    draft.get(key).and_then(Value::as_i64).unwrap_or(fallback)
}

fn demo_view(class: &str, draft: &Value, page: &str) -> Result<View, ProtocolError> {
    let (title, nodes) = match (class, page) {
        ("system", "general") => {
            let hostname = str_state(draft, "hostname", "raven");
            let timezone = str_state(draft, "timezone", "UTC");
            let ssh = bool_state(draft, "ssh", true);
            let retention = int_state(draft, "retention_days", 30);
            (
                "General",
                vec![section(
                    "system_section",
                    "System",
                    vec![
                        help_node(
                            "system_help",
                            "Changes update the candidate draft and are only persisted after preview and explicit apply.",
                        ),
                        bound(
                            node("hostname", ViewNodeKind::Text, "Hostname", json!(hostname)),
                            "system.set",
                            "hostname",
                        ),
                        bound(
                            static_options(
                                node(
                                    "timezone",
                                    ViewNodeKind::Choice,
                                    "Timezone",
                                    json!(timezone),
                                ),
                                &["UTC", "Europe/Helsinki", "America/New_York"],
                            ),
                            "system.set",
                            "timezone",
                        ),
                        bound(
                            node(
                                "ssh_enabled",
                                ViewNodeKind::Boolean,
                                "Enable SSH",
                                json!(ssh),
                            ),
                            "system.set",
                            "ssh",
                        ),
                        bound(
                            node(
                                "retention_days",
                                ViewNodeKind::Numeric,
                                "Log retention (days)",
                                json!(retention),
                            ),
                            "system.set",
                            "retention_days",
                        ),
                        node(
                            "kernel_info",
                            ViewNodeKind::ReadOnly,
                            "Kernel",
                            json!("RavenBSD 0.1 aarch64"),
                        ),
                        action_node(
                            "system_apply",
                            "Apply settings",
                            "system.set",
                            json!({
                                "hostname": hostname,
                                "timezone": timezone,
                                "ssh": ssh,
                                "retention_days": retention
                            }),
                        ),
                    ],
                )],
            )
        }
        ("system", "advanced") => (
            "Advanced",
            vec![section(
                "advanced_section",
                "Release profile",
                vec![
                    node(
                        "release_summary",
                        ViewNodeKind::Summary,
                        "Installation",
                        json!("RavenBSD 0.1 (BASE)"),
                    ),
                    node(
                        "profiles_list",
                        ViewNodeKind::List,
                        "Enabled features",
                        json!(["setup", "rtop", "ssh", "ufs-root"]),
                    ),
                    help_node(
                        "advanced_help",
                        "Advanced module hooks appear here automatically when installed.",
                    ),
                ],
            )],
        ),
        ("network", "interfaces") => {
            let mode = str_state(draft, "mode", "DHCP");
            let mtu = int_state(draft, "mtu", 1500);
            (
                "Interfaces",
                vec![
                    section(
                        "interfaces_section",
                        "Interfaces",
                        vec![
                            node(
                                "interfaces_table",
                                ViewNodeKind::Table,
                                "Interfaces",
                                json!([
                                    ["Interface", "Address", "State"],
                                    ["eth0", "192.168.2.194/24", "up"],
                                    ["lo", "127.0.0.1/8", "up"]
                                ]),
                            ),
                            bound(
                                static_options(
                                    node(
                                        "interface_mode",
                                        ViewNodeKind::Choice,
                                        "Addressing",
                                        json!(mode),
                                    ),
                                    &["DHCP", "STATIC"],
                                ),
                                "network.set",
                                "mode",
                            ),
                            bound(
                                node("interface_mtu", ViewNodeKind::Numeric, "MTU", json!(mtu)),
                                "network.set",
                                "mtu",
                            ),
                            action_node(
                                "network_apply",
                                "Apply network",
                                "network.set",
                                json!({"mode": mode, "mtu": mtu}),
                            ),
                        ],
                    ),
                    section(
                        "network_help_section",
                        "Details",
                        vec![help_node(
                            "network_help",
                            "Network changes can require confirmed commit when a module declares a rollback path.",
                        )],
                    ),
                ],
            )
        }
        ("network", "wifi") => (
            "Wi-Fi",
            vec![section(
                "wifi_section",
                "Wireless",
                vec![
                    node(
                        "wifi_list",
                        ViewNodeKind::List,
                        "Interfaces",
                        json!([
                            "wlan0  disconnected",
                            "Scan available networks from a configured module capability"
                        ]),
                    ),
                    node(
                        "wifi_status",
                        ViewNodeKind::ReadOnly,
                        "Regulatory domain",
                        json!("00 (world)"),
                    ),
                ],
            )],
        ),
        ("network", "dns") => (
            "DNS",
            vec![section(
                "dns_section",
                "Resolvers",
                vec![
                    node(
                        "dns_list",
                        ViewNodeKind::List,
                        "Nameservers",
                        json!(["1.1.1.1", "9.9.9.9"]),
                    ),
                    node(
                        "dns_search",
                        ViewNodeKind::Text,
                        "Search domain",
                        json!("raven.local"),
                    ),
                ],
            )],
        ),
        ("network", "routing") => (
            "Routing",
            vec![section(
                "routing_section",
                "Routes",
                vec![node(
                    "routes_table",
                    ViewNodeKind::Table,
                    "IPv4 routes",
                    json!([
                        ["Destination", "Gateway", "Interface"],
                        ["default", "192.168.2.1", "eth0"],
                        ["192.168.2.0/24", "link#1", "eth0"]
                    ]),
                )],
            )],
        ),
        ("network", "mptcp") => (
            "MPTCP",
            vec![section(
                "mptcp_section",
                "Multipath TCP",
                vec![
                    node(
                        "mptcp_state",
                        ViewNodeKind::ReadOnly,
                        "State",
                        json!("disabled"),
                    ),
                    help_node(
                        "mptcp_help",
                        "MPTCP paths and limits are supplied by the network module.",
                    ),
                ],
            )],
        ),
        ("users", "users") => {
            let admin_user = str_state(draft, "admin_user", "root");
            let lock_root = bool_state(draft, "lock_root", false);
            (
                "Users & Groups",
                vec![section(
                    "users_section",
                    "Accounts",
                    vec![
                        node(
                            "accounts_list",
                            ViewNodeKind::List,
                            "Local accounts",
                            json!(["root  administrator", "raven  service account"]),
                        ),
                        bound(
                            node(
                                "admin_user",
                                ViewNodeKind::Text,
                                "Administrator",
                                json!(admin_user),
                            ),
                            "users.set",
                            "admin_user",
                        ),
                        node(
                            "root_password",
                            ViewNodeKind::Secret,
                            "New root password",
                            json!(""),
                        ),
                        bound(
                            node(
                                "lock_root",
                                ViewNodeKind::Boolean,
                                "Lock root password login",
                                json!(lock_root),
                            ),
                            "users.set",
                            "lock_root",
                        ),
                        node(
                            "confirm_users",
                            ViewNodeKind::Confirmation,
                            "Apply account changes",
                            json!("Explicit confirmation is required before persistence."),
                        ),
                        action_node(
                            "users_apply",
                            "Apply users",
                            "users.set",
                            json!({"admin_user": admin_user, "lock_root": lock_root}),
                        ),
                    ],
                )],
            )
        }
        ("hardware", "devices") => (
            "Devices",
            vec![section(
                "devices_section",
                "Hardware",
                vec![node(
                    "devices_table",
                    ViewNodeKind::Table,
                    "Detected devices",
                    json!([
                        ["Device", "Bus", "Driver"],
                        ["genet", "platform", "if_genet"],
                        ["xhci", "pci", "xhci"],
                        ["sdcard", "platform", "sdhci"]
                    ]),
                )],
            )],
        ),
        ("hardware", "drivers") => (
            "Drivers",
            vec![section(
                "drivers_section",
                "Drivers",
                vec![
                    node(
                        "drivers_list",
                        ViewNodeKind::List,
                        "Loaded drivers",
                        json!(["genet", "xhci", "sdhci", "uart"]),
                    ),
                    node(
                        "drivers_hierarchy",
                        ViewNodeKind::HierarchicalNavigation,
                        "Buses",
                        Value::Null,
                    ),
                ],
            )],
        ),
        ("storage", "disks") => (
            "Disks",
            vec![section(
                "disks_section",
                "Disks",
                vec![
                    node(
                        "disks_table",
                        ViewNodeKind::Table,
                        "Block devices",
                        json!([
                            ["Device", "Size", "Model"],
                            ["da0", "32 GiB", "SDHC"],
                            ["cd0", "1.2 GiB", "Virtual CD"]
                        ]),
                    ),
                    node(
                        "scrub_progress",
                        ViewNodeKind::Progress,
                        "Free-space verification",
                        json!({"done": 7, "total": 10, "message": "Scrubbing free space"}),
                    ),
                ],
            )],
        ),
        ("storage", "partitions") => (
            "Partitions",
            vec![section(
                "partitions_section",
                "Partitions",
                vec![node(
                    "partitions_table",
                    ViewNodeKind::Table,
                    "Partition table",
                    json!([
                        ["Partition", "Type", "Offset"],
                        ["da0p1", "EFI", "0"],
                        ["da0p2", "UFS2", "64 MiB"]
                    ]),
                )],
            )],
        ),
        ("storage", "filesystems") => (
            "Filesystems",
            vec![section(
                "filesystems_section",
                "Filesystems",
                vec![
                    node(
                        "fs_root",
                        ViewNodeKind::ReadOnly,
                        "Root filesystem",
                        json!("UFS2"),
                    ),
                    node(
                        "fs_list",
                        ViewNodeKind::List,
                        "Mounted filesystems",
                        json!(["/  ufs  rw", "/tmp  tmpfs  rw"]),
                    ),
                ],
            )],
        ),
        ("storage", "mounts") => (
            "Mounts",
            vec![section(
                "mounts_section",
                "Mounts",
                vec![node(
                    "mounts_table",
                    ViewNodeKind::Table,
                    "Active mounts",
                    json!([
                        ["Mount", "Device", "Type"],
                        ["/", "/dev/da0p2", "ufs"],
                        ["/tmp", "tmpfs", "tmpfs"]
                    ]),
                )],
            )],
        ),
        ("packages", "packages") => (
            "Packages",
            vec![section(
                "packages_section",
                "Installed packages",
                vec![
                    node(
                        "packages_table",
                        ViewNodeKind::Table,
                        "Packages",
                        json!([
                            ["Name", "Version", "State"],
                            ["raven-setup", "0.1.0", "installed"],
                            ["rtop", "0.1.0", "installed"]
                        ]),
                    ),
                    node(
                        "package_progress",
                        ViewNodeKind::Progress,
                        "Repository index",
                        json!({"done": 4, "total": 5, "message": "Indexing packages"}),
                    ),
                ],
            )],
        ),
        ("packages", "repositories") => (
            "Repositories",
            vec![section(
                "repositories_section",
                "Repositories",
                vec![
                    node(
                        "repositories_list",
                        ViewNodeKind::List,
                        "Configured repositories",
                        json!([
                            "base  https://packages.ravenbsd.org/base",
                            "extra  https://packages.ravenbsd.org/extra"
                        ]),
                    ),
                    action_node(
                        "refresh_index",
                        "Refresh package index",
                        "packages.status",
                        json!({}),
                    ),
                ],
            )],
        ),
        _ => {
            return Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown demo page `{class}/{page}`"),
            ));
        }
    };
    let view = View {
        title: Some(title.to_owned()),
        nodes,
    };
    raven_setup::sdk::validate_view(&view)?;
    Ok(view)
}

impl SetupModule for DemoModule {
    fn descriptor(&self) -> Result<ClassDescriptor, ProtocolError> {
        Ok(self.descriptor.clone())
    }

    fn probe(&self) -> Result<ProbeResult, ProtocolError> {
        let state = self.shared.lock().expect("state");
        Ok(ProbeResult {
            class: self.descriptor.id.clone(),
            revision: state.revision.clone(),
            state_model: vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ],
            observed: state.persistent.clone(),
            running: state.persistent.clone(),
            persistent: state.persistent.clone(),
            differences: Vec::new(),
            updated_at: "2026-01-01T00:00:00Z".to_owned(),
        })
    }

    fn view(&self, draft: &Value, page: &str) -> Result<View, ProtocolError> {
        demo_view(&self.descriptor.id, draft, page)
    }

    fn invoke(
        &mut self,
        draft: &mut Value,
        capability: &str,
        arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError> {
        if capability == format!("{}.status", self.descriptor.id) {
            return Ok(InvokeResult::query(json!({"state": draft})));
        }
        if let (Some(target), Some(args)) = (draft.as_object_mut(), arguments.as_object()) {
            for (key, value) in args {
                target.insert(key.clone(), value.clone());
            }
        }
        Ok(InvokeResult::mutation(String::new()))
    }

    fn validate(&self, _draft: &Value) -> Result<ValidationResult, ProtocolError> {
        Ok(ValidationResult {
            valid: true,
            errors: Vec::new(),
            warnings: Vec::new(),
            draft_revision: String::new(),
        })
    }

    fn plan(&self, base: &ProbeResult, draft: &Value) -> Result<ModulePlan, ProtocolError> {
        if draft == &base.persistent {
            return Ok(ModulePlan {
                diff: Vec::new(),
                steps: Vec::new(),
                targets: vec!["state".to_owned()],
                warnings: Vec::new(),
                semantics: TransactionSemantics::Compensating,
                confirmation: None,
            });
        }
        let step = PlanStep {
            step_id: "step-1".to_owned(),
            owner: self.descriptor.id.clone(),
            target: "state".to_owned(),
            action: "set".to_owned(),
            field: Some("state".to_owned()),
            before: Some(base.persistent.clone()),
            after: Some(draft.clone()),
            sensitive: false,
            semantics: TransactionSemantics::Compensating,
            resources: vec![format!("{}/state", self.descriptor.id)],
            depends_on: Vec::new(),
        };
        Ok(ModulePlan {
            diff: vec![PlanDiffEntry {
                target: "state".to_owned(),
                action: "set".to_owned(),
                field: Some("state".to_owned()),
                before: Some(base.persistent.clone()),
                after: Some(draft.clone()),
                sensitive: false,
            }],
            steps: vec![step],
            targets: vec!["state".to_owned()],
            warnings: Vec::new(),
            semantics: TransactionSemantics::Compensating,
            confirmation: None,
        })
    }

    fn prepare(&mut self, _draft: &Value, _steps: &[PlanStep]) -> Result<Value, ProtocolError> {
        Ok(json!({"previous": self.shared.lock().expect("state").persistent.clone()}))
    }

    fn apply(
        &mut self,
        draft: &Value,
        _steps: &[PlanStep],
        _prepared: &Value,
    ) -> Result<ModuleApplied, ProtocolError> {
        let mut state = self.shared.lock().expect("state");
        state.persistent = draft.clone();
        state.generation += 1;
        state.revision = format!("demo-rev-{}", state.generation);
        Ok(ModuleApplied {
            applied: true,
            message: None,
        })
    }

    fn compensate(&mut self, prepared: &Value) -> Result<(), ProtocolError> {
        let previous = prepared.get("previous").cloned().unwrap_or(Value::Null);
        let mut state = self.shared.lock().expect("state");
        state.persistent = previous;
        state.generation += 1;
        state.revision = format!("demo-rev-{}", state.generation);
        Ok(())
    }
}

/// Install sample classes across the planned navigation tree.
pub fn install_demo_modules(plane: &mut ControlPlane) {
    let modules = vec![
        DemoModule::new(
            "system",
            "system",
            "System",
            "System",
            10,
            &[("general", "General", 10), ("advanced", "Advanced", 20)],
            vec![
                query("system.status", "Show system summary"),
                mutation(
                    "system.set",
                    "Update general system settings",
                    json!({
                        "hostname": {"type":"string"},
                        "timezone": {"type":"string", "enum":["UTC","Europe/Helsinki","America/New_York"]},
                        "ssh": {"type":"boolean"},
                        "retention_days": {"type":"integer"}
                    }),
                    &[],
                ),
            ],
            json!({"hostname": "raven", "timezone": "UTC", "ssh": true, "retention_days": 30}),
        ),
        DemoModule::new(
            "network",
            "network",
            "Network",
            "Network",
            20,
            &[
                ("interfaces", "Interfaces", 10),
                ("wifi", "Wi-Fi", 20),
                ("dns", "DNS", 30),
                ("routing", "Routing", 40),
                ("mptcp", "MPTCP", 50),
            ],
            vec![
                query("network.status", "Show network summary"),
                mutation(
                    "network.set",
                    "Update interface configuration",
                    json!({
                        "mode": {"type":"string", "enum":["DHCP","STATIC"]},
                        "mtu": {"type":"integer"}
                    }),
                    &[],
                ),
            ],
            json!({"mode": "DHCP", "mtu": 1500}),
        ),
        DemoModule::new(
            "users",
            "security",
            "Security",
            "Security",
            30,
            &[("users", "Users & Groups", 10)],
            vec![
                query("users.status", "Show users summary"),
                mutation(
                    "users.set",
                    "Update user account settings",
                    json!({
                        "admin_user": {"type":"string"},
                        "lock_root": {"type":"boolean"}
                    }),
                    &[],
                ),
            ],
            json!({"admin_user": "root", "lock_root": false}),
        ),
        DemoModule::new(
            "hardware",
            "hardware",
            "Hardware",
            "Hardware",
            40,
            &[("devices", "Devices", 10), ("drivers", "Drivers", 20)],
            vec![query("hardware.status", "Show hardware summary")],
            json!({"platform": "pi4"}),
        ),
        DemoModule::new(
            "storage",
            "storage",
            "Storage",
            "Storage",
            50,
            &[
                ("disks", "Disks", 10),
                ("partitions", "Partitions", 20),
                ("filesystems", "Filesystems", 30),
                ("mounts", "Mounts", 40),
            ],
            vec![query("storage.status", "Show storage summary")],
            json!({"root": "ufs"}),
        ),
        DemoModule::new(
            "packages",
            "software",
            "Software",
            "Software",
            60,
            &[
                ("packages", "Packages", 10),
                ("repositories", "Repositories", 20),
            ],
            vec![query("packages.status", "Show package summary")],
            json!({"installed": ["raven-setup", "rtop"]}),
        )
        .disabled(),
    ];
    for module in modules {
        plane
            .register_builtin_module(module.manifest.clone(), module.factory())
            .expect("register demo module");
    }
}

#[cfg(test)]
#[path = "demo_ut.rs"]
mod tests;
