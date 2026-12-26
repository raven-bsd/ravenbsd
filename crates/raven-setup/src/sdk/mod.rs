// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Module SDK helpers: manifest parsing, descriptors, validation, views and dispatch.
//!
//! These helpers live inside `raven-setup` and depend on the protocol domains; protocol modules
//! never depend on the SDK or engine internals. Executable modules live outside this crate and
//! use [`server`] for line-delimited JSON IPC.

pub mod descriptor;
pub mod dispatch;
pub mod manifest;
pub mod server;
pub mod validation;
pub mod view;

pub use descriptor::{DescriptorBuilder, validate_capability, validate_class_descriptor};
pub use dispatch::{CapabilityHandler, Dispatcher};
pub use manifest::{
    ManifestCapability, ManifestDependency, ManifestPage, ModuleManifest, PackagingMetadata,
};
pub use server::{ModuleRequest, ModuleResponse, ModuleServer, serve, serve_stream};
pub use validation::{validate_arguments, validate_schema};
pub use view::{
    ABILITIES_EXTENSION, APPLY_ACTION_EXTENSION, BINDING_EXTENSION, CHOICE_LIST_EXTENSION,
    CHOICE_LIST_FEATURE, DELETE_EXTENSION, DIALOG_CANCEL_EXTENSION, DROPDOWN_EXTENSION,
    DROPDOWN_FEATURE, EPHEMERAL_EXTENSION, IMMEDIATE_ACTION_EXTENSION, INLINE_ACTION_EXTENSION,
    OPTIONS_EXTENSION, PICKER_EXTENSION, RESULT_FORMAT_EXTENSION, SELECTION_EXTENSION,
    SPACING_EXTENSION, TABLE_FILL_EXTENSION, TABS_EXTENSION, TONE_EXTENSION, ViewBuilder,
    action_node, apply_node, section_node, text_node, validate_abilities, validate_view,
};

pub(crate) fn is_valid_name(value: &str) -> bool {
    let mut characters = value.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    (first.is_ascii_alphanumeric())
        && characters.all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-' | '/')
        })
}
