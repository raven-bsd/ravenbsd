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
        cli_commands: Vec::new(),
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
            disabled: false,
            protocol: ProtocolRange::CURRENT,
            state: ModuleState::Discovered,
            compatible: true,
            extensions: Vec::new(),
            pages: Vec::new(),
            capability_meta: Vec::new(),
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
    assert_eq!(labels, vec!["Appearance", "Palette", "Themes"]);
    assert_eq!(
        rows.iter()
            .filter(|row| matches!(row.kind, NavRowKind::Page { .. }))
            .count(),
        2
    );
    assert!(nav.page("appearance", "palette").is_some());
}

#[test]
fn overview_page_sorts_first_then_remaining_pages_alphabetically() {
    let catalog = Catalog {
        modules: vec![multi_class_module(
            "raven-module-hardware",
            "hardware",
            "CMDB",
            "cmdb",
            "CMDB",
            10,
        )],
        extensions: Vec::new(),
    };
    let descriptors = BTreeMap::from([(
        "hardware".to_owned(),
        multi_class_descriptor(
            "hardware",
            "CMDB",
            "cmdb",
            "CMDB",
            10,
            &[
                ("components", "Components", 20),
                ("asset", "Asset", 60),
                ("software", "Software", 30),
                ("overview", "Overview", 10),
                ("relationships", "Relationships", 40),
                ("changes", "Changes", 50),
            ],
        ),
    )]);
    let nav = Navigation::build(&catalog, &descriptors);
    let rows = nav.rows();
    let labels: Vec<&str> = rows.iter().map(|row| row.label.as_str()).collect();
    assert_eq!(
        labels,
        vec![
            "CMDB",
            "Overview",
            "Asset",
            "Changes",
            "Components",
            "Relationships",
            "Software"
        ]
    );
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

#[test]
fn disabled_modules_stay_visible_but_are_unsearchable() {
    let mut packages = multi_class_module(
        "raven-module-packages",
        "packages",
        "Packages",
        "software",
        "Software",
        10,
    );
    packages.disabled = true;
    let catalog = Catalog {
        modules: vec![
            multi_class_module(
                "raven-module-network",
                "network",
                "Network",
                "network",
                "Network",
                10,
            ),
            packages,
        ],
        extensions: Vec::new(),
    };
    let descriptors = BTreeMap::from([
        (
            "network".to_owned(),
            multi_class_descriptor(
                "network",
                "Network",
                "network",
                "Network",
                10,
                &[("interfaces", "Interfaces", 10)],
            ),
        ),
        (
            "packages".to_owned(),
            multi_class_descriptor(
                "packages",
                "Packages",
                "software",
                "Software",
                10,
                &[
                    ("packages", "Packages", 10),
                    ("repositories", "Repositories", 20),
                ],
            ),
        ),
    ]);
    let nav = Navigation::build(&catalog, &descriptors);
    let rows = nav.rows();
    let labels: Vec<&str> = rows.iter().map(|row| row.label.as_str()).collect();
    assert_eq!(
        labels,
        vec![
            "Network",
            "Interfaces",
            "Software",
            "Packages",
            "Repositories"
        ]
    );
    assert!(
        rows.iter()
            .find(|row| row.label == "Network")
            .is_some_and(|row| !row.disabled)
    );
    assert!(
        rows.iter()
            .find(|row| row.label == "Software")
            .is_some_and(|row| row.disabled)
    );
    assert!(
        rows.iter()
            .find(|row| row.label == "Packages")
            .is_some_and(|row| row.disabled)
    );
    assert!(
        rows.iter()
            .find(|row| row.label == "Repositories")
            .is_some_and(|row| row.disabled)
    );
    assert!(nav.class("packages").is_some_and(|class| class.disabled));
    assert!(nav.search("Packages").is_empty());
    assert!(nav.search("Repositories").is_empty());
    assert!(nav.search("packages.action").is_empty());
    assert!(!nav.search("Interfaces").is_empty());
}

fn multi_class_module(
    id: &str,
    class: &str,
    title: &str,
    category: &str,
    category_title: &str,
    order: i32,
) -> ModuleSummary {
    ModuleSummary {
        id: id.to_owned(),
        kind: ModuleKind::Class,
        class: class.to_owned(),
        title: title.to_owned(),
        category: category.to_owned(),
        navigation: CatalogNavigation {
            category_title: category_title.to_owned(),
            order,
        },
        version: "1.0.0".to_owned(),
        disabled: false,
        protocol: ProtocolRange::CURRENT,
        state: ModuleState::Discovered,
        compatible: true,
        extensions: Vec::new(),
        pages: Vec::new(),
        capability_meta: Vec::new(),
    }
}

fn multi_class_descriptor(
    class: &str,
    title: &str,
    category: &str,
    category_title: &str,
    order: i32,
    pages: &[(&str, &str, i32)],
) -> ClassDescriptor {
    ClassDescriptor {
        id: class.to_owned(),
        category: category.to_owned(),
        navigation: CatalogNavigation {
            category_title: category_title.to_owned(),
            order,
        },
        title: title.to_owned(),
        module: format!("raven-module-{class}"),
        version: "1.0.0".to_owned(),
        configuration: ConfigurationDescriptor {
            state_model: vec![StateCategory::Observed],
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
        capabilities: Vec::new(),
        cli_commands: Vec::new(),
    }
}

#[test]
fn unknown_categories_group_under_misc_with_registry_description() {
    let catalog = Catalog {
        modules: vec![
            multi_class_module("raven-module-odd", "odd", "Odd", "yield", "Yield", 10),
            multi_class_module("raven-module-weird", "weird", "Weird", "other", "Other", 20),
        ],
        extensions: Vec::new(),
    };
    let nav = Navigation::build(&catalog, &BTreeMap::new());
    let categories: Vec<(&str, &str)> = nav
        .categories
        .iter()
        .map(|category| (category.id.as_str(), category.title.as_str()))
        .collect();
    assert_eq!(categories, vec![("misc", "Misc")]);
    assert!(
        nav.categories[0]
            .description
            .contains("outside the accepted setup categories")
    );
    let rows = nav.rows();
    let labels: Vec<&str> = rows.iter().map(|row| row.label.as_str()).collect();
    assert_eq!(labels, vec!["Misc", "Odd", "Weird"]);
    assert!(
        nav.categories[0]
            .classes
            .iter()
            .all(|class| class.category == "misc")
    );
    assert!(
        nav.categories[0]
            .classes
            .iter()
            .all(|class| class.category_title == "Misc")
    );
}

#[test]
fn misc_sorts_alphabetically_with_accepted_categories() {
    let catalog = Catalog {
        modules: vec![
            multi_class_module(
                "raven-module-system",
                "system",
                "System",
                "system",
                "System",
                10,
            ),
            multi_class_module(
                "raven-module-network",
                "network",
                "Network",
                "network",
                "Network",
                10,
            ),
            multi_class_module("raven-module-odd", "odd", "Odd", "yield", "Yield", 10),
        ],
        extensions: Vec::new(),
    };
    let nav = Navigation::build(&catalog, &BTreeMap::new());
    let categories: Vec<&str> = nav
        .categories
        .iter()
        .map(|category| category.title.as_str())
        .collect();
    assert_eq!(categories, vec!["Misc", "Network", "System"]);
}

#[test]
fn multi_class_categories_flatten_to_architecture_page_leaves() {
    let catalog = Catalog {
        modules: vec![
            multi_class_module(
                "raven-module-system",
                "system",
                "System",
                "system",
                "System",
                10,
            ),
            multi_class_module(
                "raven-module-time",
                "time",
                "Date & Time",
                "system",
                "System",
                20,
            ),
            multi_class_module(
                "raven-module-services",
                "services",
                "Services",
                "system",
                "System",
                30,
            ),
            multi_class_module(
                "raven-module-telemetry",
                "telemetry",
                "Telemetry",
                "system",
                "System",
                40,
            ),
            multi_class_module(
                "raven-module-users",
                "users",
                "Users & Groups",
                "security",
                "Security",
                10,
            ),
            multi_class_module(
                "raven-module-security",
                "security",
                "Security",
                "security",
                "Security",
                20,
            ),
            multi_class_module(
                "raven-module-packages",
                "packages",
                "Packages",
                "software",
                "Software",
                10,
            ),
        ],
        extensions: Vec::new(),
    };
    let descriptors = BTreeMap::from([
        (
            "system".to_owned(),
            multi_class_descriptor(
                "system",
                "System",
                "system",
                "System",
                10,
                &[("general", "General", 10)],
            ),
        ),
        (
            "time".to_owned(),
            multi_class_descriptor(
                "time",
                "Date & Time",
                "system",
                "System",
                20,
                &[("date_time", "Date & Time", 10)],
            ),
        ),
        (
            "services".to_owned(),
            multi_class_descriptor(
                "services",
                "Services",
                "system",
                "System",
                30,
                &[("services", "Services", 10)],
            ),
        ),
        (
            "telemetry".to_owned(),
            multi_class_descriptor(
                "telemetry",
                "Telemetry",
                "system",
                "System",
                40,
                &[("telemetry", "Telemetry", 10)],
            ),
        ),
        (
            "users".to_owned(),
            multi_class_descriptor(
                "users",
                "Users & Groups",
                "security",
                "Security",
                10,
                &[("users", "Users & Groups", 10)],
            ),
        ),
        (
            "security".to_owned(),
            multi_class_descriptor(
                "security",
                "Security",
                "security",
                "Security",
                20,
                &[
                    ("firewall", "Firewall", 10),
                    ("access_control", "Access Control", 20),
                ],
            ),
        ),
        (
            "packages".to_owned(),
            multi_class_descriptor(
                "packages",
                "Packages",
                "software",
                "Software",
                10,
                &[
                    ("packages", "Packages", 10),
                    ("repositories", "Repositories", 20),
                ],
            ),
        ),
    ]);
    let nav = Navigation::build(&catalog, &descriptors);
    let rows = nav.rows();
    let labels: Vec<(u8, &str)> = rows
        .iter()
        .map(|row| (row.depth, row.label.as_str()))
        .collect();
    assert_eq!(
        labels,
        vec![
            (0, "Security"),
            (1, "Access Control"),
            (1, "Firewall"),
            (1, "Users & Groups"),
            (0, "Software"),
            (1, "Packages"),
            (1, "Repositories"),
            (0, "System"),
            (1, "Date & Time"),
            (1, "General"),
            (1, "Services"),
            (1, "Telemetry"),
        ]
    );
    assert!(
        rows.iter()
            .all(|row| !matches!(row.kind, NavRowKind::Class { .. })),
        "classes are ownership containers, not navigation rows"
    );
    let firewall = rows
        .iter()
        .find(|row| row.label == "Firewall")
        .expect("firewall leaf");
    match &firewall.kind {
        NavRowKind::Page {
            category,
            class,
            page,
        } => {
            assert_eq!(nav.categories[*category].classes[*class].id, "security");
            assert_eq!(
                nav.categories[*category].classes[*class].pages[*page].id,
                "firewall"
            );
        }
        other => panic!("expected page row, got {other:?}"),
    }
    assert!(nav.page("users", "users").is_some());
    assert!(nav.page("packages", "repositories").is_some());
    assert!(nav.page("time", "date_time").is_some());
}

#[test]
fn manifest_pages_build_navigation_without_spawning_descriptors() {
    let manifest = raven_setup::sdk::ModuleManifest {
        id: "raven-module-static".to_owned(),
        kind: ModuleKind::Class,
        title: "Static".to_owned(),
        version: "1.0.0".to_owned(),
        disabled: false,
        class: Some("static".to_owned()),
        own_class: None,
        target_class: None,
        target_category: None,
        category: "system".to_owned(),
        navigation_order: 10,
        mode: Some("static".to_owned()),
        protocol: ProtocolRange::CURRENT,
        executable: "static-module".to_owned(),
        service_identity: "svc-static".to_owned(),
        service_args: Vec::new(),
        privileges: Vec::new(),
        capabilities: vec!["static.info".to_owned()],
        pages: vec![raven_setup::sdk::ManifestPage {
            id: "main".to_owned(),
            title: "Main".to_owned(),
            order: 10,
        }],
        capability_meta: vec![raven_setup::sdk::ManifestCapability {
            id: "static.info".to_owned(),
            kind: CapabilityKind::Query,
            summary: "Static info".to_owned(),
        }],
        dependencies: Vec::new(),
        provides: Vec::new(),
        resources: Vec::new(),
        packaging: None,
    };
    let catalog = Catalog {
        modules: vec![ModuleSummary {
            id: manifest.id.clone(),
            kind: ModuleKind::Class,
            class: "static".to_owned(),
            title: manifest.title.clone(),
            category: manifest.category.clone(),
            navigation: CatalogNavigation {
                category_title: "System".to_owned(),
                order: 10,
            },
            version: manifest.version.clone(),
            disabled: manifest.disabled,
            protocol: ProtocolRange::CURRENT,
            state: ModuleState::Discovered,
            compatible: true,
            extensions: Vec::new(),
            pages: manifest.pages.clone(),
            capability_meta: manifest.capability_meta.clone(),
        }],
        extensions: Vec::new(),
    };
    let descriptors = BTreeMap::new();
    let nav = Navigation::build(&catalog, &descriptors);
    let rows = nav.rows();
    assert!(rows.iter().any(|row| row.label == "Main"));
    let class = &nav.categories[0].classes[0];
    assert_eq!(class.pages.len(), 1);
    assert_eq!(class.capabilities.len(), 1);
    assert_eq!(class.capabilities[0].kind, CapabilityKind::Query);
}
