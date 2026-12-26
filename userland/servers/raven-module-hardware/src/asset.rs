// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Declared operator asset metadata, kept separate from observed CMDB facts.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use raven_setup::session::ValidationIssue;
use raven_setup::wire::{ErrorCode, ProtocolError};

/// Declared asset metadata fields in display order.
pub const ASSET_FIELDS: [&str; 7] = [
    "asset_tag",
    "owner",
    "location",
    "role",
    "environment",
    "support_until",
    "notes",
];

const ASSET_TAG_MAX: usize = 64;
const SHORT_MAX: usize = 128;
const ROLE_MAX: usize = 64;
const NOTES_MAX: usize = 1024;

/// Operator-maintained asset metadata stored outside observed inventory.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AssetMetadata {
    /// Physical or organizational asset tag.
    pub asset_tag: String,
    /// Responsible owner or team.
    pub owner: String,
    /// Physical location or site.
    pub location: String,
    /// Host role (server, workstation, router, lab, ...).
    pub role: String,
    /// Environment (production, staging, lab, ...).
    pub environment: String,
    /// Optional support/warranty end date (`YYYY-MM-DD`).
    pub support_until: String,
    /// Free-form operator notes.
    pub notes: String,
}

impl AssetMetadata {
    /// Normalize surrounding whitespace on operator text.
    #[must_use]
    pub fn normalized(&self) -> Self {
        Self {
            asset_tag: self.asset_tag.trim().to_owned(),
            owner: self.owner.trim().to_owned(),
            location: self.location.trim().to_owned(),
            role: self.role.trim().to_owned(),
            environment: self.environment.trim().to_owned(),
            support_until: self.support_until.trim().to_owned(),
            notes: self.notes.trim().to_owned(),
        }
    }

    /// Parse asset fields from a Setup draft object.
    pub fn from_draft(draft: &Value) -> Result<Self, ProtocolError> {
        let object = draft.as_object().ok_or_else(|| {
            ProtocolError::new(ErrorCode::Validation, "asset draft must be an object")
        })?;
        let field = |name: &str| -> Result<String, ProtocolError> {
            match object.get(name) {
                None | Some(Value::Null) => Ok(String::new()),
                Some(Value::String(value)) => Ok(value.clone()),
                Some(_) => Err(ProtocolError::new(
                    ErrorCode::Validation,
                    format!("asset field `{name}` must be text"),
                )),
            }
        };
        Ok(Self {
            asset_tag: field("asset_tag")?,
            owner: field("owner")?,
            location: field("location")?,
            role: field("role")?,
            environment: field("environment")?,
            support_until: field("support_until")?,
            notes: field("notes")?,
        }
        .normalized())
    }

    /// Serialize asset fields for the Setup persistent/draft state.
    #[must_use]
    pub fn to_value(&self) -> Value {
        let asset = self.normalized();
        json!({
            "asset_tag": asset.asset_tag,
            "owner": asset.owner,
            "location": asset.location,
            "role": asset.role,
            "environment": asset.environment,
            "support_until": asset.support_until,
            "notes": asset.notes,
        })
    }

    /// Validate every asset field, returning one issue per invalid field.
    #[must_use]
    pub fn validate_issues(&self) -> Vec<ValidationIssue> {
        let asset = self.normalized();
        let mut issues = Vec::new();
        validate_text(
            &asset.asset_tag,
            "asset_tag",
            "Asset tag",
            ASSET_TAG_MAX,
            false,
            &mut issues,
        );
        validate_text(
            &asset.owner,
            "owner",
            "Owner",
            SHORT_MAX,
            false,
            &mut issues,
        );
        validate_text(
            &asset.location,
            "location",
            "Location",
            SHORT_MAX,
            false,
            &mut issues,
        );
        validate_text(&asset.role, "role", "Role", ROLE_MAX, false, &mut issues);
        validate_text(
            &asset.environment,
            "environment",
            "Environment",
            SHORT_MAX,
            false,
            &mut issues,
        );
        if !asset.support_until.is_empty() && !valid_date(&asset.support_until) {
            issues.push(ValidationIssue {
                path: Some("support_until".to_owned()),
                code: Some("invalid_date".to_owned()),
                message: "Support until must be empty or a valid YYYY-MM-DD date".to_owned(),
            });
        }
        validate_text(&asset.notes, "notes", "Notes", NOTES_MAX, true, &mut issues);
        issues
    }

    /// Render the strict TOML asset file.
    pub fn render_toml(&self) -> Result<String, ProtocolError> {
        let file = AssetFile {
            asset: self.normalized(),
        };
        toml::to_string_pretty(&file).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Operation,
                format!("cannot encode CMDB asset metadata: {error}"),
            )
        })
    }

    /// Parse the strict TOML asset file.
    pub fn parse_toml(text: &str) -> Result<Self, ProtocolError> {
        let file: AssetFile = toml::from_str(text).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("invalid CMDB asset metadata: {error}"),
            )
        })?;
        Ok(file.asset.normalized())
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AssetFile {
    asset: AssetMetadata,
}

fn validate_text(
    value: &str,
    path: &str,
    label: &str,
    max: usize,
    multiline: bool,
    issues: &mut Vec<ValidationIssue>,
) {
    if value.chars().count() > max {
        issues.push(ValidationIssue {
            path: Some(path.to_owned()),
            code: Some("too_long".to_owned()),
            message: format!("{label} must be at most {max} characters"),
        });
        return;
    }
    let invalid = value.chars().any(|character| {
        character == '\0'
            || (character.is_control() && !(multiline && matches!(character, '\n' | '\r' | '\t')))
    });
    if invalid {
        issues.push(ValidationIssue {
            path: Some(path.to_owned()),
            code: Some("invalid_character".to_owned()),
            message: format!(
                "{label} must not contain control characters{}",
                if multiline {
                    " other than newlines and tabs"
                } else {
                    ""
                }
            ),
        });
    }
}

fn valid_date(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 10 || bytes.get(4) != Some(&b'-') || bytes.get(7) != Some(&b'-') {
        return false;
    }
    let parse = |range: std::ops::Range<usize>| -> Option<u32> {
        let part = value.get(range)?;
        if !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        part.parse().ok()
    };
    let (Some(year), Some(month), Some(day)) = (parse(0..4), parse(5..7), parse(8..10)) else {
        return false;
    };
    if !(1..=12).contains(&month) || day == 0 {
        return false;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    day <= max_day
}

#[cfg(test)]
#[path = "asset_ut.rs"]
mod tests;
