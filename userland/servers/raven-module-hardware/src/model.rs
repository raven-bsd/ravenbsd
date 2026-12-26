// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Configuration item, relationship, snapshot and change-history model for the host CMDB.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Current CMDB history schema version.
pub const HISTORY_VERSION: u32 = 1;
/// Maximum number of retained change entries in the history file.
pub const MAX_HISTORY_ENTRIES: usize = 20;

/// One observed attribute together with the source that produced it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiAttribute {
    /// Displayable observed value.
    pub value: String,
    /// Source interface or file that produced the value.
    pub source: String,
}

/// One configuration item in the host CMDB.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ci {
    /// Stable configuration item identifier.
    pub id: String,
    /// Machine-readable CI class (`board`, `pci_device`, `driver`, ...).
    pub class: String,
    /// Human-readable CI name.
    pub name: String,
    /// Observed attributes keyed by display label.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, CiAttribute>,
    /// Expected attributes that could not be observed, mapped to the reason.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub unavailable: BTreeMap<String, String>,
    /// Primary source summary for this CI.
    pub source: String,
    /// Observation timestamp (RFC 3339 UTC).
    pub observed_at: String,
}

impl Ci {
    /// Construct a CI without attributes.
    #[must_use]
    pub fn new(
        id: impl Into<String>,
        class: impl Into<String>,
        name: impl Into<String>,
        source: impl Into<String>,
        observed_at: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            class: class.into(),
            name: name.into(),
            attributes: BTreeMap::new(),
            unavailable: BTreeMap::new(),
            source: source.into(),
            observed_at: observed_at.into(),
        }
    }

    /// Attach one observed attribute.
    #[must_use]
    pub fn with(
        mut self,
        label: impl Into<String>,
        value: impl Into<String>,
        source: impl Into<String>,
    ) -> Self {
        self.attributes.insert(
            label.into(),
            CiAttribute {
                value: value.into(),
                source: source.into(),
            },
        );
        self
    }

    /// Attach a reason for an expected attribute that is not available.
    #[must_use]
    pub fn missing(mut self, label: impl Into<String>, reason: impl Into<String>) -> Self {
        self.unavailable.insert(label.into(), reason.into());
        self
    }

    /// Observed value for `label`, if present.
    #[must_use]
    pub fn attr(&self, label: &str) -> Option<&str> {
        self.attributes.get(label).map(|value| value.value.as_str())
    }

    /// Observed value and its source for `label`.
    #[must_use]
    pub fn attr_with_source(&self, label: &str) -> Option<(&str, &str)> {
        self.attributes
            .get(label)
            .map(|value| (value.value.as_str(), value.source.as_str()))
    }

    /// Display value for an attribute, including an unavailable reason when absent.
    #[must_use]
    pub fn display_value(&self, label: &str) -> String {
        if let Some(value) = self.attr(label) {
            return value.to_owned();
        }
        if let Some(reason) = self.unavailable.get(label) {
            return format!("unavailable — {reason}");
        }
        "unavailable".to_owned()
    }
}

/// One relationship between two configuration items.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CmdbRelationship {
    /// Source configuration item id.
    pub from: String,
    /// Relationship kind (`contains`, `binds_to`, ...).
    pub kind: String,
    /// Target configuration item id.
    pub to: String,
    /// Source that established the relationship.
    pub source: String,
}

/// Availability of one discovery source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceStatus {
    /// Source label.
    pub source: String,
    /// `available`, `partial` or `unavailable`.
    pub status: String,
    /// Human-readable detail or reason.
    pub detail: String,
}

/// Complete observed host CMDB inventory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CmdbInventory {
    /// Observation timestamp (RFC 3339 UTC).
    pub generated_at: String,
    /// All observed configuration items.
    pub cis: Vec<Ci>,
    /// All observed relationships.
    pub relationships: Vec<CmdbRelationship>,
    /// Per-source availability notes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<SourceStatus>,
}

impl CmdbInventory {
    /// Start an empty inventory at `observed_at`.
    #[must_use]
    pub fn new(observed_at: impl Into<String>) -> Self {
        Self {
            generated_at: observed_at.into(),
            cis: Vec::new(),
            relationships: Vec::new(),
            sources: Vec::new(),
        }
    }

    /// Add one configuration item.
    pub fn add_ci(&mut self, ci: Ci) {
        self.cis.push(ci);
    }

    /// Add one relationship.
    pub fn relate(
        &mut self,
        from: impl Into<String>,
        kind: impl Into<String>,
        to: impl Into<String>,
        source: impl Into<String>,
    ) {
        self.relationships.push(CmdbRelationship {
            from: from.into(),
            kind: kind.into(),
            to: to.into(),
            source: source.into(),
        });
    }

    /// Add one discovery-source status note.
    pub fn add_source(
        &mut self,
        source: impl Into<String>,
        status: impl Into<String>,
        detail: impl Into<String>,
    ) {
        self.sources.push(SourceStatus {
            source: source.into(),
            status: status.into(),
            detail: detail.into(),
        });
    }

    /// Sort and de-duplicate items for deterministic rendering and diffs.
    #[must_use]
    pub fn finish(mut self) -> Self {
        self.cis.sort_by(|left, right| {
            class_rank(&left.class)
                .cmp(&class_rank(&right.class))
                .then_with(|| left.class.cmp(&right.class))
                .then_with(|| {
                    left.name
                        .to_ascii_lowercase()
                        .cmp(&right.name.to_ascii_lowercase())
                })
                .then_with(|| left.id.cmp(&right.id))
        });
        self.relationships.sort();
        self.relationships.dedup();
        self.sources
            .sort_by(|left, right| left.source.cmp(&right.source));
        self
    }

    /// Find one CI by id.
    #[must_use]
    pub fn ci(&self, id: &str) -> Option<&Ci> {
        self.cis.iter().find(|ci| ci.id == id)
    }

    /// Return CIs of one class.
    pub fn cis_of_class<'a>(&'a self, class: &'a str) -> impl Iterator<Item = &'a Ci> + 'a {
        self.cis.iter().filter(move |ci| ci.class == class)
    }

    /// Serialize the inventory to a JSON value.
    #[must_use]
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({"cis": [], "relationships": []}))
    }

    /// Convert the inventory to a snapshot for history storage.
    #[must_use]
    pub fn snapshot(&self) -> CmdbSnapshot {
        CmdbSnapshot {
            recorded_at: self.generated_at.clone(),
            cis: self.cis.clone(),
            relationships: self.relationships.clone(),
        }
    }
}

/// One recorded inventory baseline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CmdbSnapshot {
    /// Recording timestamp (RFC 3339 UTC).
    pub recorded_at: String,
    /// Configuration items at recording time.
    #[serde(default)]
    pub cis: Vec<Ci>,
    /// Relationships at recording time.
    #[serde(default)]
    pub relationships: Vec<CmdbRelationship>,
}

impl CmdbSnapshot {
    /// Normalize deterministic ordering.
    #[must_use]
    pub fn finish(mut self) -> Self {
        self.cis.sort_by(|left, right| {
            class_rank(&left.class)
                .cmp(&class_rank(&right.class))
                .then_with(|| left.class.cmp(&right.class))
                .then_with(|| {
                    left.name
                        .to_ascii_lowercase()
                        .cmp(&right.name.to_ascii_lowercase())
                })
                .then_with(|| left.id.cmp(&right.id))
        });
        self.relationships.sort();
        self.relationships.dedup();
        self
    }
}

/// One change between consecutive recorded snapshots.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CmdbChange {
    /// A newly appeared CI.
    Added {
        /// CI id.
        id: String,
        /// CI class.
        class: String,
        /// CI name.
        name: String,
    },
    /// A CI that disappeared.
    Removed {
        /// CI id.
        id: String,
        /// CI class.
        class: String,
        /// CI name.
        name: String,
    },
    /// One changed CI attribute or name/class.
    Changed {
        /// CI id.
        id: String,
        /// CI class.
        class: String,
        /// CI name.
        name: String,
        /// Changed field label.
        field: String,
        /// Value before the change.
        before: Option<String>,
        /// Value after the change.
        after: Option<String>,
    },
    /// A newly appeared relationship.
    RelationshipAdded {
        /// Source CI id.
        from: String,
        /// Relationship kind.
        relation: String,
        /// Target CI id.
        to: String,
    },
    /// A relationship that disappeared.
    RelationshipRemoved {
        /// Source CI id.
        from: String,
        /// Relationship kind.
        relation: String,
        /// Target CI id.
        to: String,
    },
}

impl CmdbChange {
    /// Short kind label for tables.
    #[must_use]
    pub fn kind_label(&self) -> &'static str {
        match self {
            Self::Added { .. } => "Added",
            Self::Removed { .. } => "Removed",
            Self::Changed { .. } => "Changed",
            Self::RelationshipAdded { .. } => "Relationship added",
            Self::RelationshipRemoved { .. } => "Relationship removed",
        }
    }

    /// Configuration item or relationship description.
    #[must_use]
    pub fn item_label(&self) -> String {
        match self {
            Self::Added { id, class, name }
            | Self::Removed { id, class, name }
            | Self::Changed {
                id, class, name, ..
            } => format!("{class} · {name} ({id})"),
            Self::RelationshipAdded { from, relation, to }
            | Self::RelationshipRemoved { from, relation, to } => {
                format!("{from} {} {to}", relation.replace('_', " "))
            }
        }
    }

    /// Changed field label, empty for add/remove/relationship entries.
    #[must_use]
    pub fn field_label(&self) -> String {
        match self {
            Self::Changed { field, .. } => field.clone(),
            _ => String::new(),
        }
    }

    /// Previous value, empty when not applicable.
    #[must_use]
    pub fn before_label(&self) -> String {
        match self {
            Self::Changed { before, .. } => before.clone().unwrap_or_else(|| "none".to_owned()),
            _ => String::new(),
        }
    }

    /// New value, empty when not applicable.
    #[must_use]
    pub fn after_label(&self) -> String {
        match self {
            Self::Changed { after, .. } => after.clone().unwrap_or_else(|| "none".to_owned()),
            Self::Added { .. } => "present".to_owned(),
            Self::Removed { .. } => "absent".to_owned(),
            Self::RelationshipAdded { .. } => "present".to_owned(),
            Self::RelationshipRemoved { .. } => "absent".to_owned(),
        }
    }

    /// One-line summary for history lists.
    #[must_use]
    pub fn summary(&self) -> String {
        match self {
            Self::Added { class, name, .. } => format!("+ {class} {name}"),
            Self::Removed { class, name, .. } => format!("- {class} {name}"),
            Self::Changed {
                class,
                name,
                field,
                before,
                after,
                ..
            } => format!(
                "~ {class} {name}: {field} {} → {}",
                before.as_deref().unwrap_or("none"),
                after.as_deref().unwrap_or("none")
            ),
            Self::RelationshipAdded { from, relation, to } => {
                format!("+ {}: {from} → {to}", relation.replace('_', " "))
            }
            Self::RelationshipRemoved { from, relation, to } => {
                format!("- {}: {from} → {to}", relation.replace('_', " "))
            }
        }
    }
}

/// Difference between two inventory snapshots.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CmdbDiff {
    /// Ordered changes.
    pub changes: Vec<CmdbChange>,
}

impl CmdbDiff {
    /// Compare `current` against an optional previous baseline.
    #[must_use]
    pub fn between(previous: Option<&CmdbSnapshot>, current: &CmdbSnapshot) -> Self {
        let Some(previous) = previous else {
            return Self::default();
        };
        let mut changes = Vec::new();
        let previous_cis: BTreeMap<&str, &Ci> =
            previous.cis.iter().map(|ci| (ci.id.as_str(), ci)).collect();
        let current_cis: BTreeMap<&str, &Ci> =
            current.cis.iter().map(|ci| (ci.id.as_str(), ci)).collect();
        for ci in &current.cis {
            match previous_cis.get(ci.id.as_str()) {
                None => changes.push(CmdbChange::Added {
                    id: ci.id.clone(),
                    class: ci.class.clone(),
                    name: ci.name.clone(),
                }),
                Some(previous) => {
                    if previous.class != ci.class {
                        changes.push(CmdbChange::Changed {
                            id: ci.id.clone(),
                            class: ci.class.clone(),
                            name: ci.name.clone(),
                            field: "Class".to_owned(),
                            before: Some(previous.class.clone()),
                            after: Some(ci.class.clone()),
                        });
                    }
                    if previous.name != ci.name {
                        changes.push(CmdbChange::Changed {
                            id: ci.id.clone(),
                            class: ci.class.clone(),
                            name: ci.name.clone(),
                            field: "Name".to_owned(),
                            before: Some(previous.name.clone()),
                            after: Some(ci.name.clone()),
                        });
                    }
                    let labels: BTreeSet<&String> = previous
                        .attributes
                        .keys()
                        .chain(ci.attributes.keys())
                        .collect();
                    for label in labels {
                        let before = previous.attr(label).map(str::to_owned);
                        let after = ci.attr(label).map(str::to_owned);
                        if before != after {
                            changes.push(CmdbChange::Changed {
                                id: ci.id.clone(),
                                class: ci.class.clone(),
                                name: ci.name.clone(),
                                field: label.clone(),
                                before,
                                after,
                            });
                        }
                    }
                }
            }
        }
        for ci in &previous.cis {
            if !current_cis.contains_key(ci.id.as_str()) {
                changes.push(CmdbChange::Removed {
                    id: ci.id.clone(),
                    class: ci.class.clone(),
                    name: ci.name.clone(),
                });
            }
        }
        let previous_relationships: BTreeSet<(&str, &str, &str)> = previous
            .relationships
            .iter()
            .map(|rel| (rel.from.as_str(), rel.kind.as_str(), rel.to.as_str()))
            .collect();
        let current_relationships: BTreeSet<(&str, &str, &str)> = current
            .relationships
            .iter()
            .map(|rel| (rel.from.as_str(), rel.kind.as_str(), rel.to.as_str()))
            .collect();
        for (from, relation, to) in &current_relationships {
            if !previous_relationships.contains(&(*from, *relation, *to)) {
                changes.push(CmdbChange::RelationshipAdded {
                    from: (*from).to_owned(),
                    relation: (*relation).to_owned(),
                    to: (*to).to_owned(),
                });
            }
        }
        for (from, relation, to) in &previous_relationships {
            if !current_relationships.contains(&(*from, *relation, *to)) {
                changes.push(CmdbChange::RelationshipRemoved {
                    from: (*from).to_owned(),
                    relation: (*relation).to_owned(),
                    to: (*to).to_owned(),
                });
            }
        }
        changes.sort_by(|left, right| {
            left.kind_label()
                .cmp(right.kind_label())
                .then_with(|| left.item_label().cmp(&right.item_label()))
                .then_with(|| left.field_label().cmp(&right.field_label()))
        });
        Self { changes }
    }

    /// True when the snapshots are identical in CI and relationship content.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }
}

/// One recorded history entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CmdbHistoryEntry {
    /// Recording timestamp (RFC 3339 UTC).
    pub recorded_at: String,
    /// Changes recorded relative to the previous baseline.
    #[serde(default)]
    pub changes: Vec<CmdbChange>,
}

/// Persistent snapshot baseline and change history.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CmdbHistory {
    /// Schema version.
    #[serde(default = "history_version")]
    pub version: u32,
    /// Most recently recorded snapshot.
    #[serde(default)]
    pub baseline: Option<CmdbSnapshot>,
    /// Recorded change entries in chronological order.
    #[serde(default)]
    pub entries: Vec<CmdbHistoryEntry>,
}

impl Default for CmdbHistory {
    fn default() -> Self {
        Self {
            version: HISTORY_VERSION,
            baseline: None,
            entries: Vec::new(),
        }
    }
}

fn history_version() -> u32 {
    HISTORY_VERSION
}

fn class_rank(class: &str) -> u8 {
    match class {
        "system" => 0,
        "operating_system" => 1,
        "board" => 2,
        "firmware" => 3,
        "cpu" => 4,
        "memory" => 5,
        "pci_device" => 6,
        "platform_device" => 7,
        "driver" => 8,
        "storage_device" => 9,
        "partition" => 10,
        "mount" => 11,
        "network_interface" => 12,
        "service" => 13,
        "package" => 14,
        _ => 100,
    }
}

/// Human-readable class label for views.
#[must_use]
pub fn class_label(class: &str) -> &str {
    match class {
        "system" => "System",
        "operating_system" => "Operating system",
        "board" => "Board",
        "firmware" => "Firmware",
        "cpu" => "Processor",
        "memory" => "Memory",
        "pci_device" => "PCI device",
        "platform_device" => "Platform device",
        "driver" => "Driver",
        "storage_device" => "Storage device",
        "partition" => "Partition",
        "mount" => "Mount",
        "network_interface" => "Network interface",
        "service" => "Service",
        "package" => "Package",
        _ => "Configuration item",
    }
}

#[cfg(test)]
#[path = "model_ut.rs"]
mod tests;
