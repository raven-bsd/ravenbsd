// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Presentation-neutral table data shared by the renderer and input handling.

use raven_setup::session::ViewNode;
use serde_json::Value;

/// One table cell with an optional semantic tone (`success`, `warning`, `error`, `muted`,
/// `accent`, or `info`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableCell {
    pub text: String,
    pub tone: Option<String>,
    pub checked: Option<bool>,
}

impl TableCell {
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: None,
            checked: None,
        }
    }
}

/// Parsed table headers and data rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableData {
    pub headers: Vec<TableCell>,
    pub rows: Vec<Vec<TableCell>>,
}

fn scalar_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn parse_cell(value: &Value) -> TableCell {
    match value {
        Value::Object(map) => {
            let text = map
                .get("text")
                .or_else(|| map.get("label"))
                .or_else(|| map.get("value"))
                .map(scalar_text)
                .unwrap_or_default();
            let tone = map.get("tone").and_then(Value::as_str).map(str::to_owned);
            let checked = map.get("checked").and_then(Value::as_bool);
            TableCell {
                text,
                tone,
                checked,
            }
        }
        other => TableCell::plain(scalar_text(other)),
    }
}

/// Parse an array/object view node value into a table.
pub fn table_data(node: &ViewNode) -> TableData {
    let Some(Value::Array(items)) = &node.value else {
        return TableData::default();
    };
    let mut rows: Vec<Vec<TableCell>> = Vec::new();
    let mut headers: Vec<TableCell> = Vec::new();
    for item in items {
        match item {
            Value::Array(cells) => rows.push(cells.iter().map(parse_cell).collect()),
            Value::Object(map) => {
                if headers.is_empty() {
                    headers = map
                        .keys()
                        .map(|key| TableCell::plain(key.clone()))
                        .collect();
                }
                rows.push(
                    headers
                        .iter()
                        .map(|header| {
                            map.get(&header.text)
                                .map(parse_cell)
                                .unwrap_or_else(|| TableCell::plain(""))
                        })
                        .collect(),
                );
            }
            other => rows.push(vec![parse_cell(other)]),
        }
    }
    if headers.is_empty()
        && rows.len() > 1
        && rows.first().is_some_and(|row| {
            row.iter()
                .any(|cell| !cell.text.chars().all(|c| c.is_ascii_digit()))
        })
    {
        headers = rows.remove(0);
    }
    TableData { headers, rows }
}

/// Key column text for a data row.
pub fn row_key(data: &TableData, row: usize, key_column: usize) -> Option<String> {
    data.rows
        .get(row)?
        .get(key_column)
        .map(|cell| cell.text.clone())
}
