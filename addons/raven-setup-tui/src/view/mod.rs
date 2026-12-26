// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Declarative view negotiation and generic form models.

mod abilities;
mod data;
mod features;
mod form;

pub use abilities::{
    Abilities, AbilityColumn, AbilityColumnKind, AbilityInspect, AbilityKeys, AbilityToggle, RowKey,
};
pub use data::{TableCell, TableData, row_key, table_data};
pub use features::{ClientCapabilities, view_kind_feature};
pub use form::{
    ABILITIES_EXTENSION, APPLY_ACTION_EXTENSION, BINDING_EXTENSION, DELETE_EXTENSION,
    DIALOG_CANCEL_EXTENSION, DROPDOWN_EXTENSION, DROPDOWN_FEATURE, EPHEMERAL_EXTENSION,
    FieldBinding, FieldControl, FieldValue, FormField, IMMEDIATE_ACTION_EXTENSION,
    INLINE_ACTION_EXTENSION, OPTIONS_EXTENSION, OptionsBinding, PICKER_EXTENSION, PickerBinding,
    RESULT_FORMAT_EXTENSION, ResultFormat, SELECTION_EXTENSION, SPACING_EXTENSION, SchemaField,
    SchemaForm, SchemaKind, SelectionBinding, TABLE_FILL_EXTENSION, TABS_EXTENSION, TONE_EXTENSION,
    validate_json_value,
};
