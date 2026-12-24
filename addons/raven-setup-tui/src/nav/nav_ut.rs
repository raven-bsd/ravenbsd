// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::collections::BTreeMap;

use raven_setup::catalog::{
    CapabilityDescriptor, CapabilityKind, Catalog, ClassDescriptor, ConfigurationDescriptor,
    ModuleKind, ModuleState, ModuleSummary, Navigation as CatalogNavigation, PageDescriptor,
};
use raven_setup::session::StateCategory;
use raven_setup::wire::ProtocolRange;
use serde_json::json;

use super::{NavRowKind, Navigation, SearchHit};

fn descriptor_with_pages(pages: &[(&str, &str, i32)]) -> ClassDescriptor {
    ClassDescriptor {
        id: "appearance".to_owned(),
        category: "appearance".to_owned(),
        navigation: CatalogNavigation {
            category_title: "Appearance".to_owned(),
            order: 70,
        },
        title: "Appearance".to_owned(),
        module: "raven-module-appearance".to_owned(),
        version: "1.0.0".to_owned(),
        configuration: ConfigurationDescriptor {
            state_model: vec![StateCategory::Observed, StateCategory::Persistent],
            supports_confirmed_commit: false,
        },
        pages: pages
            .iter()
            .map(|(id, title, order)| PageDescriptor {
                id: (*id).to_owned(),
                title: (*title).to_owned(),
                order: *order,
            })
            .collect(),
        capabilities: vec![
            CapabilityDescriptor {
                id: "themes.list".to_owned(),
                kind: CapabilityKind::Query,
                summary: "List available themes".to_owned(),
                schema: json!({"type":"object"}),
                semantics: None,
                confirmed_commit: None,
            },
            CapabilityDescriptor {
                id: "themes.set".to_owned(),
                kind: CapabilityKind::Mutation,
                summary: "Set the persistent theme".to_owned(),
                schema: json!({"type":"object"}),
                semantics: Some(raven_setup::transaction::TransactionSemantics::Compensating),
                confirmed_commit: None,
            },
        ],
    }
}

fn catalog() -> Catalog {
    Catalog {
        modules: vec![ModuleSummary {
            id: "raven-module-appearance".to_owned(),
            kind: ModuleKind::Class,
            class: "appearance".to_owned(),
            title: "Appearance".to_owned(),
            category: "appearance".to_owned(),
            navigation: CatalogNavigation {
                category_title: "Appearance".to_owned(),
                order: 70,
            },
            version: "1.0.0".to_owned(),
            protocol: ProtocolRange::CURRENT,
            state: ModuleState::Discovered,
            compatible: true,
            extensions: Vec::new(),
        }],
        extensions: Vec::new(),
    }
}

#[test]
fn descriptor_added_page_appears_in_navigation_rows() {
    let descriptors = BTreeMap::from([(
        "appearance".to_owned(),
        descriptor_with_pages(&[("themes", "Themes", 10), ("palette", "Palette", 20)]),
    )]);
    let nav = Navigation::build(&catalog(), &descriptors);
    let rows = nav.rows();
    let labels: Vec<&str> = rows.iter().map(|row| row.label.as_str()).collect();
    assert!(labels.contains(&"Appearance"));
    assert!(labels.contains(&"Themes"));
    assert!(labels.contains(&"Palette"));
    assert_eq!(
        rows.iter()
            .filter(|row| matches!(row.kind, NavRowKind::Page { .. }))
            .count(),
        2
    );
    assert!(nav.page("appearance", "palette").is_some());
}

#[test]
fn search_finds_modules_pages_and_capabilities() {
    let descriptors = BTreeMap::from([(
        "appearance".to_owned(),
        descriptor_with_pages(&[("themes", "Themes", 10), ("palette", "Palette", 20)]),
    )]);
    let nav = Navigation::build(&catalog(), &descriptors);
    let cap_hits = nav.search("themes.set");
    assert!(cap_hits.iter().any(|hit| matches!(
        hit,
        SearchHit::Capability { capability, .. } if capability == "themes.set"
    )));
    let page_hits = nav.search("Palette");
    assert!(page_hits.iter().any(|hit| matches!(
        hit,
        SearchHit::Page { page, .. } if page == "palette"
    )));
    let class_hits = nav.search("Appearance");
    assert!(
        class_hits
            .iter()
            .any(|hit| matches!(hit, SearchHit::Class { class, .. } if class == "appearance"))
    );
}
