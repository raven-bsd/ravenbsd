// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host regression: the release getty waits for the console tty, never the network.

use raven_svc_manifest::Manifest;

#[test]
fn release_getty_manifest_waits_for_tty_not_network() {
    let getty = Manifest::parse(include_str!(
        "../../../profiles/release.d/login.service.manifest"
    ))
    .expect("release getty manifest");
    assert!(
        getty.needs.iter().any(|need| need == "scheme:pty"),
        "release getty must wait for the tty scheme"
    );
    assert!(
        !getty.needs.iter().any(|need| need == "scheme:net"),
        "release getty must not wait for the network"
    );
}
