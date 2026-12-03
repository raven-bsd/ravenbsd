// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Write a verified release set into the `world.toml` freeze.
//!
//! The `fetch` step is the only writer of the frozen fields: it downloads an official release,
//! computes its SHA-256 and records the version, URL, hash and tarball in the package row while
//! preserving the rest of the 200-row list (comments, order and every untouched row).

use std::collections::BTreeMap;

use anyhow::{Result, bail};

/// One verified release to write into a package row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Frozen {
    /// Frozen version.
    pub version: String,
    /// Official source URL.
    pub url: String,
    /// SHA-256 of the archive.
    pub sha256: String,
    /// Archive file name.
    pub tarball: String,
}

/// Rewrite the frozen fields of the named rows and set `freeze = "frozen"`.
///
/// # Errors
/// A missing package block for a named release. Rows not named are left untouched.
pub fn apply(text: &str, entries: &BTreeMap<String, Frozen>) -> Result<String> {
    let mut parts = text.split("[[package]]\n");
    let preamble = parts.next().unwrap_or_default();
    let frozen_preamble = if preamble.contains("freeze = \"frozen\"") {
        preamble.to_string()
    } else if preamble.contains("freeze = \"pending\"") {
        preamble.replace("freeze = \"pending\"", "freeze = \"frozen\"")
    } else {
        bail!("world list has no freeze line")
    };
    let mut out = frozen_preamble;
    let mut seen = std::collections::BTreeSet::new();
    for block in parts {
        let name = block
            .lines()
            .find_map(|line| line.strip_prefix("name = \""))
            .and_then(|rest| rest.strip_suffix('"'));
        let Some(name) = name else {
            bail!("a package block has no name");
        };
        let Some(frozen) = entries.get(name) else {
            out.push_str("[[package]]\n");
            out.push_str(block);
            continue;
        };
        seen.insert(name.to_string());
        let mut row = String::new();
        for line in block.lines() {
            let key = line.split_once('=').map(|(key, _)| key.trim());
            match key {
                Some("version") => row.push_str(&format!("version = \"{}\"\n", frozen.version)),
                Some("url") => row.push_str(&format!("url = \"{}\"\n", frozen.url)),
                Some("sha256") => row.push_str(&format!("sha256 = \"{}\"\n", frozen.sha256)),
                Some("tarball") => {
                    row.push_str(&format!("tarball = \"{}\"\n", frozen.tarball));
                }
                _ => {
                    row.push_str(line);
                    row.push('\n');
                }
            }
        }
        out.push_str("[[package]]\n");
        out.push_str(&row);
    }
    let missing: Vec<&String> = entries
        .keys()
        .filter(|name| !seen.contains(*name))
        .collect();
    if !missing.is_empty() {
        bail!(
            "rows not found for: {}",
            missing
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    Ok(out)
}

#[cfg(test)]
#[path = "freeze_ut.rs"]
mod tests;
