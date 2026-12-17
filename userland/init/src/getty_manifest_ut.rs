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
    assert!(
        !getty.needs.iter().any(|need| need == "scheme:resolv"),
        "release getty must not wait for the resolver"
    );
}

#[test]
fn sshd_sessions_grant_late_net_and_resolv_schemes() {
    for (label, source) in [
        (
            "release",
            include_str!("../../../profiles/ssh.d/sshd.service.manifest"),
        ),
        (
            "0.1.0-ufs",
            include_str!("../../../profiles/0.1.0-ufs.d/sshd.service.manifest"),
        ),
    ] {
        let sshd = Manifest::parse(source).expect("sshd manifest");
        assert!(
            sshd.namespace.iter().any(|prefix| prefix == "net"),
            "{label} sshd must grant the late-registered net scheme"
        );
        assert!(
            sshd.namespace.iter().any(|prefix| prefix == "resolv"),
            "{label} sshd must grant the late-registered resolv scheme to login shells"
        );
        assert!(
            !sshd.needs.iter().any(|need| need == "scheme:resolv"),
            "{label} sshd must not wait for resolvd before listening"
        );
    }
}

#[test]
fn login_sessions_grant_late_net_and_resolv_schemes() {
    for (label, source) in [
        (
            "release",
            include_str!("../../../profiles/release.d/login.service.manifest"),
        ),
        (
            "0.1.0-ufs",
            include_str!("../../../profiles/0.1.0-ufs.d/getty.manifest"),
        ),
        (
            "pi4",
            include_str!("../../../profiles/pi4-release.d/getty.manifest"),
        ),
    ] {
        let getty = Manifest::parse(source).expect("getty manifest");
        assert!(
            getty.namespace.iter().any(|prefix| prefix == "net"),
            "{label} getty must grant the late-registered net scheme"
        );
        assert!(
            getty.namespace.iter().any(|prefix| prefix == "resolv"),
            "{label} getty must grant the late-registered resolv scheme to login shells"
        );
        assert!(
            !getty.needs.iter().any(|need| need == "scheme:resolv"),
            "{label} getty must not wait for resolvd before the console prompt"
        );
    }
}
