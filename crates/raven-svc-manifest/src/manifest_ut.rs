// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Readiness-timeout limit tests (K96).

use super::*;

fn documented(text: &str) -> String {
    if text
        .lines()
        .any(|line| line.trim_start().starts_with("description ="))
    {
        text.to_owned()
    } else {
        format!("{text}\ndescription = \"test service\"\n")
    }
}

fn parse(text: &str) -> Manifest {
    Manifest::parse(&documented(text)).expect("manifest should parse")
}

#[test]
fn the_default_remains_five_seconds() {
    let manifest = parse("name = \"x\"\nexec = \"/x\"");
    assert_eq!(manifest.ready_timeout_ms, 5_000);
}

#[test]
fn the_maximum_is_five_minutes() {
    let manifest = parse("name = \"x\"\nexec = \"/x\"\nready_timeout_ms = 300_000");
    assert_eq!(manifest.ready_timeout_ms, MAX_READY_TIMEOUT_MS);
    let manifest = parse("name = \"x\"\nexec = \"/x\"\nready_timeout_ms = 120_000");
    assert_eq!(manifest.ready_timeout_ms, 120_000);
}

#[test]
fn one_above_the_maximum_is_rejected() {
    assert!(matches!(
        Manifest::parse(&documented(
            "name = \"x\"\nexec = \"/x\"\nready_timeout_ms = 300001"
        ))
        .expect_err("out of range")
        .kind,
        ParseErrorKind::IntegerOutOfRange("ready_timeout_ms")
    ));
}

#[test]
fn the_large_image_manifests_have_headroom() {
    let initfsd = parse(include_str!("../../../etc/services.d/initfsd.toml"));
    assert_eq!(initfsd.ready_timeout_ms, 120_000);
    let vfsd = parse(include_str!("../../../etc/services.d/vfsd.toml"));
    assert_eq!(vfsd.ready_timeout_ms, 60_000);
}

#[test]
fn file_readiness_parses_the_file_and_match() {
    let manifest = parse(
        "name = \"sshd\"\nexec = \"/usr/libexec/sshd\"\nreadiness = \"file\"\nready_file = \"/tmp/sshd.log\"\nready_match = \"Server listening on 0.0.0.0 port 22.\"",
    );
    assert_eq!(manifest.readiness, Readiness::File);
    assert_eq!(manifest.ready_file, "/tmp/sshd.log");
    assert_eq!(manifest.ready_match, "Server listening on 0.0.0.0 port 22.");
}

#[test]
fn file_readiness_requires_the_file() {
    assert!(matches!(
        Manifest::parse(
            "name = \"sshd\"\nexec = \"/usr/libexec/sshd\"\nreadiness = \"file\"\nready_match = \"x\"\ndescription = \"test\""
        )
        .expect_err("missing ready_file")
        .kind,
        ParseErrorKind::MissingKey("ready_file")
    ));
}

#[test]
fn file_readiness_requires_the_match() {
    assert!(matches!(
        Manifest::parse(
            "name = \"sshd\"\nexec = \"/usr/libexec/sshd\"\nreadiness = \"file\"\nready_file = \"/tmp/x\"\ndescription = \"test\""
        )
        .expect_err("missing ready_match")
        .kind,
        ParseErrorKind::MissingKey("ready_match")
    ));
}

#[test]
fn ready_file_must_be_absolute() {
    assert!(matches!(
        Manifest::parse(
            "name = \"sshd\"\nexec = \"/usr/libexec/sshd\"\nreadiness = \"file\"\nready_file = \"tmp/x\"\nready_match = \"x\"\ndescription = \"test\""
        )
        .expect_err("relative ready_file")
        .kind,
        ParseErrorKind::InvalidValue("ready_file")
    ));
}

#[test]
fn every_shipped_service_manifest_carries_a_description() {
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for directory in ["etc/services.d", "userland/init/services"] {
        let directory = base.join(directory);
        let mut paths: Vec<_> = std::fs::read_dir(&directory)
            .expect("service directory")
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|value| value.to_str()) == Some("toml"))
            .collect();
        paths.sort();
        assert!(
            !paths.is_empty(),
            "{} has service manifests",
            directory.display()
        );
        for path in paths {
            let text = std::fs::read_to_string(&path).expect("manifest text");
            let manifest = Manifest::parse(&text)
                .unwrap_or_else(|error| panic!("{}: {error:?}", path.display()));
            assert!(
                !manifest.description.trim().is_empty(),
                "{}: empty description",
                path.display()
            );
        }
    }
}
