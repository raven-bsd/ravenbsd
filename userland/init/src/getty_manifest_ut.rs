// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host regression: the release getty carries the console tty and the login shell's net
//! namespace, while netd must not gate the login on a NIC. K156 restored the net scheme
//! lost in K546 and moved the NIC wait into netd's runtime retry, so the NIC-less login
//! stays inside the boot budget; the login-latency qtest (no NIC device) covers the timing.

use raven_svc_manifest::Manifest;

#[test]
fn release_getty_carries_net_without_blocking_on_nic() {
    let getty = Manifest::parse(include_str!("../../../profiles/release.d/login.service.manifest"))
        .expect("release getty manifest");
    assert!(
        getty.needs.iter().any(|need| need == "scheme:pty"),
        "release getty must wait for the tty scheme"
    );
    assert!(
        getty.needs.iter().any(|need| need == "scheme:net"),
        "release getty must carry the login shell's net scheme"
    );
    let netd = Manifest::parse(include_str!(
        "../../../rootfs/server/etc/services.d/netd.toml"
    ))
    .expect("release netd manifest");
    assert!(
        !netd.needs.iter().any(|need| need == "scheme:nic"),
        "netd must not gate the login on a NIC; the late driver arrives in its runtime retry"
    );
}
