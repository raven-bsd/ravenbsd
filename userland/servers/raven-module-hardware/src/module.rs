// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Raven Setup Hardware class module: host CMDB inventory, asset metadata and snapshot history.

use serde_json::{Map, Value, json};

use raven_setup::catalog::{CapabilityDescriptor, CapabilityKind, ClassDescriptor};
use raven_setup::registry::{ModuleApplied, ModulePlan, SetupModule};
use raven_setup::sdk::DescriptorBuilder;
use raven_setup::session::{
    InvokeResult, PlanDiffEntry, PlanStep, ProbeResult, StateCategory, ValidationIssue,
    ValidationResult, View,
};
use raven_setup::transaction::TransactionSemantics;
use raven_setup::wire::{ErrorCode, ProtocolError};

use super::asset::{ASSET_FIELDS, AssetMetadata};
use super::collect::{LiveHardwareBackend, now_rfc3339};
use super::manifest::manifest;
use super::model::{CmdbDiff, CmdbHistory, CmdbInventory};
use super::store::CmdbStore;
use super::views::{self, CAP_ASSET, CAP_SNAPSHOT};

const CAP_INVENTORY: &str = "hardware.inventory";
const PAGE_OVERVIEW: &str = "overview";
const PAGE_COMPONENTS: &str = "components";
const PAGE_SOFTWARE: &str = "software";
const PAGE_RELATIONSHIPS: &str = "relationships";
const PAGE_CHANGES: &str = "changes";
const PAGE_ASSET: &str = "asset";

/// Observed CMDB inventory backend contract.
pub trait HardwareBackend: Send {
    /// Observe the current host CMDB inventory, optionally from a short-lived cache.
    fn inventory(&self) -> Result<CmdbInventory, ProtocolError>;
    /// Force a fresh observation and update the backend cache.
    fn fresh_inventory(&self) -> Result<CmdbInventory, ProtocolError> {
        self.inventory()
    }
    /// Drop any cached observation.
    fn invalidate_inventory(&self) {}
    /// Declared asset metadata and snapshot-history store.
    fn store(&self) -> &CmdbStore;
}

/// Hardware CMDB module implementation.
pub struct HardwareModule {
    backend: Box<dyn HardwareBackend>,
}

impl HardwareModule {
    /// Construct with an explicit backend.
    pub fn new(backend: impl HardwareBackend + 'static) -> Self {
        Self {
            backend: Box::new(backend),
        }
    }

    /// Construct the live module.
    #[must_use]
    pub fn live() -> Self {
        Self::new(LiveHardwareBackend::new())
    }

    fn descriptor_inner() -> Result<ClassDescriptor, ProtocolError> {
        let manifest = manifest();
        let inventory = CapabilityDescriptor {
            id: CAP_INVENTORY.to_owned(),
            kind: CapabilityKind::Query,
            summary: "Observe host configuration items, relationships and source status".to_owned(),
            schema: empty_schema(),
            semantics: None,
            confirmed_commit: None,
        };
        let asset = CapabilityDescriptor {
            id: CAP_ASSET.to_owned(),
            kind: CapabilityKind::Mutation,
            summary: "Stage declared CMDB asset metadata".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {
                    "asset_tag": {"type": "string", "maxLength": 64},
                    "owner": {"type": "string", "maxLength": 128},
                    "location": {"type": "string", "maxLength": 128},
                    "role": {"type": "string", "maxLength": 64},
                    "environment": {"type": "string", "maxLength": 128},
                    "support_until": {"type": "string", "maxLength": 10},
                    "notes": {"type": "string", "maxLength": 1024}
                },
                "additionalProperties": false
            }),
            semantics: Some(TransactionSemantics::Compensating),
            confirmed_commit: None,
        };
        let snapshot = CapabilityDescriptor {
            id: CAP_SNAPSHOT.to_owned(),
            kind: CapabilityKind::Mutation,
            summary: "Record the current inventory snapshot as the baseline".to_owned(),
            schema: empty_schema(),
            semantics: Some(TransactionSemantics::Compensating),
            confirmed_commit: None,
        };
        Ok(DescriptorBuilder::new(&manifest)?
            .state_model(vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ])?
            .page(PAGE_OVERVIEW, "Overview", 10)?
            .page(PAGE_COMPONENTS, "Components", 20)?
            .page(PAGE_SOFTWARE, "Software", 30)?
            .page(PAGE_RELATIONSHIPS, "Relationships", 40)?
            .page(PAGE_CHANGES, "Changes", 50)?
            .page(PAGE_ASSET, "Asset", 60)?
            .capability(inventory)?
            .capability(asset)?
            .capability(snapshot)?
            .build())
    }

    fn pending_for(
        &self,
        inventory: &CmdbInventory,
    ) -> Result<(CmdbHistory, CmdbDiff), ProtocolError> {
        let history = self.backend.store().read_history()?;
        let pending = CmdbDiff::between(history.baseline.as_ref(), &inventory.snapshot());
        Ok((history, pending))
    }
}

impl SetupModule for HardwareModule {
    fn descriptor(&self) -> Result<ClassDescriptor, ProtocolError> {
        Self::descriptor_inner()
    }

    fn probe(&self) -> Result<ProbeResult, ProtocolError> {
        let inventory = self.backend.inventory()?;
        let asset = self.backend.store().read_asset()?;
        let history = self.backend.store().read_history()?;
        let observed = inventory.to_value();
        let running = observed.clone();
        let persistent = asset.to_value();
        let revision = revision_for(&json!({
            "inventory": &inventory,
            "asset": &asset,
            "baseline": history
                .baseline
                .as_ref()
                .map(|baseline| baseline.recorded_at.as_str()),
            "entries": history.entries.len(),
        }));
        Ok(ProbeResult {
            class: "hardware".to_owned(),
            revision,
            state_model: vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ],
            observed,
            running,
            persistent,
            differences: Vec::new(),
            updated_at: inventory.generated_at,
        })
    }

    fn view(&self, draft: &Value, page: &str) -> Result<View, ProtocolError> {
        match page {
            PAGE_OVERVIEW => {
                let inventory = self.backend.inventory()?;
                let asset = self.backend.store().read_asset()?;
                let (history, pending) = self.pending_for(&inventory)?;
                views::overview(&inventory, &asset, &history, &pending)
            }
            PAGE_COMPONENTS => views::components(&self.backend.inventory()?),
            PAGE_SOFTWARE => views::software(&self.backend.inventory()?),
            PAGE_RELATIONSHIPS => views::relationships(&self.backend.inventory()?),
            PAGE_CHANGES => {
                let inventory = self.backend.inventory()?;
                let (history, pending) = self.pending_for(&inventory)?;
                views::changes(&history, &pending)
            }
            PAGE_ASSET => {
                let asset = self.backend.store().read_asset()?;
                views::asset(draft, &asset)
            }
            other => Err(views::unknown_page(other)),
        }
    }

    fn invoke(
        &mut self,
        draft: &mut Value,
        capability: &str,
        arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError> {
        match capability {
            CAP_INVENTORY => Ok(InvokeResult::query(
                self.backend.fresh_inventory()?.to_value(),
            )),
            CAP_ASSET => {
                let object = arguments.as_object().ok_or_else(|| {
                    ProtocolError::new(ErrorCode::Validation, "asset arguments must be an object")
                })?;
                for key in object.keys() {
                    if !ASSET_FIELDS.contains(&key.as_str()) {
                        return Err(ProtocolError::new(
                            ErrorCode::Validation,
                            format!("unknown asset field `{key}`"),
                        ));
                    }
                }
                let draft_object = draft_object_mut(draft);
                for (key, value) in object {
                    let text = value.as_str().ok_or_else(|| {
                        ProtocolError::new(
                            ErrorCode::Validation,
                            format!("asset field `{key}` must be text"),
                        )
                    })?;
                    draft_object.insert(key.clone(), json!(text));
                }
                Ok(InvokeResult::mutation("draft"))
            }
            CAP_SNAPSHOT => {
                draft_object_mut(draft).insert("snapshot_requested".to_owned(), json!(true));
                Ok(InvokeResult::mutation("draft"))
            }
            "hardware.configure" | "hardware.driver.set" => Err(ProtocolError::new(
                ErrorCode::Unsupported,
                "no verified live driver administration API exists",
            )),
            _ => Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown hardware capability `{capability}`"),
            )),
        }
    }

    fn validate(&self, draft: &Value) -> Result<ValidationResult, ProtocolError> {
        let mut errors = Vec::new();
        match AssetMetadata::from_draft(draft) {
            Ok(asset) => errors.extend(asset.validate_issues()),
            Err(error) => errors.push(ValidationIssue {
                path: None,
                code: Some("invalid_asset".to_owned()),
                message: error.message,
            }),
        }
        if let Some(requested) = draft.get("snapshot_requested")
            && !requested.is_boolean()
        {
            errors.push(ValidationIssue {
                path: Some("snapshot_requested".to_owned()),
                code: Some("invalid_type".to_owned()),
                message: "snapshot request must be boolean".to_owned(),
            });
        }
        Ok(ValidationResult {
            valid: errors.is_empty(),
            errors,
            warnings: Vec::new(),
            draft_revision: "draft".to_owned(),
        })
    }

    fn plan(&self, base: &ProbeResult, draft: &Value) -> Result<ModulePlan, ProtocolError> {
        let requested_snapshot = draft
            .get("snapshot_requested")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if requested_snapshot {
            let inventory = self.backend.inventory()?;
            let history = self.backend.store().read_history()?;
            let before = history
                .baseline
                .as_ref()
                .map(|baseline| json!(baseline.recorded_at))
                .unwrap_or(Value::Null);
            let after = json!(inventory.generated_at);
            return Ok(ModulePlan {
                diff: vec![PlanDiffEntry {
                    target: "cmdb.snapshot".to_owned(),
                    action: "record".to_owned(),
                    field: None,
                    before: Some(before.clone()),
                    after: Some(after.clone()),
                    sensitive: false,
                }],
                steps: vec![PlanStep {
                    step_id: "hardware.snapshot".to_owned(),
                    owner: "raven-module-hardware".to_owned(),
                    target: "cmdb.snapshot".to_owned(),
                    action: "record".to_owned(),
                    field: None,
                    before: Some(before),
                    after: Some(after),
                    sensitive: false,
                    semantics: TransactionSemantics::Compensating,
                    resources: vec!["file:/var/db/raven/cmdb-history.json".to_owned()],
                    depends_on: Vec::new(),
                }],
                targets: vec!["cmdb.snapshot".to_owned()],
                warnings: Vec::new(),
                semantics: TransactionSemantics::Compensating,
                confirmation: None,
            });
        }

        let after = AssetMetadata::from_draft(draft)?;
        let issues = after.validate_issues();
        if let Some(issue) = issues.first() {
            return Err(ProtocolError::new(
                ErrorCode::Validation,
                issue.message.clone(),
            ));
        }
        let before = AssetMetadata::from_draft(&base.persistent).unwrap_or_default();
        if before == after {
            return Ok(ModulePlan {
                diff: Vec::new(),
                steps: Vec::new(),
                targets: Vec::new(),
                warnings: Vec::new(),
                semantics: TransactionSemantics::Atomic,
                confirmation: None,
            });
        }
        let mut diff = Vec::new();
        for ((field, old), (_, new)) in asset_field_pairs(&before)
            .into_iter()
            .zip(asset_field_pairs(&after))
        {
            if old != new {
                diff.push(PlanDiffEntry {
                    target: format!("cmdb.asset.{field}"),
                    action: "set".to_owned(),
                    field: Some(field.to_owned()),
                    before: Some(json!(old)),
                    after: Some(json!(new)),
                    sensitive: false,
                });
            }
        }
        Ok(ModulePlan {
            diff,
            steps: vec![PlanStep {
                step_id: "hardware.asset".to_owned(),
                owner: "raven-module-hardware".to_owned(),
                target: "cmdb.asset".to_owned(),
                action: "write".to_owned(),
                field: None,
                before: Some(before.to_value()),
                after: Some(after.to_value()),
                sensitive: false,
                semantics: TransactionSemantics::Compensating,
                resources: vec!["file:/etc/raven/cmdb.toml".to_owned()],
                depends_on: Vec::new(),
            }],
            targets: vec!["cmdb.asset".to_owned()],
            warnings: Vec::new(),
            semantics: TransactionSemantics::Compensating,
            confirmation: None,
        })
    }

    fn prepare(&mut self, _draft: &Value, _steps: &[PlanStep]) -> Result<Value, ProtocolError> {
        self.backend.store().snapshot_files()
    }

    fn apply(
        &mut self,
        draft: &Value,
        steps: &[PlanStep],
        _prepared: &Value,
    ) -> Result<ModuleApplied, ProtocolError> {
        let asset_step = steps.iter().any(|step| step.step_id == "hardware.asset");
        let snapshot_step = steps.iter().any(|step| step.step_id == "hardware.snapshot");
        let snapshot_requested = draft
            .get("snapshot_requested")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        if asset_step {
            let asset = AssetMetadata::from_draft(draft)?;
            let issues = asset.validate_issues();
            if let Some(issue) = issues.first() {
                return Err(ProtocolError::new(
                    ErrorCode::Validation,
                    issue.message.clone(),
                ));
            }
            self.backend.store().write_asset(&asset)?;
            let saved = self.backend.store().read_asset()?;
            if saved != asset {
                return Err(ProtocolError::new(
                    ErrorCode::Apply,
                    "CMDB asset metadata verification failed after apply",
                ));
            }
        }

        if snapshot_step || snapshot_requested {
            let inventory = self.backend.fresh_inventory()?;
            let recorded_at = now_rfc3339();
            let (_, history) = self
                .backend
                .store()
                .record_snapshot(&inventory, &recorded_at)?;
            if history.baseline.is_none() {
                return Err(ProtocolError::new(
                    ErrorCode::Apply,
                    "CMDB snapshot verification failed after apply",
                ));
            }
        }

        Ok(ModuleApplied {
            applied: true,
            message: None,
        })
    }

    fn compensate(&mut self, prepared: &Value) -> Result<(), ProtocolError> {
        self.backend.store().restore_files(prepared)
    }
}

fn empty_schema() -> Value {
    json!({
        "type": "object",
        "properties": {},
        "additionalProperties": false
    })
}

fn draft_object_mut(draft: &mut Value) -> &mut Map<String, Value> {
    if !draft.is_object() {
        *draft = json!({});
    }
    draft
        .as_object_mut()
        .expect("draft was normalized to an object")
}

fn asset_field_pairs(asset: &AssetMetadata) -> [(&'static str, &str); 7] {
    [
        ("asset_tag", &asset.asset_tag),
        ("owner", &asset.owner),
        ("location", &asset.location),
        ("role", &asset.role),
        ("environment", &asset.environment),
        ("support_until", &asset.support_until),
        ("notes", &asset.notes),
    ]
}

fn revision_for(value: &Value) -> String {
    let text = serde_json::to_string(value).unwrap_or_default();
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("rev-{hash:016x}")
}

#[cfg(test)]
#[path = "module_ut.rs"]
mod tests;
