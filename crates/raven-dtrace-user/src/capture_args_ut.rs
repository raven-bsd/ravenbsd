// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{Command, Selection, parse};

#[test]
fn live_selection_defaults_and_explicit_serial() {
    assert_eq!(
        parse(&["capture", "--pid", "42"]),
        Ok(Command::Capture(Selection::Pid(42, false), 10))
    );
    assert_eq!(
        parse(&[
            "capture",
            "--follow",
            "--serial",
            "--seconds",
            "60",
            "--pid",
            "42"
        ]),
        Ok(Command::Capture(Selection::Pid(42, true), 60))
    );
    for (name, role) in [
        ("file", 1),
        ("ufs", 2),
        ("block", 3),
        ("disk", 4),
        ("initfs", 5),
    ] {
        assert_eq!(
            parse(&["capture", "--service", name]),
            Ok(Command::Capture(Selection::Service(role), 10))
        );
    }
}

#[test]
fn offline_root_filter_and_help_never_need_privilege() {
    assert_eq!(
        parse(&["report", "serial.log"]),
        Ok(Command::Report("serial.log", None))
    );
    assert_eq!(
        parse(&["report", "serial.log", "--root", "123"]),
        Ok(Command::Report("serial.log", Some(123)))
    );
    assert_eq!(parse(&["capture", "--help"]), Ok(Command::Help));
}

#[test]
fn reject_duplicates_legacy_options_and_broad_targets() {
    for args in [
        &["capture"][..],
        &["capture", "--pid", "0"],
        &["capture", "--pid", "+1"],
        &["capture", "--pid", "-1"],
        &["capture", "--pid", "18446744073709551616"],
        &["capture", "--pid", "1", "--pid", "2"],
        &["capture", "--pid", "1", "--service", "file"],
        &["capture", "--service", "file", "--follow"],
        &["capture", "--service", "file:"],
        &["capture", "--service", "vfsd"],
        &["capture", "--pid", "1", "--seconds", "0"],
        &["capture", "--pid", "1", "--seconds", "61"],
        &["capture", "--pid", "1", "-o", "out"],
        &["capture", "--help", "--pid", "1"],
        &["capture", "--pid", "1", "--serial", "--serial"],
        &["report"],
        &["report", "one", "two"],
        &["report", "one", "--root", "0"],
        &["report", "one", "--root", "2", "--root", "3"],
    ] {
        assert!(parse(args).is_err(), "{args:?}");
    }
}
