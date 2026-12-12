// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{BootCapture, parse};

#[test]
fn no_setting_is_off_and_valid_setting_is_bounded() {
    assert_eq!(parse("console=ttyS0 loglevel=info"), BootCapture::Off);
    assert_eq!(
        parse("console=ttyAMA0 dtrace=boot-fs"),
        BootCapture::Storage(15)
    );
    for seconds in 1..=60 {
        assert_eq!(
            parse(&format!("dtrace=boot-fs,{seconds}")),
            BootCapture::Storage(seconds)
        );
    }
}

#[test]
fn duplicates_and_malformed_settings_never_arm_or_choose_a_winner() {
    for setting in [
        "dtrace",
        "dtrace=",
        "dtrace=all",
        "dtrace=boot-fs,0",
        "dtrace=boot-fs,61",
        "dtrace=boot-fs,-1",
        "dtrace=boot-fs,+1",
        "dtrace=boot-fs, 1",
        "dtrace=boot-fs,1,2",
        "dtrace=boot-fs,18446744073709551616",
        "dtrace=boot-fs dtrace=boot-fs",
        "dtrace=invalid dtrace=boot-fs",
        "dtrace=boot-fs dtrace=invalid",
    ] {
        assert_eq!(parse(setting), BootCapture::Invalid, "{setting}");
    }
}
