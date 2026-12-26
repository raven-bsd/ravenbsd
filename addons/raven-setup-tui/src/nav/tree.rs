// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::cmp::Ordering;
use std::collections::BTreeMap;

use raven_setup::catalog::{
    CapabilityDescriptor, CapabilityKind, Catalog, ClassDescriptor, ModuleKind, ModuleState,
    category_descriptor,
};
use serde_json::json;

/// One page in a class descriptor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageNode {
    pub id: String,
    pub title: String,
    pub order: i32,
}

/// An extension attached to a category or class.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionNode {
    pub id: String,
}

/// One class module and its declared pages/capabilities.
#[derive(Clone, Debug, PartialEq)]
pub struct ClassNode {
    pub id: String,
    pub title: String,
    pub module: String,
    pub version: String,
    pub category: String,
    pub category_title: String,
    pub order: i32,
    pub state: ModuleState,
    pub disabled: bool,
    pub pages: Vec<PageNode>,
    pub capabilities: Vec<CapabilityDescriptor>,
    pub extensions: Vec<ExtensionNode>,
}

/// One navigation category.
#[derive(Clone, Debug, PartialEq)]
pub struct CategoryNode {
    pub id: String,
    pub title: String,
    pub description: String,
    pub disabled: bool,
    pub classes: Vec<ClassNode>,
    pub extensions: Vec<ExtensionNode>,
}

fn alpha_cmp(left: &str, right: &str) -> Ordering {
    left.to_lowercase()
        .cmp(&right.to_lowercase())
        .then_with(|| left.cmp(right))
}

fn overview_first_cmp(left: &str, right: &str) -> Ordering {
    let left_overview = left.eq_ignore_ascii_case("overview");
    let right_overview = right.eq_ignore_ascii_case("overview");
    right_overview
        .cmp(&left_overview)
        .then_with(|| alpha_cmp(left, right))
}

/// What a flattened navigation row represents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NavRowKind {
    Category {
        category: usize,
    },
    Class {
        category: usize,
        class: usize,
    },
    Page {
        category: usize,
        class: usize,
        page: usize,
    },
    Extension {
        id: String,
    },
}

/// One visible row in the navigation tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavRow {
    pub depth: u8,
    pub label: String,
    pub kind: NavRowKind,
    pub disabled: bool,
}

/// Search result that can open a page or capability directly.
#[derive(Clone, Debug, PartialEq)]
pub enum SearchHit {
    Page {
        category: String,
        class: String,
        page: String,
        title: String,
        subtitle: String,
    },
    Class {
        category: String,
        class: String,
        title: String,
        subtitle: String,
    },
    Capability {
        class: String,
        capability: String,
        summary: String,
        kind: CapabilityKind,
    },
    Extension {
        id: String,
    },
}

impl SearchHit {
    /// Searchable text for the item.
    pub fn filter_value(&self) -> String {
        match self {
            Self::Page {
                title,
                subtitle,
                class,
                page,
                ..
            } => format!("{title} {subtitle} {class} {page}"),
            Self::Class {
                title,
                subtitle,
                class,
                ..
            } => format!("{title} {subtitle} {class}"),
            Self::Capability {
                class,
                capability,
                summary,
                ..
            } => format!("{capability} {summary} {class}"),
            Self::Extension { id } => id.clone(),
        }
    }

    /// Short display title.
    pub fn title(&self) -> String {
        match self {
            Self::Page { title, .. } | Self::Class { title, .. } => title.clone(),
            Self::Capability { capability, .. } => capability.clone(),
            Self::Extension { id } => id.clone(),
        }
    }

    /// Secondary display line.
    pub fn description(&self) -> String {
        match self {
            Self::Page { subtitle, .. } | Self::Class { subtitle, .. } => subtitle.clone(),
            Self::Capability {
                class,
                summary,
                kind,
                ..
            } => format!("{class} - {kind:?} - {summary}"),
            Self::Extension { id } => format!("extension {id}"),
        }
    }
}

/// One flattened leaf under a navigation category.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CategoryLeaf {
    /// A page of a class; the navigation leaf opens this class/page pair.
    Page { class: usize, page: usize },
    /// A page-less class entry point.
    Class { class: usize },
    /// A namespaced extension attached to a class or the category.
    Extension { id: String },
}

/// Flatten a category's classes into navigation leaves in alphabetical display order.
///
/// Each class contributes all of its pages under the category (classes are an ownership/state
/// concern, not an extra tree level). A class without pages contributes one class entry point.
/// Class extensions follow that class's leaves, and category extensions come last; the flattened
/// leaves are then sorted by their visible label so every sibling row is in alphabetical order.
pub(crate) fn category_leaves(category: &CategoryNode) -> Vec<CategoryLeaf> {
    let mut leaves = Vec::new();
    for (class_index, class) in category.classes.iter().enumerate() {
        if class.pages.is_empty() {
            leaves.push(CategoryLeaf::Class { class: class_index });
        } else {
            for page_index in 0..class.pages.len() {
                leaves.push(CategoryLeaf::Page {
                    class: class_index,
                    page: page_index,
                });
            }
        }
        for extension in &class.extensions {
            leaves.push(CategoryLeaf::Extension {
                id: extension.id.clone(),
            });
        }
    }
    for extension in &category.extensions {
        leaves.push(CategoryLeaf::Extension {
            id: extension.id.clone(),
        });
    }
    let mut keyed: Vec<(String, CategoryLeaf)> = leaves
        .into_iter()
        .map(|leaf| {
            let label = category_leaf_label(category, &leaf);
            (label, leaf)
        })
        .collect();
    keyed.sort_by(|(left, _), (right, _)| overview_first_cmp(left, right));
    keyed.into_iter().map(|(_, leaf)| leaf).collect()
}

/// Display label for one flattened category leaf.
pub(crate) fn category_leaf_label(category: &CategoryNode, leaf: &CategoryLeaf) -> String {
    match leaf {
        CategoryLeaf::Page { class, page } => category
            .classes
            .get(*class)
            .and_then(|class| class.pages.get(*page))
            .map(|page| page.title.clone())
            .unwrap_or_default(),
        CategoryLeaf::Class { class } => category
            .classes
            .get(*class)
            .map(|class| class.title.clone())
            .unwrap_or_default(),
        CategoryLeaf::Extension { id } => id.clone(),
    }
}

/// Navigation model built from live discovery.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Navigation {
    pub categories: Vec<CategoryNode>,
}

struct CategoryBuild {
    id: String,
    title: String,
    description: String,
    classes: Vec<ClassNode>,
    extensions: Vec<ExtensionNode>,
}

impl Navigation {
    /// Build categories, classes, pages and extensions from catalog plus descriptors.
    pub fn build(catalog: &Catalog, descriptors: &BTreeMap<String, ClassDescriptor>) -> Self {
        let mut categories: BTreeMap<String, CategoryBuild> = BTreeMap::new();
        for module in &catalog.modules {
            if module.kind != ModuleKind::Class {
                continue;
            }
            let class_id = module.class.clone();
            let mut pages = if let Some(descriptor) = descriptors.get(&class_id) {
                descriptor
                    .pages
                    .iter()
                    .map(|page| PageNode {
                        id: page.id.clone(),
                        title: page.title.clone(),
                        order: page.order,
                    })
                    .collect::<Vec<_>>()
            } else {
                module
                    .pages
                    .iter()
                    .map(|page| PageNode {
                        id: page.id.clone(),
                        title: page.title.clone(),
                        order: page.order,
                    })
                    .collect::<Vec<_>>()
            };
            pages.sort_by(|a, b| {
                overview_first_cmp(&a.title, &b.title).then_with(|| a.id.cmp(&b.id))
            });
            let capabilities = if let Some(descriptor) = descriptors.get(&class_id) {
                descriptor.capabilities.clone()
            } else {
                module
                    .capability_meta
                    .iter()
                    .map(|capability| CapabilityDescriptor {
                        id: capability.id.clone(),
                        kind: capability.kind,
                        summary: capability.summary.clone(),
                        schema: json!({"type": "object"}),
                        semantics: None,
                        confirmed_commit: None,
                    })
                    .collect()
            };
            let category = category_descriptor(&module.category);
            let group = categories
                .entry(category.id.to_owned())
                .or_insert_with(|| CategoryBuild {
                    id: category.id.to_owned(),
                    title: category.title.to_owned(),
                    description: category.description.to_owned(),
                    classes: Vec::new(),
                    extensions: Vec::new(),
                });
            group.classes.push(ClassNode {
                id: class_id,
                title: module.title.clone(),
                module: module.id.clone(),
                version: module.version.clone(),
                category: category.id.to_owned(),
                category_title: category.title.to_owned(),
                order: module.navigation.order,
                state: module.state,
                disabled: module.disabled,
                pages,
                capabilities,
                extensions: Vec::new(),
            });
        }
        for extension in &catalog.extensions {
            let mut attached = false;
            if let Some(target_class) = &extension.target_class {
                for category in categories.values_mut() {
                    if let Some(class) = category
                        .classes
                        .iter_mut()
                        .find(|class| &class.id == target_class)
                    {
                        class.extensions.push(ExtensionNode {
                            id: extension.id.clone(),
                        });
                        attached = true;
                        break;
                    }
                }
            }
            if attached {
                continue;
            }
            let category_id = extension
                .target_category
                .clone()
                .unwrap_or_else(|| extension.category.clone());
            let resolved = category_descriptor(&category_id);
            let category =
                categories
                    .entry(resolved.id.to_owned())
                    .or_insert_with(|| CategoryBuild {
                        id: resolved.id.to_owned(),
                        title: resolved.title.to_owned(),
                        description: resolved.description.to_owned(),
                        classes: Vec::new(),
                        extensions: Vec::new(),
                    });
            category.extensions.push(ExtensionNode {
                id: extension.id.clone(),
            });
        }
        let mut out: Vec<CategoryNode> = categories
            .into_values()
            .map(|mut category| {
                category
                    .classes
                    .sort_by(|a, b| alpha_cmp(&a.title, &b.title).then_with(|| a.id.cmp(&b.id)));
                category.extensions.sort_by(|a, b| a.id.cmp(&b.id));
                for class in &mut category.classes {
                    class.extensions.sort_by(|a, b| a.id.cmp(&b.id));
                }
                let disabled = !category.classes.is_empty()
                    && category.classes.iter().all(|class| class.disabled)
                    && category.extensions.is_empty();
                CategoryNode {
                    id: category.id,
                    title: category.title,
                    description: category.description,
                    disabled,
                    classes: category.classes,
                    extensions: category.extensions,
                }
            })
            .collect();
        out.sort_by(|a, b| alpha_cmp(&a.title, &b.title).then_with(|| a.id.cmp(&b.id)));
        Self { categories: out }
    }

    /// Flatten the tree in render/selection order (root excluded).
    pub fn rows(&self) -> Vec<NavRow> {
        let mut rows = Vec::new();
        for (category_index, category) in self.categories.iter().enumerate() {
            rows.push(NavRow {
                depth: 0,
                label: category.title.clone(),
                kind: NavRowKind::Category {
                    category: category_index,
                },
                disabled: category.disabled,
            });
            for leaf in category_leaves(category) {
                let label = category_leaf_label(category, &leaf);
                let (kind, disabled) = match leaf {
                    CategoryLeaf::Page { class, page } => (
                        NavRowKind::Page {
                            category: category_index,
                            class,
                            page,
                        },
                        category
                            .classes
                            .get(class)
                            .is_none_or(|class| class.disabled),
                    ),
                    CategoryLeaf::Class { class } => (
                        NavRowKind::Class {
                            category: category_index,
                            class,
                        },
                        category
                            .classes
                            .get(class)
                            .is_none_or(|class| class.disabled),
                    ),
                    CategoryLeaf::Extension { id } => {
                        (NavRowKind::Extension { id }, category.disabled)
                    }
                };
                rows.push(NavRow {
                    depth: 1,
                    label,
                    kind,
                    disabled,
                });
            }
        }
        rows
    }

    /// Look up a class node by id.
    pub fn class(&self, class: &str) -> Option<&ClassNode> {
        self.categories
            .iter()
            .flat_map(|category| category.classes.iter())
            .find(|node| node.id == class)
    }

    /// First page of a class.
    pub fn first_page(&self, class: &str) -> Option<&PageNode> {
        self.class(class).and_then(|node| node.pages.first())
    }

    /// Find a class and page pair.
    pub fn page(&self, class: &str, page: &str) -> Option<(&ClassNode, &PageNode)> {
        let class_node = self.class(class)?;
        let page_node = class_node.pages.iter().find(|node| node.id == page)?;
        Some((class_node, page_node))
    }

    /// Case-insensitive search across classes, pages and capabilities.
    pub fn search(&self, query: &str) -> Vec<SearchHit> {
        let query = query.trim().to_lowercase();
        let matches = |haystack: &str| query.is_empty() || haystack.to_lowercase().contains(&query);
        let mut hits = Vec::new();
        for category in &self.categories {
            for class in &category.classes {
                if class.disabled {
                    continue;
                }
                for page in &class.pages {
                    let haystack = format!(
                        "{} {} {} {}",
                        page.title, page.id, class.title, category.title
                    );
                    if matches(&haystack) {
                        hits.push(SearchHit::Page {
                            category: category.id.clone(),
                            class: class.id.clone(),
                            page: page.id.clone(),
                            title: page.title.clone(),
                            subtitle: format!("{} > {}", category.title, class.title),
                        });
                    }
                }
            }
            for class in &category.classes {
                if class.disabled {
                    continue;
                }
                let haystack = format!("{} {} {}", class.title, class.id, category.title);
                if matches(&haystack) {
                    hits.push(SearchHit::Class {
                        category: category.id.clone(),
                        class: class.id.clone(),
                        title: class.title.clone(),
                        subtitle: format!(
                            "{} - module {} v{}",
                            category.title, class.module, class.version
                        ),
                    });
                }
            }
            for class in &category.classes {
                if class.disabled {
                    continue;
                }
                for capability in &class.capabilities {
                    let haystack = format!(
                        "{} {} {} {}",
                        capability.id, capability.summary, class.title, category.title
                    );
                    if matches(&haystack) {
                        hits.push(SearchHit::Capability {
                            class: class.id.clone(),
                            capability: capability.id.clone(),
                            summary: capability.summary.clone(),
                            kind: capability.kind,
                        });
                    }
                }
                for extension in &class.extensions {
                    if matches(&extension.id) {
                        hits.push(SearchHit::Extension {
                            id: extension.id.clone(),
                        });
                    }
                }
            }
            if category.disabled {
                continue;
            }
            for extension in &category.extensions {
                if matches(&extension.id) {
                    hits.push(SearchHit::Extension {
                        id: extension.id.clone(),
                    });
                }
            }
        }
        hits
    }
}

#[cfg(test)]
#[path = "nav_ut.rs"]
mod tests;
