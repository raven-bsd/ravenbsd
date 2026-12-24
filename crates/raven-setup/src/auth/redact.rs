// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Secret redaction for plan/report/audit/journal payloads.

use serde_json::Value;

use crate::wire::ProtocolError;

/// Redact secret-bearing object keys recursively. Keys matching common secret names are replaced
/// with `"<redacted>"`; arrays and nested objects are traversed.
pub fn redact_sensitive(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (key, child) in map {
                if is_secret_key(key) {
                    out.insert(key.clone(), Value::String("<redacted>".to_owned()));
                } else {
                    out.insert(key.clone(), redact_sensitive(child));
                }
            }
            Value::Object(out)
        }
        Value::Array(values) => Value::Array(values.iter().map(redact_sensitive).collect()),
        other => other.clone(),
    }
}

/// Return a copy of an error with secret-bearing details redacted.
pub fn redact_error(error: &ProtocolError) -> ProtocolError {
    let mut redacted = error.clone();
    if let Some(details) = &redacted.details {
        redacted.details = Some(redact_sensitive(details));
    }
    redacted
}

fn is_secret_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    ["secret", "password", "passwd", "passphrase", "credential"]
        .iter()
        .any(|needle| lower.contains(needle))
}

#[cfg(test)]
#[path = "redact_ut.rs"]
mod tests;
