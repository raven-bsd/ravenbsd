// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The native `errno` namespace is the FreeBSD set and its numbers are collision-free.
//!
//! FreeBSD `sys/sys/errno.h` @133344405f532bd54ff3629a77d4c4e062f01fdb defines the donor
//! aliases `EWOULDBLOCK` = `EAGAIN` (35) and `ENOTSUP` = `EOPNOTSUPP` (45) and no other
//! shared value. A duplicate value that is not one of those donor aliases makes every
//! `switch` over `errno` (libstdc++ `system_error.cc`, the rump errno translation) see
//! two case labels for one number.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// FreeBSD donor aliases: the only duplicate values the native namespace may contain.
const DONOR_ALIASES: [(&str, &str); 2] = [("EAGAIN", "EWOULDBLOCK"), ("EOPNOTSUPP", "ENOTSUP")];

/// FreeBSD donor `ELAST`; the native error range is 1..=97.
const NATIVE_RANGE: std::ops::RangeInclusive<i32> = 1..=97;

fn repo_root() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../.."))
}

fn read(relative: &str) -> String {
    let path = repo_root().join(relative);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
}

/// Parse `#define NAME NUMBER` rows from the generated C header.
fn parse_header(text: &str) -> BTreeMap<String, i32> {
    let mut rows = BTreeMap::new();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("#define ") else {
            continue;
        };
        let Some((name, value)) = rest.split_once(' ') else {
            continue;
        };
        if !name.starts_with('E')
            || !name.chars().all(|character| {
                character.is_ascii_uppercase() || character == '_' || character.is_ascii_digit()
            })
        {
            continue;
        }
        let Ok(value) = value.trim().parse::<i32>() else {
            continue;
        };
        rows.insert(name.to_string(), value);
    }
    rows
}

/// Parse `pub const NAME: i32 = NUMBER;` rows from the generated Rust table.
fn parse_rust(text: &str) -> BTreeMap<String, i32> {
    let mut rows = BTreeMap::new();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("pub const ") else {
            continue;
        };
        let Some((name, tail)) = rest.split_once(": i32 = ") else {
            continue;
        };
        let Some(value) = tail.strip_suffix(';') else {
            continue;
        };
        let Ok(value) = value.parse::<i32>() else {
            continue;
        };
        rows.insert(name.to_string(), value);
    }
    rows
}

#[test]
fn native_errno_values_are_unique_or_documented_aliases() {
    let header = parse_header(&read("libc/ravenlibc/abi/generated/include/bits/errno.h"));
    let rust = parse_rust(&read(
        "libc/ravenlibc/crates/raven-libc-abi/src/generated/errno.rs",
    ));
    assert_eq!(
        header, rust,
        "the generated C header and the generated Rust table disagree"
    );
    assert!(!header.is_empty(), "the generated errno table is empty");

    let values: BTreeSet<i32> = header.values().copied().collect();
    for value in NATIVE_RANGE {
        assert!(
            values.contains(&value),
            "FreeBSD native errno {value} is missing from the generated table"
        );
    }
    for (name, value) in &header {
        assert!(
            NATIVE_RANGE.contains(value),
            "{name} = {value} is outside the FreeBSD native range"
        );
    }

    let mut names_by_value: BTreeMap<i32, Vec<&str>> = BTreeMap::new();
    for (name, value) in &header {
        names_by_value
            .entry(*value)
            .or_default()
            .push(name.as_str());
    }
    let mut violations = Vec::new();
    for (value, names) in &names_by_value {
        if names.len() < 2 {
            continue;
        }
        let documented = DONOR_ALIASES.iter().any(|(first, second)| {
            names.len() == 2 && names.contains(first) && names.contains(second)
        });
        if !documented {
            violations.push(format!("value {value} is shared by {names:?}"));
        }
    }
    assert!(
        violations.is_empty(),
        "the FreeBSD donor only aliases EAGAIN/EWOULDBLOCK and EOPNOTSUPP/ENOTSUP, but: {}",
        violations.join("; ")
    );
}
