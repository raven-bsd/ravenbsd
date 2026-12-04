// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Tests for the world freeze writer.

use super::*;

const WORLD: &str = "schema = 1\nfreeze = \"pending\"\n# keep me\n[[package]]\nn = 1\ntier = 1\nname = \"zlib\"\nbuild = \"cf\"\nstresses = \"x\"\nversion = \"PLACEHOLDER\"\nurl = \"PLACEHOLDER\"\nsha256 = \"PLACEHOLDER\"\ntarball = \"PLACEHOLDER\"\n\n[[package]]\nn = 2\ntier = 1\nname = \"lua\"\nbuild = \"mk\"\nstresses = \"x\"\nversion = \"PLACEHOLDER\"\nurl = \"PLACEHOLDER\"\nsha256 = \"PLACEHOLDER\"\ntarball = \"PLACEHOLDER\"\n";

fn frozen() -> BTreeMap<String, Frozen> {
    let mut entries = BTreeMap::new();
    entries.insert(
        "zlib".to_string(),
        Frozen {
            version: "1.3.1".to_string(),
            url: "https://example.invalid/zlib-1.3.1.tar.gz".to_string(),
            sha256: "abc".to_string(),
            tarball: "zlib-1.3.1.tar.gz".to_string(),
        },
    );
    entries
}

#[test]
fn applies_the_named_row_and_leaves_the_other_alone() {
    let out = apply(WORLD, &frozen()).expect("applied");
    assert!(out.contains("freeze = \"frozen\""));
    assert!(out.contains("# keep me"));
    assert!(out.contains("version = \"1.3.1\""));
    assert!(out.contains("url = \"https://example.invalid/zlib-1.3.1.tar.gz\""));
    assert!(out.contains("sha256 = \"abc\""));
    assert!(out.contains("tarball = \"zlib-1.3.1.tar.gz\""));
    let lua = out.split("name = \"lua\"").nth(1).expect("lua row");
    assert!(lua.contains("version = \"PLACEHOLDER\""));
}

#[test]
fn the_frozen_world_parses() {
    let out = apply(WORLD, &frozen()).expect("applied");
    let world = crate::world::World::parse(&out).expect("parse");
    assert!(world.is_frozen());
    assert_eq!(world.package("zlib").expect("zlib").version, "1.3.1");
}

#[test]
fn a_missing_row_is_an_error() {
    let mut entries = frozen();
    entries.insert(
        "absent".to_string(),
        Frozen {
            version: "1".to_string(),
            url: "https://example.invalid".to_string(),
            sha256: "00".to_string(),
            tarball: "absent.tar.gz".to_string(),
        },
    );
    let error = apply(WORLD, &entries).expect_err("missing row");
    assert!(error.to_string().contains("rows not found"));
}

#[test]
fn a_world_without_a_freeze_line_is_an_error() {
    let error = apply("schema = 1\n", &BTreeMap::new()).expect_err("no freeze line");
    assert!(error.to_string().contains("no freeze line"));
}
