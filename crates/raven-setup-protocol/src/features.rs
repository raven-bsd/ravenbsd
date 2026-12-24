// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Minor-version feature advertisement and required-feature checking (A10).
//!
//! Feature flags are language-independent strings advertised in the `hello` exchange. A
//! frontend sends optional `client_features`; a server returns optional `features`. Unknown
//! optional feature names are ignored. A required feature that is absent fails closed with
//! [`ErrorCode::Proto`].

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::error::{ErrorCode, ProtocolError};

/// A set of protocol feature names serialized as a JSON array of strings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FeatureSet(BTreeSet<String>);

impl FeatureSet {
    /// Construct an empty feature set.
    pub fn new() -> Self {
        Self(BTreeSet::new())
    }

    /// Insert a feature name.
    pub fn insert(&mut self, feature: impl Into<String>) -> bool {
        self.0.insert(feature.into())
    }

    /// Whether the set contains `feature`.
    pub fn contains(&self, feature: &str) -> bool {
        self.0.contains(feature)
    }

    /// Number of advertised features.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether no features are advertised.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Iterate advertised feature names in deterministic order.
    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }

    /// Return the features in `required` that are not advertised.
    pub fn missing(&self, required: &FeatureSet) -> FeatureSet {
        required
            .0
            .difference(&self.0)
            .cloned()
            .collect::<BTreeSet<String>>()
            .into_iter()
            .collect()
    }

    /// Fail closed unless every feature in `required` is advertised.
    pub fn require_all(&self, required: &FeatureSet) -> Result<(), ProtocolError> {
        let missing = self.missing(required);
        if missing.is_empty() {
            Ok(())
        } else {
            Err(missing_features_error(&missing))
        }
    }
}

impl FromIterator<String> for FeatureSet {
    fn from_iter<I: IntoIterator<Item = String>>(iter: I) -> Self {
        Self(iter.into_iter().collect())
    }
}

impl<'a> FromIterator<&'a str> for FeatureSet {
    fn from_iter<I: IntoIterator<Item = &'a str>>(iter: I) -> Self {
        Self(iter.into_iter().map(str::to_owned).collect())
    }
}

impl IntoIterator for FeatureSet {
    type Item = String;
    type IntoIter = std::collections::btree_set::IntoIter<String>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl<'a> IntoIterator for &'a FeatureSet {
    type Item = &'a String;
    type IntoIter = std::collections::btree_set::Iter<'a, String>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

/// Internal helper for callers that need to construct the standard missing-feature error.
pub(crate) fn missing_features_error(missing: &FeatureSet) -> ProtocolError {
    let list: Vec<&str> = missing.iter().collect();
    ProtocolError::new(
        ErrorCode::Proto,
        format!(
            "required protocol features are not advertised: {}",
            list.join(", ")
        ),
    )
    .with_details(serde_json::json!({ "missing_features": list }))
}

#[cfg(test)]
#[path = "features_ut.rs"]
mod tests;
