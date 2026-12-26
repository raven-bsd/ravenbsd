// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::Value;

use super::{ModuleFactory, Registry};
use crate::catalog::{ClassDescriptor, ConfigurationDescriptor, ModuleState, Navigation};
use crate::events::EventTopic;
use crate::registry::{ModuleApplied, ModulePlan, SetupModule};
use crate::sdk::ModuleManifest;
use crate::session::{InvokeResult, PlanStep, ProbeResult, StateCategory, ValidationResult};
use crate::wire::{ErrorCode, ProtocolError, ProtocolRange};

fn scratch(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "raven-setup-registry-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch");
    path
}

fn write_manifest(root: &std::path::Path, dir: &str, text: &str) {
    let path = root.join(dir);
    std::fs::create_dir_all(&path).expect("module dir");
    std::fs::write(path.join("module.toml"), text).expect("manifest");
}

fn class_toml(id: &str, class: &str, version: &str, protocol: &str, deps: &[&str]) -> String {
    let mut text = format!(
        "id = \"{id}\"\nkind = \"class\"\ntitle = \"{class}\"\nversion = \"{version}\"\nclass = \"{class}\"\ncategory = \"network\"\nprotocol = {protocol}\nexecutable = \"module\"\nservice_identity = \"svc-{class}\"\n"
    );
    for dependency in deps {
        text.push_str(&format!("[[dependencies]]\nid = \"{dependency}\"\n"));
    }
    text
}

struct TestModule {
    manifest: ModuleManifest,
}

impl SetupModule for TestModule {
    fn descriptor(&self) -> Result<ClassDescriptor, ProtocolError> {
        Ok(ClassDescriptor {
            id: self.manifest.class.clone().unwrap_or_default(),
            category: self.manifest.category.clone(),
            navigation: Navigation {
                category_title: self.manifest.title.clone(),
                order: self.manifest.navigation_order,
            },
            title: self.manifest.title.clone(),
            module: self.manifest.id.clone(),
            version: self.manifest.version.clone(),
            configuration: ConfigurationDescriptor {
                state_model: vec![StateCategory::Observed],
                supports_confirmed_commit: false,
            },
            pages: Vec::new(),
            capabilities: Vec::new(),
            cli_commands: Vec::new(),
        })
    }

    fn probe(&self) -> Result<ProbeResult, ProtocolError> {
        Err(ProtocolError::new(ErrorCode::Unsupported, "unused"))
    }

    fn invoke(
        &mut self,
        _draft: &mut Value,
        _capability: &str,
        _arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError> {
        Err(ProtocolError::new(ErrorCode::Unsupported, "unused"))
    }

    fn validate(&self, _draft: &Value) -> Result<ValidationResult, ProtocolError> {
        Err(ProtocolError::new(ErrorCode::Unsupported, "unused"))
    }

    fn plan(&self, _base: &ProbeResult, _draft: &Value) -> Result<ModulePlan, ProtocolError> {
        Err(ProtocolError::new(ErrorCode::Unsupported, "unused"))
    }

    fn prepare(&mut self, _draft: &Value, _steps: &[PlanStep]) -> Result<Value, ProtocolError> {
        Err(ProtocolError::new(ErrorCode::Unsupported, "unused"))
    }

    fn apply(
        &mut self,
        _draft: &Value,
        _steps: &[PlanStep],
        _prepared: &Value,
    ) -> Result<ModuleApplied, ProtocolError> {
        Err(ProtocolError::new(ErrorCode::Unsupported, "unused"))
    }

    fn compensate(&mut self, _prepared: &Value) -> Result<(), ProtocolError> {
        Err(ProtocolError::new(ErrorCode::Unsupported, "unused"))
    }
}

fn factory(log: Arc<Mutex<Vec<String>>>) -> Box<dyn ModuleFactory> {
    Box::new(move |manifest: &ModuleManifest| {
        log.lock().expect("log").push(manifest.id.clone());
        Ok(Box::new(TestModule {
            manifest: manifest.clone(),
        }) as Box<dyn SetupModule>)
    })
}

#[test]
fn catalog_starts_no_backends_and_activation_respects_dependencies() {
    let root = scratch("catalog");
    write_manifest(
        &root,
        "base",
        &class_toml(
            "raven-module-base",
            "base",
            "1.0.0",
            "{ min = { major = 1, minor = 0 }, max = { major = 1, minor = 1 } }",
            &[],
        ),
    );
    write_manifest(
        &root,
        "network",
        &class_toml(
            "raven-module-network",
            "network",
            "1.0.0",
            "{ min = { major = 1, minor = 0 }, max = { major = 1, minor = 1 } }",
            &["raven-module-base"],
        ),
    );
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut registry = Registry::new(ProtocolRange::CURRENT).expect("registry");
    registry.register_factory("raven-module-base", factory(log.clone()));
    registry.register_factory("raven-module-network", factory(log.clone()));
    registry.discover_dir(&root).expect("discover");
    let catalog = registry.catalog();
    assert_eq!(catalog.modules.len(), 2);
    assert!(
        catalog
            .modules
            .iter()
            .all(|module| module.state == ModuleState::Discovered)
    );
    assert!(
        log.lock().expect("log").is_empty(),
        "catalog must not start modules"
    );

    assert_eq!(
        registry.describe_class("network").expect("describe").id,
        "network"
    );
    assert_eq!(
        log.lock().expect("log").as_slice(),
        &[
            "raven-module-base".to_owned(),
            "raven-module-network".to_owned()
        ]
    );
    assert_eq!(
        registry.module_state("raven-module-base"),
        Some(ModuleState::Active)
    );
    assert_eq!(
        registry.module_state("raven-module-network"),
        Some(ModuleState::Active)
    );
    let sequences: Vec<u64> = registry
        .events()
        .iter()
        .filter(|event| event.topic == EventTopic::RegistryChanged)
        .filter_map(|event| event.sequence)
        .collect();
    assert!(sequences.windows(2).all(|pair| pair[0] < pair[1]));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn catalog_normalizes_unknown_categories_to_misc() {
    let root = scratch("unknown-category");
    let manifest = class_toml(
        "raven-module-yield",
        "yield",
        "1.0.0",
        "{ min = { major = 1, minor = 0 }, max = { major = 1, minor = 1 } }",
        &[],
    )
    .replace("category = \"network\"", "category = \"yield\"");
    write_manifest(&root, "yield", &manifest);
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut registry = Registry::new(ProtocolRange::CURRENT).expect("registry");
    registry.register_factory("raven-module-yield", factory(log));
    registry.discover_dir(&root).expect("discover");
    let catalog = registry.catalog();
    let module = &catalog.modules[0];
    assert_eq!(module.category, "misc");
    assert_eq!(module.navigation.category_title, "Misc");
    assert!(module.compatible);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn duplicate_class_identity_and_extension_namespaces_are_rejected() {
    let root = scratch("conflicts");
    write_manifest(
        &root,
        "a-owner",
        &class_toml(
            "raven-module-network",
            "network",
            "1.0.0",
            "{ min = { major = 1, minor = 0 }, max = { major = 1, minor = 1 } }",
            &[],
        ),
    );
    write_manifest(
        &root,
        "z-conflict",
        &class_toml(
            "raven-module-conflict",
            "network",
            "1.0.0",
            "{ min = { major = 1, minor = 0 }, max = { major = 1, minor = 1 } }",
            &[],
        ),
    );
    write_manifest(
        &root,
        "valid-extension",
        "id = \"vendor.vpn\"\nkind = \"extension\"\ntitle = \"VPN\"\nversion = \"1.0.0\"\nown_class = \"vpn\"\ntarget_class = \"network\"\ncategory = \"network\"\nprotocol = { min = { major = 1, minor = 0 }, max = { major = 1, minor = 1 } }\nexecutable = \"module\"\nservice_identity = \"vendor-vpn\"\nprovides = [\"vendor.vpn.peers\"]\n",
    );
    write_manifest(
        &root,
        "bad-extension",
        "id = \"vendor.bad\"\nkind = \"extension\"\ntitle = \"Bad\"\nversion = \"1.0.0\"\ntarget_class = \"network\"\ncategory = \"network\"\nprotocol = { min = { major = 1, minor = 0 }, max = { major = 1, minor = 1 } }\nexecutable = \"module\"\nservice_identity = \"vendor-bad\"\nprovides = [\"other.capability\"]\n",
    );
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut registry = Registry::new(ProtocolRange::CURRENT).expect("registry");
    registry.register_factory("raven-module-network", factory(log.clone()));
    registry.register_factory("raven-module-conflict", factory(log.clone()));
    registry.discover_dir(&root).expect("discover");
    assert_eq!(
        registry.module_state("raven-module-conflict"),
        Some(ModuleState::Incompatible)
    );
    let error = registry
        .activate("raven-module-conflict")
        .expect_err("conflict");
    assert_eq!(error.code, ErrorCode::Conflict);
    assert_eq!(
        registry.activate("raven-module-network").expect("owner"),
        ModuleState::Active
    );
    let catalog = registry.catalog();
    assert_eq!(catalog.extensions.len(), 1);
    assert_eq!(catalog.extensions[0].id, "vendor.vpn");
    assert!(
        registry
            .issues()
            .iter()
            .any(|issue| issue.message.contains("namespaced"))
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn incompatible_manifest_is_listed_without_launch_and_other_classes_work() {
    let root = scratch("incompatible");
    write_manifest(
        &root,
        "future",
        &class_toml(
            "raven-module-future",
            "future",
            "1.0.0",
            "{ min = { major = 2, minor = 0 }, max = { major = 2, minor = 0 } }",
            &[],
        ),
    );
    write_manifest(
        &root,
        "network",
        &class_toml(
            "raven-module-network",
            "network",
            "1.0.0",
            "{ min = { major = 1, minor = 0 }, max = { major = 1, minor = 1 } }",
            &[],
        ),
    );
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut registry = Registry::new(ProtocolRange::CURRENT).expect("registry");
    registry.register_factory("raven-module-future", factory(log.clone()));
    registry.register_factory("raven-module-network", factory(log.clone()));
    registry.discover_dir(&root).expect("discover");
    let future = registry
        .catalog()
        .modules
        .into_iter()
        .find(|module| module.id == "raven-module-future")
        .expect("listed");
    assert!(!future.compatible);
    assert_eq!(future.state, ModuleState::Incompatible);
    assert_eq!(
        registry
            .activate("raven-module-future")
            .expect_err("proto")
            .code,
        ErrorCode::Proto
    );
    assert!(log.lock().expect("log").is_empty());
    registry
        .activate("raven-module-network")
        .expect("other works");
    assert_eq!(
        log.lock().expect("log").as_slice(),
        &["raven-module-network".to_owned()]
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn disabled_manifest_is_listed_without_activation() {
    let root = scratch("disabled");
    write_manifest(
        &root,
        "packages",
        &format!(
            "{}disabled = true\n",
            class_toml(
                "raven-module-packages",
                "packages",
                "1.0.0",
                "{ min = { major = 1, minor = 0 }, max = { major = 1, minor = 1 } }",
                &[],
            )
        ),
    );
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut registry = Registry::new(ProtocolRange::CURRENT).expect("registry");
    registry.register_factory("raven-module-packages", factory(log.clone()));
    registry.discover_dir(&root).expect("discover");
    let packages = registry
        .catalog()
        .modules
        .into_iter()
        .find(|module| module.id == "raven-module-packages")
        .expect("listed");
    assert!(packages.disabled);
    assert!(packages.compatible);
    let error = registry
        .activate("raven-module-packages")
        .expect_err("disabled module must not activate");
    assert_eq!(error.code, ErrorCode::Unavailable);
    assert!(error.message.contains("disabled"));
    assert!(log.lock().expect("log").is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn crash_and_removal_invalidate_module_and_dependents() {
    let root = scratch("lifecycle");
    write_manifest(
        &root,
        "base",
        &class_toml(
            "raven-module-base",
            "base",
            "1.0.0",
            "{ min = { major = 1, minor = 0 }, max = { major = 1, minor = 1 } }",
            &[],
        ),
    );
    write_manifest(
        &root,
        "network",
        &class_toml(
            "raven-module-network",
            "network",
            "1.0.0",
            "{ min = { major = 1, minor = 0 }, max = { major = 1, minor = 1 } }",
            &["raven-module-base"],
        ),
    );
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut registry = Registry::new(ProtocolRange::CURRENT).expect("registry");
    registry.register_factory("raven-module-base", factory(log.clone()));
    registry.register_factory("raven-module-network", factory(log.clone()));
    registry.discover_dir(&root).expect("discover");
    registry.activate("raven-module-network").expect("activate");
    registry.crash("raven-module-base").expect("crash");
    assert_eq!(
        registry.module_state("raven-module-base"),
        Some(ModuleState::Failed)
    );
    registry.activate("raven-module-base").expect("reactivate");
    assert_eq!(
        registry.module_state("raven-module-base"),
        Some(ModuleState::Active)
    );

    std::fs::remove_dir_all(root.join("base")).expect("remove manifest");
    registry.refresh().expect("refresh");
    assert_eq!(registry.module_state("raven-module-base"), None);
    assert_eq!(
        registry.module_state("raven-module-network"),
        Some(ModuleState::Incompatible)
    );
    assert!(
        registry
            .events()
            .iter()
            .any(|event| event.id == "raven-module-base" && event.state == "removed")
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn failed_upgrade_keeps_previous_active_version() {
    let root = scratch("upgrade");
    write_manifest(
        &root,
        "network",
        &class_toml(
            "raven-module-network",
            "network",
            "1.0.0",
            "{ min = { major = 1, minor = 0 }, max = { major = 1, minor = 1 } }",
            &[],
        ),
    );
    let calls = Arc::new(Mutex::new(0usize));
    let factory: Box<dyn ModuleFactory> = {
        let calls = calls.clone();
        Box::new(move |manifest: &ModuleManifest| {
            let mut count = calls.lock().expect("calls");
            *count += 1;
            if *count > 1 {
                return Err(ProtocolError::new(
                    ErrorCode::Unavailable,
                    "upgrade create failed",
                ));
            }
            Ok(Box::new(TestModule {
                manifest: manifest.clone(),
            }) as Box<dyn SetupModule>)
        })
    };
    let mut registry = Registry::new(ProtocolRange::CURRENT).expect("registry");
    registry.register_factory("raven-module-network", factory);
    registry.discover_dir(&root).expect("discover");
    registry.activate("raven-module-network").expect("activate");
    write_manifest(
        &root,
        "network",
        &class_toml(
            "raven-module-network",
            "network",
            "2.0.0",
            "{ min = { major = 1, minor = 0 }, max = { major = 1, minor = 1 } }",
            &[],
        ),
    );
    registry.refresh().expect("refresh");
    assert_eq!(
        registry.module_state("raven-module-network"),
        Some(ModuleState::Active)
    );
    assert_eq!(
        registry
            .manifest("raven-module-network")
            .expect("manifest")
            .version,
        "1.0.0"
    );
    assert!(
        registry
            .issues()
            .iter()
            .any(|issue| issue.message.contains("upgrade rejected"))
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn dependency_cycles_are_rejected() {
    let root = scratch("cycle");
    write_manifest(
        &root,
        "a",
        &class_toml(
            "raven-module-a",
            "a",
            "1.0.0",
            "{ min = { major = 1, minor = 0 }, max = { major = 1, minor = 1 } }",
            &["raven-module-b"],
        ),
    );
    write_manifest(
        &root,
        "b",
        &class_toml(
            "raven-module-b",
            "b",
            "1.0.0",
            "{ min = { major = 1, minor = 0 }, max = { major = 1, minor = 1 } }",
            &["raven-module-a"],
        ),
    );
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut registry = Registry::new(ProtocolRange::CURRENT).expect("registry");
    registry.register_factory("raven-module-a", factory(log));
    registry.register_factory("raven-module-b", factory(Arc::new(Mutex::new(Vec::new()))));
    registry.discover_dir(&root).expect("discover");
    assert_eq!(
        registry.activate("raven-module-a").expect_err("cycle").code,
        ErrorCode::Conflict
    );
    let _ = std::fs::remove_dir_all(&root);
}
