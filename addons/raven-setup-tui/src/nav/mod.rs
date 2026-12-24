// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Live navigation tree, descriptors and search index.

mod tree;

pub(crate) use tree::collapsed_single_class;
pub use tree::{
    CategoryNode, ClassNode, ExtensionNode, NavRow, NavRowKind, Navigation, PageNode, SearchHit,
};
