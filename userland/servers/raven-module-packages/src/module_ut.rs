// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::json;

use super::{
    GenerationInfo, LivePackagesBackend, ModuleProjection, PackageApplyInfo, PackageInfo,
    PackagePlanInfo, PackageRequest, PackagesBackend, PackagesModule, PackagesState,
    RepositoryInfo,
};
use raven_setup::registry::SetupModule;
use raven_setup::transaction::TransactionSemantics;
use raven_setup::wire::ErrorCode;

struct Inner {
    generation: u64,
    accepted: u64,
    packages: Vec<PackageInfo>,
    repositories: Vec<RepositoryInfo>,
    modules: Vec<ModuleProjection>,
    plan_counter: u64,
    planned_generation: Option<u64>,
    fail_apply: bool,
    sessions: Vec<String>,
    preserved_config: Vec<String>,
}

#[derive(Clone)]
struct MemoryBackend {
    inner: Arc<Mutex<Inner>>,
}

impl MemoryBackend {
    fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                generation: 3,
                accepted: 3,
                packages: vec![
                    PackageInfo {
                        name: "libc-raven".to_owned(),
                        version: "1.0".to_owned(),
                        arch: "x86_64".to_owned(),
                        installed: true,
                        lifecycle: "installed".to_owned(),
                        trust: "trusted".to_owned(),
                        generation: Some(3),
                        module_id: None,
                    },
                    PackageInfo {
                        name: "raven-module-vpn".to_owned(),
                        version: "1.0.0".to_owned(),
                        arch: "noarch".to_owned(),
                        installed: false,
                        lifecycle: "available".to_owned(),
                        trust: "signed".to_owned(),
                        generation: None,
                        module_id: Some("raven-module-vpn".to_owned()),
                    },
                    PackageInfo {
                        name: "sketchy-tool".to_owned(),
                        version: "0.1".to_owned(),
                        arch: "noarch".to_owned(),
                        installed: false,
                        lifecycle: "available".to_owned(),
                        trust: "untrusted".to_owned(),
                        generation: None,
                        module_id: None,
                    },
                ],
                repositories: vec![
                    RepositoryInfo {
                        name: "base".to_owned(),
                        url: "rpx://base".to_owned(),
                        enabled: true,
                        trust: "trusted".to_owned(),
                        priority: 10,
                    },
                    RepositoryInfo {
                        name: "community".to_owned(),
                        url: "rpx://community".to_owned(),
                        enabled: true,
                        trust: "signed".to_owned(),
                        priority: 20,
                    },
                ],
                modules: Vec::new(),
                plan_counter: 0,
                planned_generation: None,
                fail_apply: false,
                sessions: Vec::new(),
                preserved_config: Vec::new(),
            })),
        }
    }

    fn snapshot_state(inner: &Inner) -> PackagesState {
        PackagesState {
            available: true,
            source: "rpx-helper".to_owned(),
            detail: None,
            packages: inner.packages.clone(),
            repositories: inner.repositories.clone(),
            generation: GenerationInfo {
                current: Some(inner.generation),
                accepted: Some(inner.accepted),
                available: (1..=inner.generation).collect(),
            },
            modules: inner.modules.clone(),
        }
    }
}

impl PackagesBackend for MemoryBackend {
    fn inspect(&self) -> Result<PackagesState, raven_setup::wire::ProtocolError> {
        Ok(Self::snapshot_state(&self.inner.lock().expect("inner")))
    }

    fn plan(
        &self,
        request: &PackageRequest,
    ) -> Result<PackagePlanInfo, raven_setup::wire::ProtocolError> {
        let mut inner = self.inner.lock().expect("inner");
        if matches!(request.operation.as_str(), "install" | "upgrade") {
            let Some(package) = &request.package else {
                return Err(raven_setup::wire::ProtocolError::new(
                    ErrorCode::Validation,
                    "package is required",
                ));
            };
            let record = inner
                .packages
                .iter()
                .find(|candidate| candidate.name == *package)
                .ok_or_else(|| {
                    raven_setup::wire::ProtocolError::new(ErrorCode::Validation, "unknown package")
                })?;
            if matches!(record.trust.as_str(), "untrusted" | "revoked") {
                return Err(raven_setup::wire::ProtocolError::new(
                    ErrorCode::Denied,
                    "package trust policy rejects installation",
                ));
            }
        }
        if request.operation == "remove" {
            let Some(package) = &request.package else {
                return Err(raven_setup::wire::ProtocolError::new(
                    ErrorCode::Validation,
                    "package is required",
                ));
            };
            if !inner
                .packages
                .iter()
                .any(|candidate| candidate.name == *package && candidate.installed)
            {
                return Err(raven_setup::wire::ProtocolError::new(
                    ErrorCode::Validation,
                    "package is not installed",
                ));
            }
        }
        if request.operation == "rollback" {
            let Some(generation) = request.generation else {
                return Err(raven_setup::wire::ProtocolError::new(
                    ErrorCode::Validation,
                    "generation is required",
                ));
            };
            if generation > inner.generation {
                return Err(raven_setup::wire::ProtocolError::new(
                    ErrorCode::Validation,
                    "unknown generation",
                ));
            }
        }
        inner.plan_counter += 1;
        let checkpoint = format!("rpx-checkpoint-{}-{}", inner.generation, inner.plan_counter);
        inner.planned_generation = Some(inner.generation);
        let refresh = matches!(request.operation.as_str(), "install" | "remove" | "upgrade")
            && request
                .package
                .as_deref()
                .is_some_and(|name| name.starts_with("raven-module-"));
        Ok(PackagePlanInfo {
            generation_before: inner.generation,
            checkpoint,
            changes: vec![format!(
                "{} {}",
                request.operation,
                request.package.as_deref().unwrap_or("generation")
            )],
            module_projection_refresh: refresh,
        })
    }

    fn apply(
        &mut self,
        request: &PackageRequest,
        expected_generation: u64,
        checkpoint: &str,
    ) -> Result<PackageApplyInfo, raven_setup::wire::ProtocolError> {
        let mut inner = self.inner.lock().expect("inner");
        if inner.fail_apply {
            return Err(raven_setup::wire::ProtocolError::new(
                ErrorCode::Apply,
                "simulated RPX apply failure",
            ));
        }
        if inner.generation != expected_generation
            || inner.planned_generation != Some(expected_generation)
        {
            return Err(raven_setup::wire::ProtocolError::new(
                ErrorCode::Conflict,
                "RPX generation/checkpoint changed since plan",
            ));
        }
        if !checkpoint.starts_with(&format!("rpx-checkpoint-{expected_generation}-")) {
            return Err(raven_setup::wire::ProtocolError::new(
                ErrorCode::Conflict,
                "stale RPX checkpoint",
            ));
        }
        match request.operation.as_str() {
            "install" | "upgrade" => {
                let package = request.package.clone().expect("validated package");
                let next_generation = inner.generation + 1;
                if let Some(record) = inner
                    .packages
                    .iter_mut()
                    .find(|candidate| candidate.name == package)
                {
                    record.installed = true;
                    record.lifecycle = "installed".to_owned();
                    record.generation = Some(next_generation);
                }
            }
            "remove" => {
                let package = request.package.clone().expect("validated package");
                if let Some(record) = inner
                    .packages
                    .iter_mut()
                    .find(|candidate| candidate.name == package)
                {
                    record.installed = false;
                    record.lifecycle = "removed".to_owned();
                    record.generation = None;
                }
                if package.starts_with("raven-module-") {
                    inner.modules.retain(|module| module.module_id != package);
                    inner.sessions.clear();
                    if !request.purge_config {
                        inner.preserved_config.push(package);
                    }
                }
            }
            "rollback" => {
                inner.accepted = request.generation.expect("validated generation");
            }
            "repo_add" => {
                let repository = request.repository.clone().expect("validated repository");
                inner.repositories.push(RepositoryInfo {
                    name: repository.name,
                    url: repository.url,
                    enabled: true,
                    trust: repository.trust,
                    priority: 50,
                });
            }
            "repo_remove" => {
                let name = request.repository_name.clone().expect("validated name");
                inner
                    .repositories
                    .retain(|repository| repository.name != name);
            }
            "refresh" => {
                inner.repositories.iter_mut().for_each(|repository| {
                    repository.priority = repository.priority.max(1);
                });
            }
            other => {
                return Err(raven_setup::wire::ProtocolError::new(
                    ErrorCode::Unsupported,
                    format!("unknown operation {other}"),
                ));
            }
        }
        inner.generation += 1;
        inner.accepted = inner.generation;
        if matches!(request.operation.as_str(), "install" | "upgrade")
            && request
                .package
                .as_deref()
                .is_some_and(|name| name.starts_with("raven-module-"))
        {
            let package = request.package.clone().expect("package");
            let version = inner
                .packages
                .iter()
                .find(|candidate| candidate.name == package)
                .map(|candidate| candidate.version.clone())
                .unwrap_or_default();
            let generation = inner.generation;
            inner.modules.retain(|module| module.module_id != package);
            inner.modules.push(ModuleProjection {
                module_id: package.clone(),
                class: Some("vpn".to_owned()),
                version,
                generation,
                manifest_path: format!("/rpx/objects/{package}/module.toml"),
            });
        }
        inner.planned_generation = None;
        Ok(PackageApplyInfo {
            generation_after: inner.generation,
            projection_refreshed: true,
            message: Some("RPX generation accepted and projection refreshed".to_owned()),
        })
    }

    fn snapshot(&self) -> Result<serde_json::Value, raven_setup::wire::ProtocolError> {
        let inner = self.inner.lock().expect("inner");
        Ok(json!({
            "generation": inner.generation,
            "packages": inner.packages,
            "repositories": inner.repositories,
            "modules": inner.modules,
        }))
    }

    fn restore(
        &mut self,
        snapshot: &serde_json::Value,
    ) -> Result<(), raven_setup::wire::ProtocolError> {
        let mut inner = self.inner.lock().expect("inner");
        inner.generation = snapshot["generation"].as_u64().unwrap_or(0);
        inner.accepted = inner.generation;
        inner.packages = serde_json::from_value(snapshot["packages"].clone()).map_err(|error| {
            raven_setup::wire::ProtocolError::new(ErrorCode::Rollback, error.to_string())
        })?;
        inner.repositories =
            serde_json::from_value(snapshot["repositories"].clone()).map_err(|error| {
                raven_setup::wire::ProtocolError::new(ErrorCode::Rollback, error.to_string())
            })?;
        inner.modules = serde_json::from_value(snapshot["modules"].clone()).map_err(|error| {
            raven_setup::wire::ProtocolError::new(ErrorCode::Rollback, error.to_string())
        })?;
        Ok(())
    }
}

#[test]
fn maps_packages_repositories_generation_and_filters_trust_and_lifecycle() {
    let backend = MemoryBackend::new();
    let mut module = PackagesModule::new(backend.clone());
    let descriptor = module.descriptor().expect("descriptor");
    assert_eq!(descriptor.id, "packages");
    assert_eq!(descriptor.pages.len(), 2);
    let probe = module.probe().expect("probe");
    assert_eq!(probe.persistent["available"], true);
    assert_eq!(probe.persistent["packages"][0]["name"], "libc-raven");
    assert_eq!(probe.persistent["repositories"][0]["name"], "base");
    assert_eq!(probe.persistent["generation"]["current"], 3);
    let mut draft = probe.persistent.clone();
    let all = module
        .invoke(&mut draft, "packages.inspect", &json!({}))
        .expect("inspect");
    assert_eq!(
        all.result.expect("result")["packages"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    let trusted = module
        .invoke(&mut draft, "packages.inspect", &json!({"trust": "trusted"}))
        .expect("trusted");
    let trusted = trusted.result.expect("result");
    assert_eq!(trusted["packages"].as_array().unwrap().len(), 1);
    assert_eq!(trusted["repositories"].as_array().unwrap().len(), 1);
    let available = module
        .invoke(
            &mut draft,
            "packages.inspect",
            &json!({"lifecycle": "available"}),
        )
        .expect("available");
    assert_eq!(
        available.result.expect("result")["packages"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let error = module
        .invoke(&mut draft, "packages.inspect", &json!({"bogus": 1}))
        .expect_err("bad filter");
    assert_eq!(error.code, ErrorCode::Validation);
    let view = module.view(&probe.persistent, "packages").expect("view");
    assert!(
        view.nodes[0]
            .children
            .iter()
            .any(|node| node.id == "package_0")
    );
    let repos = module
        .view(&probe.persistent, "repositories")
        .expect("view");
    assert!(
        repos.nodes[0]
            .children
            .iter()
            .any(|node| node.id == "repository_0")
    );
}

#[test]
fn invalid_requests_and_untrusted_packages_are_rejected() {
    let mut module = PackagesModule::new(MemoryBackend::new());
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    for arguments in [
        json!({}),
        json!({"operation": "install"}),
        json!({"operation": "rollback"}),
        json!({"operation": "repo_add"}),
        json!({"operation": "repo_remove"}),
        json!({"operation": "install", "package": "libc-raven", "extra": true}),
        json!({"operation": "frobnicate"}),
    ] {
        let error = module
            .invoke(&mut draft, "packages.action", &arguments)
            .expect_err("invalid request");
        assert_eq!(error.code, ErrorCode::Validation);
    }
    let error = module
        .invoke(
            &mut draft,
            "packages.action",
            &json!({"operation": "install", "package": "sketchy-tool"}),
        )
        .expect_err("untrusted denied");
    assert_eq!(error.code, ErrorCode::Denied);
    let error = module
        .invoke(
            &mut draft,
            "packages.action",
            &json!({"operation": "remove", "package": "not-installed"}),
        )
        .expect_err("unknown installed package");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = module
        .invoke(
            &mut draft,
            "packages.action",
            &json!({"operation": "install", "package": "missing"}),
        )
        .expect_err("unknown package");
    assert_eq!(error.code, ErrorCode::Validation);
}

#[test]
fn install_remove_module_projection_checkpoint_conflict_and_native_failure() {
    let backend = MemoryBackend::new();
    let mut module = PackagesModule::new(backend.clone());
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(
            &mut draft,
            "packages.action",
            &json!({"operation": "install", "package": "raven-module-vpn"}),
        )
        .expect("stage install");
    let plan = module.plan(&base, &draft).expect("plan");
    assert_eq!(plan.semantics, TransactionSemantics::Compensating);
    assert!(
        plan.diff[0].after.as_ref().unwrap()["checkpoint"]
            .as_str()
            .unwrap()
            .starts_with("rpx-checkpoint-3-")
    );
    assert!(plan.warnings.iter().any(|w| w.contains("projection")));
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module
        .apply(&draft, &plan.steps, &prepared)
        .expect("apply install");
    let after = module.probe().expect("after");
    assert_eq!(after.persistent["generation"]["current"], 4);
    assert_eq!(
        after.persistent["modules"][0]["module_id"],
        "raven-module-vpn"
    );
    assert_eq!(after.persistent["modules"][0]["generation"], 4);
    module.compensate(&prepared).expect("compensate");
    let restored = module.probe().expect("restored");
    assert_eq!(restored.persistent["generation"]["current"], 3);
    assert!(
        restored.persistent["modules"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Re-apply and then remove the module package with an active session.
    let mut draft = restored.persistent.clone();
    module
        .invoke(
            &mut draft,
            "packages.action",
            &json!({"operation": "install", "package": "raven-module-vpn"}),
        )
        .expect("stage install again");
    let plan = module.plan(&restored, &draft).expect("plan");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module
        .apply(&draft, &plan.steps, &prepared)
        .expect("apply install");
    let installed = module.probe().expect("installed");
    backend
        .inner
        .lock()
        .expect("inner")
        .sessions
        .push("s-1".to_owned());
    let mut draft = installed.persistent.clone();
    module
        .invoke(
            &mut draft,
            "packages.action",
            &json!({"operation": "remove", "package": "raven-module-vpn"}),
        )
        .expect("stage remove");
    let plan = module.plan(&installed, &draft).expect("plan");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module
        .apply(&draft, &plan.steps, &prepared)
        .expect("apply remove");
    let removed = module.probe().expect("removed");
    assert!(removed.persistent["modules"].as_array().unwrap().is_empty());
    {
        let inner = backend.inner.lock().expect("inner");
        assert!(inner.sessions.is_empty());
        assert!(
            inner
                .preserved_config
                .contains(&"raven-module-vpn".to_owned())
        );
    }

    // Generation conflict after prepare.
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(
            &mut draft,
            "packages.action",
            &json!({"operation": "install", "package": "raven-module-vpn"}),
        )
        .expect("stage install");
    let plan = module.plan(&base, &draft).expect("plan");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    backend.inner.lock().expect("inner").generation += 1;
    let error = module
        .apply(&draft, &plan.steps, &prepared)
        .expect_err("checkpoint conflict");
    assert_eq!(error.code, ErrorCode::Conflict);

    let conflict_generation = base.persistent["generation"]["current"].as_u64().unwrap();
    backend.inner.lock().expect("inner").generation = conflict_generation;
    backend.inner.lock().expect("inner").fail_apply = true;
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    let error = module
        .apply(&draft, &plan.steps, &prepared)
        .expect_err("native failure");
    assert_eq!(error.code, ErrorCode::Apply);
}

#[test]
fn live_backend_fails_closed_when_rpx_is_absent() {
    let root = std::env::temp_dir().join(format!("raven-module-packages-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("root");
    let backend = LivePackagesBackend::at(vec![root.join("missing-rpx")], root.join("helper.sock"));
    let state = backend.inspect().expect("inspect");
    assert!(!state.available);
    assert!(state.detail.as_deref().unwrap().contains("absent"));
    let mut module = PackagesModule::new(backend);
    let probe = module.probe().expect("probe");
    assert_eq!(probe.persistent["available"], false);
    let view = module.view(&probe.persistent, "packages").expect("view");
    assert!(
        view.nodes[0].children[0]
            .value
            .as_ref()
            .unwrap()
            .as_str()
            .unwrap()
            .contains("unavailable")
    );
    let error = module
        .invoke(
            &mut probe.persistent.clone(),
            "packages.action",
            &json!({"operation": "refresh"}),
        )
        .expect_err("RPX absent");
    assert_eq!(error.code, ErrorCode::Unsupported);
    let error = module
        .plan(&probe, &json!({"action": {"operation": "refresh"}}))
        .expect_err("plan");
    assert_eq!(error.code, ErrorCode::Unsupported);
    let _ = std::fs::remove_dir_all(&root);
    let _ = PathBuf::new();
}
