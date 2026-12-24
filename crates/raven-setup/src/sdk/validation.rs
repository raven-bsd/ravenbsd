// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Capability argument validation against the supported JSON Schema subset.

use serde_json::{Value, json};

use crate::wire::{ErrorCode, ProtocolError};

const MAX_DEPTH: usize = 64;

const TYPE_NAMES: &[&str] = &[
    "object", "array", "string", "integer", "number", "boolean", "null",
];

const VALIDATION_KEYWORDS: &[&str] = &[
    "type",
    "properties",
    "required",
    "additionalProperties",
    "items",
    "enum",
    "const",
    "minLength",
    "maxLength",
    "minimum",
    "maximum",
    "minItems",
    "maxItems",
    "minProperties",
    "maxProperties",
];

const ANNOTATION_KEYWORDS: &[&str] = &[
    "title",
    "description",
    "default",
    "examples",
    "$schema",
    "$id",
];

/// Validate a capability argument value against its JSON Schema.
pub fn validate_arguments(schema: &Value, arguments: &Value) -> Result<(), ProtocolError> {
    validate_schema(schema)?;
    let mut violations = Vec::new();
    validate_value(schema, arguments, "$", 0, &mut violations);
    if violations.is_empty() {
        Ok(())
    } else {
        let summary = violations.join("; ");
        Err(usage(format!(
            "arguments do not match capability schema: {summary}"
        ))
        .with_details(json!({ "violations": violations })))
    }
}

/// Validate the supported JSON Schema document itself, failing closed on unknown keywords.
pub fn validate_schema(schema: &Value) -> Result<(), ProtocolError> {
    validate_schema_at(schema, "$", 0)
}

fn validate_schema_at(schema: &Value, path: &str, depth: usize) -> Result<(), ProtocolError> {
    if depth > MAX_DEPTH {
        return Err(usage(format!("schema nesting exceeds limit at {path}")));
    }
    let object = schema
        .as_object()
        .ok_or_else(|| usage(format!("schema at {path} must be a JSON object")))?;

    for key in object.keys() {
        if key.starts_with("x-")
            || VALIDATION_KEYWORDS.contains(&key.as_str())
            || ANNOTATION_KEYWORDS.contains(&key.as_str())
        {
            continue;
        }
        return Err(usage(format!(
            "unsupported schema keyword `{key}` at {path}"
        )));
    }

    if let Some(type_spec) = object.get("type") {
        validate_type_spec(type_spec, path)?;
    }
    if let Some(properties) = object.get("properties") {
        let properties = properties
            .as_object()
            .ok_or_else(|| usage(format!("`properties` at {path} must be an object")))?;
        for (name, child) in properties {
            validate_schema_at(child, &format!("{path}.properties.{name}"), depth + 1)?;
        }
    }
    if let Some(required) = object.get("required") {
        let required = required
            .as_array()
            .ok_or_else(|| usage(format!("`required` at {path} must be an array")))?;
        for item in required {
            if !item.is_string() {
                return Err(usage(format!(
                    "`required` entries at {path} must be strings"
                )));
            }
        }
    }
    if let Some(additional) = object.get("additionalProperties") {
        match additional {
            Value::Bool(_) => {}
            Value::Object(_) => {
                validate_schema_at(
                    additional,
                    &format!("{path}.additionalProperties"),
                    depth + 1,
                )?;
            }
            _ => {
                return Err(usage(format!(
                    "`additionalProperties` at {path} must be boolean or schema"
                )));
            }
        }
    }
    if let Some(items) = object.get("items") {
        if !items.is_object() {
            return Err(usage(format!("`items` at {path} must be a schema object")));
        }
        validate_schema_at(items, &format!("{path}.items"), depth + 1)?;
    }
    if let Some(values) = object.get("enum") {
        let values = values
            .as_array()
            .ok_or_else(|| usage(format!("`enum` at {path} must be an array")))?;
        if values.is_empty() {
            return Err(usage(format!("`enum` at {path} must not be empty")));
        }
    }
    for keyword in ["minimum", "maximum"] {
        if let Some(value) = object.get(keyword)
            && value.as_f64().is_none()
        {
            return Err(usage(format!("`{keyword}` at {path} must be a number")));
        }
    }
    for keyword in [
        "minLength",
        "maxLength",
        "minItems",
        "maxItems",
        "minProperties",
        "maxProperties",
    ] {
        if let Some(value) = object.get(keyword)
            && value.as_u64().is_none()
        {
            return Err(usage(format!(
                "`{keyword}` at {path} must be a non-negative integer"
            )));
        }
    }
    Ok(())
}

fn validate_type_spec(type_spec: &Value, path: &str) -> Result<(), ProtocolError> {
    match type_spec {
        Value::String(name) => validate_type_name(name, path),
        Value::Array(names) => {
            if names.is_empty() {
                return Err(usage(format!("`type` array at {path} must not be empty")));
            }
            for name in names {
                let name = name
                    .as_str()
                    .ok_or_else(|| usage(format!("`type` entries at {path} must be strings")))?;
                validate_type_name(name, path)?;
            }
            Ok(())
        }
        _ => Err(usage(format!(
            "`type` at {path} must be a string or array of strings"
        ))),
    }
}

fn validate_type_name(name: &str, path: &str) -> Result<(), ProtocolError> {
    if TYPE_NAMES.contains(&name) {
        Ok(())
    } else {
        Err(usage(format!("unknown schema type `{name}` at {path}")))
    }
}

fn validate_value(
    schema: &Value,
    value: &Value,
    path: &str,
    depth: usize,
    violations: &mut Vec<String>,
) {
    if depth > MAX_DEPTH {
        violations.push(format!("{path}: schema nesting exceeds limit"));
        return;
    }
    let Some(object) = schema.as_object() else {
        return;
    };

    if let Some(type_spec) = object.get("type")
        && !matches_type(type_spec, value)
    {
        violations.push(format!(
            "{path}: expected type {type_spec}, got {}",
            value_type_name(value)
        ));
        return;
    }
    if let Some(values) = object.get("enum").and_then(Value::as_array)
        && !values.iter().any(|candidate| candidate == value)
    {
        violations.push(format!(
            "{path}: value is not one of the allowed enum values"
        ));
    }
    if let Some(constant) = object.get("const")
        && value != constant
    {
        violations.push(format!("{path}: value does not match const"));
    }
    if let Some(number) = value.as_f64() {
        if let Some(minimum) = object.get("minimum").and_then(Value::as_f64)
            && number < minimum
        {
            violations.push(format!("{path}: value is below minimum {minimum}"));
        }
        if let Some(maximum) = object.get("maximum").and_then(Value::as_f64)
            && number > maximum
        {
            violations.push(format!("{path}: value is above maximum {maximum}"));
        }
    }
    if let Some(text) = value.as_str() {
        let length = text.chars().count() as u64;
        if let Some(minimum) = object.get("minLength").and_then(Value::as_u64)
            && length < minimum
        {
            violations.push(format!("{path}: string is shorter than {minimum}"));
        }
        if let Some(maximum) = object.get("maxLength").and_then(Value::as_u64)
            && length > maximum
        {
            violations.push(format!("{path}: string is longer than {maximum}"));
        }
    }
    if let Some(array) = value.as_array() {
        if let Some(minimum) = object.get("minItems").and_then(Value::as_u64)
            && (array.len() as u64) < minimum
        {
            violations.push(format!("{path}: array has fewer than {minimum} items"));
        }
        if let Some(maximum) = object.get("maxItems").and_then(Value::as_u64)
            && (array.len() as u64) > maximum
        {
            violations.push(format!("{path}: array has more than {maximum} items"));
        }
        if let Some(items) = object.get("items") {
            for (index, item) in array.iter().enumerate() {
                validate_value(
                    items,
                    item,
                    &format!("{path}[{index}]"),
                    depth + 1,
                    violations,
                );
            }
        }
    }
    if let Some(map) = value.as_object() {
        if let Some(minimum) = object.get("minProperties").and_then(Value::as_u64)
            && (map.len() as u64) < minimum
        {
            violations.push(format!(
                "{path}: object has fewer than {minimum} properties"
            ));
        }
        if let Some(maximum) = object.get("maxProperties").and_then(Value::as_u64)
            && (map.len() as u64) > maximum
        {
            violations.push(format!("{path}: object has more than {maximum} properties"));
        }
        if let Some(required) = object.get("required").and_then(Value::as_array) {
            for name in required {
                if let Some(name) = name.as_str()
                    && !map.contains_key(name)
                {
                    violations.push(format!("{path}.{name}: missing required property `{name}`"));
                }
            }
        }
        let properties = object.get("properties").and_then(Value::as_object);
        if let Some(properties) = properties {
            for (name, child) in properties {
                if let Some(value) = map.get(name) {
                    validate_value(
                        child,
                        value,
                        &format!("{path}.{name}"),
                        depth + 1,
                        violations,
                    );
                }
            }
        }
        for (name, value) in map {
            if properties.is_some_and(|properties| properties.contains_key(name)) {
                continue;
            }
            match object.get("additionalProperties") {
                Some(Value::Bool(false)) => {
                    violations.push(format!("{path}.{name}: additional property is not allowed"));
                }
                Some(Value::Object(_)) => {
                    if let Some(additional) = object.get("additionalProperties") {
                        validate_value(
                            additional,
                            value,
                            &format!("{path}.{name}"),
                            depth + 1,
                            violations,
                        );
                    }
                }
                _ => {}
            }
        }
    }
}

fn matches_type(type_spec: &Value, value: &Value) -> bool {
    match type_spec {
        Value::String(name) => matches_type_name(name, value),
        Value::Array(names) => names
            .iter()
            .filter_map(Value::as_str)
            .any(|name| matches_type_name(name, value)),
        _ => false,
    }
}

fn matches_type_name(name: &str, value: &Value) -> bool {
    match name {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "number" => value.is_number(),
        "integer" => value.as_number().is_some_and(|number| {
            number.is_i64()
                || number.is_u64()
                || number.as_f64().is_some_and(|value| value.fract() == 0.0)
        }),
        _ => false,
    }
}

fn value_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn usage(message: impl Into<String>) -> ProtocolError {
    ProtocolError::new(ErrorCode::Usage, message)
}

#[cfg(test)]
#[path = "validation_ut.rs"]
mod tests;
