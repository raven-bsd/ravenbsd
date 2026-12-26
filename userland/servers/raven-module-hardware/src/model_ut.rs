// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{Ci, CmdbChange, CmdbDiff, CmdbInventory, CmdbRelationship, CmdbSnapshot, class_label};

fn ci(id: &str, class: &str, name: &str) -> Ci {
    Ci::new(id, class, name, "test", "2026-01-01T00:00:00Z")
}

#[test]
fn inventory_finish_sorts_cis_and_relationships_deterministically() {
    let mut inventory = CmdbInventory::new("2026-01-01T00:00:00Z");
    inventory.add_ci(ci("driver:xhci", "driver", "xhci"));
    inventory.add_ci(ci("pci:00:02.0", "pci_device", "00:02.0"));
    inventory.add_ci(ci("board:main", "board", "Raspberry Pi"));
    inventory.relate("board:main", "contains", "pci:00:02.0", "test");
    inventory.relate("board:main", "contains", "pci:00:02.0", "test");
    inventory.add_ci(ci("system:host", "system", "raven"));
    let inventory = inventory.finish();
    let ids: Vec<&str> = inventory.cis.iter().map(|ci| ci.id.as_str()).collect();
    assert_eq!(
        ids,
        ["system:host", "board:main", "pci:00:02.0", "driver:xhci"]
    );
    assert_eq!(inventory.relationships.len(), 1);
    assert_eq!(class_label("pci_device"), "PCI device");
}

#[test]
fn diff_reports_added_removed_changed_fields_and_relationships() {
    let mut before = CmdbInventory::new("2026-01-01T00:00:00Z");
    before.add_ci(
        ci("board:main", "board", "Raspberry Pi")
            .with("Serial number", "old-serial", "plat:")
            .missing("Model", "not exposed"),
    );
    before.add_ci(ci("driver:old", "driver", "old"));
    before.relate("system:host", "contains", "board:main", "test");
    let before = before.snapshot();
    let mut after = CmdbInventory::new("2026-01-02T00:00:00Z");
    after.add_ci(
        ci("board:main", "board", "Raspberry Pi 4")
            .with("Serial number", "new-serial", "plat:")
            .with("Model", "Raspberry Pi 4 Model B", "dtb"),
    );
    after.add_ci(ci("pci:00:02.0", "pci_device", "00:02.0"));
    after.relate("board:main", "contains", "pci:00:02.0", "test");
    let after = after.snapshot();
    let diff = CmdbDiff::between(Some(&before), &after);
    assert!(!diff.is_empty());
    assert!(diff.changes.iter().any(|change| matches!(
        change,
        CmdbChange::Added { id, .. } if id == "pci:00:02.0"
    )));
    assert!(diff.changes.iter().any(|change| matches!(
        change,
        CmdbChange::Removed { id, .. } if id == "driver:old"
    )));
    assert!(diff.changes.iter().any(|change| matches!(
        change,
        CmdbChange::Changed { field, before: Some(before), after: Some(after), .. }
            if field == "Serial number" && before == "old-serial" && after == "new-serial"
    )));
    assert!(diff.changes.iter().any(|change| matches!(
        change,
        CmdbChange::Changed { field, before, after: Some(after), .. }
            if field == "Model" && before.is_none() && after == "Raspberry Pi 4 Model B"
    )));
    assert!(diff.changes.iter().any(|change| matches!(
        change,
        CmdbChange::Changed { field, .. } if field == "Name"
    )));
    assert!(diff.changes.iter().any(|change| matches!(
        change,
        CmdbChange::RelationshipAdded { from, to, .. }
            if from == "board:main" && to == "pci:00:02.0"
    )));
    assert!(diff.changes.iter().any(|change| matches!(
        change,
        CmdbChange::RelationshipRemoved { from, to, .. }
            if from == "system:host" && to == "board:main"
    )));
    assert!(diff.changes.iter().any(|change| {
        change.kind_label() == "Changed" && change.summary().contains("Serial number")
    }));
}

#[test]
fn diff_ignores_observation_timestamps_and_sources() {
    let mut first = CmdbInventory::new("2026-01-01T00:00:00Z");
    first.add_ci(ci("cpu:package0", "cpu", "CPU").with("Model", "Test CPU", "cpuid"));
    let mut second = CmdbInventory::new("2026-01-02T00:00:00Z");
    second.add_ci(ci("cpu:package0", "cpu", "CPU").with("Model", "Test CPU", "other-source"));
    let previous = first.snapshot();
    let current = second.snapshot();
    assert!(CmdbDiff::between(Some(&previous), &current).is_empty());
}

#[test]
fn first_snapshot_has_no_changes() {
    let mut inventory = CmdbInventory::new("2026-01-01T00:00:00Z");
    inventory.add_ci(ci("system:host", "system", "raven"));
    let snapshot = inventory.snapshot();
    assert!(CmdbDiff::between(None, &snapshot).is_empty());
    assert!(snapshot.relationships.is_empty());
}

#[test]
fn relationship_ordering_is_stable() {
    let mut inventory = CmdbInventory::new("2026-01-01T00:00:00Z");
    inventory.relate("b", "contains", "c", "test");
    inventory.relate("a", "contains", "b", "test");
    let snapshot: CmdbSnapshot = inventory.snapshot().finish();
    assert_eq!(
        snapshot.relationships,
        vec![
            CmdbRelationship {
                from: "a".to_owned(),
                kind: "contains".to_owned(),
                to: "b".to_owned(),
                source: "test".to_owned(),
            },
            CmdbRelationship {
                from: "b".to_owned(),
                kind: "contains".to_owned(),
                to: "c".to_owned(),
                source: "test".to_owned(),
            },
        ]
    );
}
