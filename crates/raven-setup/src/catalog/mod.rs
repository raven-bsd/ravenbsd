// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Discovery, class descriptors, capability schemas and module lifecycle messages.

mod categories;
mod descriptor;
mod discovery;
mod lifecycle;
mod schema;

pub use categories::{
    CATEGORIES, CategoryDescriptor, MISC_CATEGORY, MISC_CATEGORY_ID, category_descriptor,
};
pub use descriptor::{
    CapabilityDescriptor, CapabilityKind, ClassDescriptor, CliCommandDescriptor,
    ConfigurationDescriptor, ConfirmedCommitDescriptor, DescribeParams, PageDescriptor,
};
pub use discovery::{
    Catalog, ExtensionSummary, ModuleKind, ModuleState, ModuleSummary, Navigation,
};
pub use lifecycle::{HealthParams, HealthResult, LifecycleResult, ModuleHealth, ModuleParams};
pub use schema::{CapabilityAction, SchemaParams, SchemaResult};
