// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::collections::BTreeSet;

use super::{CATEGORIES, MISC_CATEGORY, MISC_CATEGORY_ID, category_descriptor};

#[test]
fn accepted_categories_are_unique_and_described() {
    let mut ids = BTreeSet::new();
    for category in CATEGORIES {
        assert!(
            ids.insert(category.id),
            "duplicate category `{}`",
            category.id
        );
        assert!(!category.title.trim().is_empty());
        assert!(!category.description.trim().is_empty());
        assert_ne!(category.id, MISC_CATEGORY_ID);
    }
    assert!(!ids.contains(MISC_CATEGORY_ID));
}

#[test]
fn unknown_categories_fall_back_to_misc() {
    assert_eq!(category_descriptor("system").title, "System");
    assert_eq!(category_descriptor("cmdb").title, "CMDB");
    assert_eq!(category_descriptor("yield"), MISC_CATEGORY);
    assert_eq!(category_descriptor(""), MISC_CATEGORY);
    let network = CATEGORIES
        .iter()
        .find(|category| category.id == "network")
        .expect("network category");
    assert_eq!(
        category_descriptor("network").description,
        network.description
    );
}
