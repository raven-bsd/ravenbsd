// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Declarative view negotiation and generic form models.

mod features;
mod form;

pub use features::{ClientCapabilities, view_kind_feature};
pub use form::{
    BINDING_EXTENSION, FieldBinding, FieldControl, FieldValue, FormField, OPTIONS_EXTENSION,
    OptionsBinding, SchemaField, SchemaForm, SchemaKind, validate_json_value,
};
