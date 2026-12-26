// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Independent example VPN extension package built on the Raven Setup process protocol.
//!
//! Install layout (RPX package payload `usr/lib/raven/modules/vendor.vpn/`):
//! `module.toml` plus the `vpn-module` executable. The package is intentionally outside
//! `crates/raven-setup`; it owns `vpn` state/profile resources and attaches navigation under
//! `Network` without mutating target-class resources directly.

use std::collections::BTreeMap;

use raven_setup::catalog::{CapabilityDescriptor, CapabilityKind, ClassDescriptor};
use raven_setup::registry::{ModuleApplied, ModulePlan, SetupModule};
use raven_setup::sdk::view::{section_node, text_node};
use raven_setup::sdk::{DescriptorBuilder, ModuleManifest, PackagingMetadata, ViewBuilder};
use raven_setup::session::{
    InvokeResult, PlanStep, ProbeResult, StateCategory, ValidationResult, View,
};
use raven_setup::transaction::TransactionSemantics;
use raven_setup::wire::{ErrorCode, ProtocolError, ProtocolRange};
use serde_json::{Value, json};

/// Return the static manifest matching `module.toml`.
pub fn manifest() -> ModuleManifest {
    ModuleManifest {
        id: "vendor.vpn".to_owned(),
        kind: raven_setup::catalog::ModuleKind::Extension,
        title: "VPN".to_owned(),
        version: "1.0.0".to_owned(),
        disabled: false,
        class: None,
        own_class: Some("vpn".to_owned()),
        target_class: Some("network".to_owned()),
        target_category: None,
        category: "network".to_owned(),
        category_title: Some("Network".to_owned()),
        navigation_order: 60,
        mode: Some("vpn".to_owned()),
        protocol: ProtocolRange::new(
            raven_setup::wire::ProtocolVersion::new(1, 0),
            raven_setup::wire::ProtocolVersion::new(1, 1),
        ),
        executable: "vpn-module".to_owned(),
        service_identity: "raven-setup-vpn".to_owned(),
        service_args: Vec::new(),
        privileges: vec!["network.vpn".to_owned()],
        capabilities: vec![
            "vendor.vpn.status".to_owned(),
            "vendor.vpn.peers".to_owned(),
        ],
        dependencies: Vec::new(),
        provides: vec!["vendor.vpn.peers".to_owned()],
        resources: vec!["vpn.profile".to_owned()],
        packaging: Some(PackagingMetadata {
            package: Some("raven-module-vpn".to_owned()),
            license: Some("BSD-3-Clause".to_owned()),
            provenance: Some("examples/raven-module-vpn".to_owned()),
        }),
        pages: Vec::new(),
        capability_meta: Vec::new(),
    }
}

/// Example VPN extension module state.
pub struct VpnModule {
    peers: BTreeMap<String, String>,
}

impl VpnModule {
    /// Construct an empty extension instance.
    pub fn new() -> Self {
        Self {
            peers: BTreeMap::new(),
        }
    }

    fn descriptor_inner() -> Result<ClassDescriptor, ProtocolError> {
        let manifest = manifest();
        let status = CapabilityDescriptor {
            id: "vendor.vpn.status".to_owned(),
            kind: CapabilityKind::Query,
            summary: "Show VPN extension status".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            semantics: None,
            confirmed_commit: None,
        };
        let peers = CapabilityDescriptor {
            id: "vendor.vpn.peers".to_owned(),
            kind: CapabilityKind::Query,
            summary: "List VPN peers owned by the extension".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            semantics: None,
            confirmed_commit: None,
        };
        DescriptorBuilder::new(&manifest)?
            .state_model(vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ])?
            .page("peers", "Peers", 10)?
            .capability(status)?
            .capability(peers)
            .map(|builder| builder.build())
    }
}

impl Default for VpnModule {
    fn default() -> Self {
        Self::new()
    }
}

impl SetupModule for VpnModule {
    fn descriptor(&self) -> Result<ClassDescriptor, ProtocolError> {
        Self::descriptor_inner()
    }

    fn probe(&self) -> Result<ProbeResult, ProtocolError> {
        let persistent = json!({
            "profile": "default",
            "peers": self.peers,
        });
        Ok(ProbeResult {
            class: "vpn".to_owned(),
            revision: "vpn-rev-1".to_owned(),
            state_model: vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ],
            observed: persistent.clone(),
            running: persistent.clone(),
            persistent,
            differences: Vec::new(),
            updated_at: "@0".to_owned(),
        })
    }

    fn view(&self, _draft: &Value, page: &str) -> Result<View, ProtocolError> {
        if page != "peers" {
            return Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown VPN extension page `{page}`"),
            ));
        }
        let peers = text_node("vpn_peers", "Peers", json!(self.peers.len().to_string()))?;
        let section = section_node("vpn_section", "VPN", vec![peers])?;
        Ok(ViewBuilder::new("Network > VPN").push(section)?.build())
    }

    fn invoke(
        &mut self,
        _draft: &mut Value,
        capability: &str,
        _arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError> {
        match capability {
            "vendor.vpn.status" => Ok(InvokeResult::query(json!({
                "profile": "default",
                "peers": self.peers.len(),
            }))),
            "vendor.vpn.peers" => Ok(InvokeResult::query(json!({
                "peers": self.peers,
            }))),
            other => Err(ProtocolError::new(
                ErrorCode::Unsupported,
                format!("VPN extension capability `{other}` is not supported"),
            )),
        }
    }

    fn validate(&self, _draft: &Value) -> Result<ValidationResult, ProtocolError> {
        Ok(ValidationResult {
            valid: true,
            errors: Vec::new(),
            warnings: Vec::new(),
            draft_revision: "draft".to_owned(),
        })
    }

    fn plan(&self, _base: &ProbeResult, _draft: &Value) -> Result<ModulePlan, ProtocolError> {
        Ok(ModulePlan {
            diff: Vec::new(),
            steps: Vec::new(),
            targets: Vec::new(),
            warnings: Vec::new(),
            semantics: TransactionSemantics::Atomic,
            confirmation: None,
        })
    }

    fn prepare(&mut self, _draft: &Value, _steps: &[PlanStep]) -> Result<Value, ProtocolError> {
        Ok(Value::Null)
    }

    fn apply(
        &mut self,
        _draft: &Value,
        _steps: &[PlanStep],
        _prepared: &Value,
    ) -> Result<ModuleApplied, ProtocolError> {
        Ok(ModuleApplied {
            applied: true,
            message: None,
        })
    }

    fn compensate(&mut self, _prepared: &Value) -> Result<(), ProtocolError> {
        Ok(())
    }
}
