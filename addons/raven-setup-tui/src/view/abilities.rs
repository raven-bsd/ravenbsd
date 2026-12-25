// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Generic, versioned ability metadata for interactive tables.
//!
//! The same `x-setup-abilities` extension is consumed by the TUI renderer and can be
//! interpreted by another GUI to reconstruct row selection, checkbox columns, toggle
//! bindings, inspect queries and apply/discard labels.

use raven_setup::sdk::view::ABILITIES_EXTENSION;
use raven_setup::session::ViewNode;
use serde_json::{Map, Value, json};

use crate::view::ResultFormat;

/// Parsed ability metadata from one table/list node.
#[derive(Clone, Debug, PartialEq)]
pub struct Abilities {
    pub version: u64,
    pub kind: String,
    pub row_key: RowKey,
    pub selected: Option<String>,
    pub columns: Vec<AbilityColumn>,
    pub keys: AbilityKeys,
    pub inspect: Option<AbilityInspect>,
    pub apply_label: String,
    pub discard_label: String,
}

impl Abilities {
    /// Parse the extension from a view node.
    pub fn from_node(node: &ViewNode) -> Option<Self> {
        let value = node.extensions.get(ABILITIES_EXTENSION)?;
        let object = value.as_object()?;
        let row_key = object.get("row_key").and_then(Value::as_object)?;
        let row_key = RowKey {
            column: row_key.get("column").and_then(Value::as_u64).unwrap_or(0) as usize,
            argument: row_key
                .get("argument")
                .and_then(Value::as_str)
                .unwrap_or("name")
                .to_owned(),
        };
        let columns = object
            .get("columns")?
            .as_array()?
            .iter()
            .filter_map(parse_column)
            .collect::<Vec<_>>();
        if columns.is_empty() {
            return None;
        }
        let keys = object
            .get("keys")
            .and_then(Value::as_object)
            .map(parse_keys)
            .unwrap_or_default();
        let selected = object.get("selected").map(|value| match value {
            Value::String(text) => text.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        });
        let inspect = object.get("inspect").and_then(|value| {
            let inspect = value.as_object()?;
            Some(AbilityInspect {
                capability: inspect.get("capability")?.as_str()?.to_owned(),
                argument: inspect
                    .get("argument")
                    .and_then(Value::as_str)
                    .unwrap_or("name")
                    .to_owned(),
                format: inspect
                    .get("format")
                    .and_then(Value::as_str)
                    .and_then(ResultFormat::parse)
                    .unwrap_or_default(),
            })
        });
        let label = |key: &str, default: &str| {
            object
                .get(key)
                .and_then(|value| value.get("label"))
                .and_then(Value::as_str)
                .unwrap_or(default)
                .to_owned()
        };
        Some(Self {
            version: object.get("version").and_then(Value::as_u64).unwrap_or(1),
            kind: object
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("checkbox-table")
                .to_owned(),
            row_key,
            selected,
            columns,
            keys,
            inspect,
            apply_label: label("apply", "Apply"),
            discard_label: label("discard", "Discard"),
        })
    }

    /// Column indices that can receive left/right focus.
    pub fn focusable_columns(&self) -> Vec<usize> {
        self.columns
            .iter()
            .enumerate()
            .filter(|(_, column)| column.focusable)
            .map(|(index, _)| index)
            .collect()
    }

    /// Focusable column at a stored focus index.
    pub fn focused_column(&self, focus_index: usize) -> Option<usize> {
        let columns = self.focusable_columns();
        if columns.is_empty() {
            return None;
        }
        columns.get(focus_index.min(columns.len() - 1)).copied()
    }

    /// Checkbox column at an index, when present.
    pub fn checkbox_column(&self, index: usize) -> Option<&AbilityColumn> {
        self.columns
            .get(index)
            .filter(|column| column.kind == AbilityColumnKind::Checkbox)
    }
}

/// Row identity column and capability argument.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowKey {
    pub column: usize,
    pub argument: String,
}

/// Column presentation kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbilityColumnKind {
    Text,
    Checkbox,
}

/// One column definition in the interactive table.
#[derive(Clone, Debug, PartialEq)]
pub struct AbilityColumn {
    pub id: String,
    pub label: String,
    pub kind: AbilityColumnKind,
    pub focusable: bool,
    pub on_tone: String,
    pub off_tone: String,
    pub toggle: Option<AbilityToggle>,
}

/// Capability binding invoked when a checkbox is toggled.
#[derive(Clone, Debug, PartialEq)]
pub struct AbilityToggle {
    pub capability: String,
    pub arguments: Map<String, Value>,
}

impl AbilityToggle {
    /// Resolve `@row.key` and `@toggled` placeholders.
    pub fn resolve(&self, row_key: &str, toggled: bool) -> Value {
        resolve_value(&Value::Object(self.arguments.clone()), row_key, toggled)
    }
}

fn resolve_value(value: &Value, row_key: &str, toggled: bool) -> Value {
    match value {
        Value::String(text) if text == "@row.key" => json!(row_key),
        Value::String(text) if text == "@toggled" || text == "@value" => json!(toggled),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| resolve_value(item, row_key, toggled))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, item)| (key.clone(), resolve_value(item, row_key, toggled)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Keyboard hint metadata for other frontends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbilityKeys {
    pub row_previous: String,
    pub row_next: String,
    pub column_previous: String,
    pub column_next: String,
    pub toggle: String,
    pub inspect: String,
}

impl Default for AbilityKeys {
    fn default() -> Self {
        Self {
            row_previous: "up".to_owned(),
            row_next: "down".to_owned(),
            column_previous: "left".to_owned(),
            column_next: "right".to_owned(),
            toggle: "space".to_owned(),
            inspect: "enter".to_owned(),
        }
    }
}

/// Query opened by Enter on the selected row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbilityInspect {
    pub capability: String,
    pub argument: String,
    pub format: ResultFormat,
}

fn parse_column(value: &Value) -> Option<AbilityColumn> {
    let column = value.as_object()?;
    let id = column.get("id")?.as_str()?.to_owned();
    let label = column
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or(&id)
        .to_owned();
    let kind = match column.get("kind").and_then(Value::as_str) {
        Some("checkbox") => AbilityColumnKind::Checkbox,
        _ => AbilityColumnKind::Text,
    };
    let toggle = column.get("toggle").and_then(|value| {
        let toggle = value.as_object()?;
        Some(AbilityToggle {
            capability: toggle.get("capability")?.as_str()?.to_owned(),
            arguments: toggle
                .get("arguments")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default(),
        })
    });
    let focusable = column
        .get("focusable")
        .and_then(Value::as_bool)
        .unwrap_or(kind == AbilityColumnKind::Checkbox);
    Some(AbilityColumn {
        id,
        label,
        kind,
        focusable,
        on_tone: column
            .get("on_tone")
            .and_then(Value::as_str)
            .unwrap_or("success")
            .to_owned(),
        off_tone: column
            .get("off_tone")
            .and_then(Value::as_str)
            .unwrap_or("error")
            .to_owned(),
        toggle,
    })
}

fn parse_keys(value: &Map<String, Value>) -> AbilityKeys {
    let get = |key: &str, default: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or(default)
            .to_owned()
    };
    AbilityKeys {
        row_previous: get("row_previous", "up"),
        row_next: get("row_next", "down"),
        column_previous: get("column_previous", "left"),
        column_next: get("column_next", "right"),
        toggle: get("toggle", "space"),
        inspect: get("inspect", "enter"),
    }
}
