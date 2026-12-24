// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Live navigation tree, descriptors and search index.

mod tree;

pub use tree::{
    CategoryNode, ClassNode, ExtensionNode, NavRow, NavRowKind, Navigation, PageNode, SearchHit,
};
pub(crate) use tree::{category_leaf_label, category_leaves};
