// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the target-side strict network drop-in parser.

use super::*;

const STATIC: &str = "\
# static test\n\
[network]\n\
hostname = \"raven-static\"\n\
\n\
[network.interface.eth0]\n\
mode = \"static\"\n\
\n\
[network.interface.eth0.static]\n\
address = \"10.0.2.15\"\n\
prefix = 24\n\
gateway = \"10.0.2.2\"\n\
dns = [\"10.0.2.3\", \"10.0.2.4\"]\n\
\n\
[network.interface.wlan0]\n\
mode = \"dhcp\"\n\
";

const LEGACY_STATIC: &str = "\
[network]\n\
hostname = \"raven-legacy\"\n\
mode = \"static\"\n\
\n\
[network.static]\n\
address = \"10.0.2.15\"\n\
prefix = 24\n\
gateway = \"10.0.2.2\"\n\
dns = [\"10.0.2.3\", \"10.0.2.4\"]\n\
";

#[test]
fn multipath_policy_defaults_on_and_requires_a_boolean() {
    assert!(parse(STATIC).unwrap().mptcp);
    let config = "[network]\nmode = \"dhcp\"\nmptcp = false\n";
    assert!(!parse(config).unwrap().mptcp);
    assert!(parse(&config.replace("false", "true")).unwrap().mptcp);
    assert!(parse(&config.replace("false", "1")).is_err());
    assert!(parse(&format!("{config}mptcp = true\n")).is_err());
}

#[test]
fn static_configuration_parses_per_interface() {
    let config = parse(STATIC).unwrap();
    assert_eq!(config.hostname.as_deref(), Some("raven-static"));
    assert_eq!(config.mode_for("eth0"), NetworkMode::Static);
    assert_eq!(config.mode_for("wlan0"), NetworkMode::Dhcp);
    assert_eq!(config.mode_for("eth9"), NetworkMode::Dhcp);
    let static_config = config.static_config_for("eth0").unwrap();
    assert_eq!(static_config.addr, [10, 0, 2, 15]);
    assert_eq!(static_config.prefix, 24);
    assert_eq!(static_config.gateway, Some([10, 0, 2, 2]));
    assert_eq!(static_config.dns, vec![[10, 0, 2, 3], [10, 0, 2, 4]]);
    assert!(config.static_config_for("wlan0").is_none());
}

#[test]
fn legacy_top_level_mode_and_static_map_to_eth0() {
    let config = parse(LEGACY_STATIC).unwrap();
    assert_eq!(config.hostname.as_deref(), Some("raven-legacy"));
    assert_eq!(config.mode_for("eth0"), NetworkMode::Static);
    let static_config = config.static_config_for("eth0").unwrap();
    assert_eq!(static_config.addr, [10, 0, 2, 15]);
    assert_eq!(static_config.gateway, Some([10, 0, 2, 2]));
}

#[test]
fn explicit_wlan0_static_parses_independently() {
    let text = "\
[network]\n\
hostname = \"raven\"\n\
\n\
[network.interface.eth0]\n\
mode = \"dhcp\"\n\
\n\
[network.interface.wlan0]\n\
mode = \"static\"\n\
\n\
[network.interface.wlan0.static]\n\
address = \"192.168.2.50\"\n\
prefix = 24\n\
gateway = \"192.168.2.1\"\n\
dns = [\"1.1.1.1\"]\n\
";
    let config = parse(text).unwrap();
    assert_eq!(config.mode_for("eth0"), NetworkMode::Dhcp);
    assert_eq!(config.mode_for("wlan0"), NetworkMode::Static);
    let static_config = config.static_config_for("wlan0").unwrap();
    assert_eq!(static_config.addr, [192, 168, 2, 50]);
    assert_eq!(static_config.dns, vec![[1, 1, 1, 1]]);
}

#[test]
fn dhcp_configuration_ignores_static_values() {
    let text = "\
[network]\n\
hostname = \"raven-dhcp\"\n\
\n\
[network.interface.eth0]\n\
mode = \"dhcp\"\n\
\n\
[network.interface.eth0.static]\n\
address = \"10.0.9.9\"\n\
prefix = 24\n\
gateway = \"10.0.9.1\"\n\
";
    let config = parse(text).unwrap();
    assert_eq!(config.mode_for("eth0"), NetworkMode::Dhcp);
    assert!(config.static_config_for("eth0").is_none());
}

#[test]
fn missing_interface_mode_is_rejected() {
    assert!(parse("[network]\nhostname = \"raven\"\n").is_ok());
    assert!(parse("[network.interface.eth0]\n").is_err());
    assert!(
        parse("[network.interface.eth0]\nmode = \"dhcp\"\n[network.interface.wlan0]\n").is_err()
    );
}

#[test]
fn interface_mode_needs_address_and_prefix_when_static() {
    assert!(parse("[network.interface.eth0]\nmode = \"static\"\n").is_err());
    assert!(
        parse("[network.interface.eth0]\nmode = \"static\"\n[network.interface.eth0.static]\nprefix = 24\n")
            .is_err()
    );
    assert!(
        parse("[network.interface.eth0]\nmode = \"static\"\n[network.interface.eth0.static]\naddress = \"10.0.2.15\"\n")
            .is_err()
    );
}

#[test]
fn legacy_and_explicit_eth0_conflict() {
    assert!(
        parse("[network]\nmode = \"dhcp\"\n[network.interface.eth0]\nmode = \"dhcp\"\n").is_err()
    );
    assert!(parse("[network]\n[network.static]\naddress = \"10.0.2.15\"\nprefix = 24\n").is_err());
}

#[test]
fn bad_values_are_rejected_with_a_line() {
    let cases = [
        "[network]\nmode = \"auto\"\n",
        "[network.interface.eth0]\nmode = \"auto\"\n",
        "[network.interface.bad name]\nmode = \"dhcp\"\n",
        "[network.interface.eth0]\nmode = \"static\"\n[network.interface.eth0.static]\naddress = \"10.0.2.256\"\nprefix = 24\n",
        "[network.interface.eth0]\nmode = \"static\"\n[network.interface.eth0.static]\naddress = \"10.0.2.15\"\nprefix = 33\n",
        "[network.interface.eth0]\nmode = \"static\"\n[network.interface.eth0.static]\naddress = \"10.0.2.15\"\nprefix = 24\ngateway = \"0.0.0.0\"\n",
        "[network.interface.eth0]\nmode = \"static\"\n[network.interface.eth0.static]\naddress = \"10.0.2.15\"\nprefix = 24\ndns = []\n",
        "[network.interface.eth0]\nmode = \"dhcp\"\nextra = 1\n",
        "[network.interface.eth0]\nmode = \"dhcp\"\n[network.interface.eth0.static]\naddress = \"10.0.2.15\"\n",
        "[network]\nmode = \"dhcp\"\n[network.other]\n",
        "[other]\nmode = \"dhcp\"\n",
        "[network.interface.eth0]\nmode = \"dhcp\"\nmode = \"dhcp\"\n",
        "[network.interface.eth0]\nmode = \"dhcp\"\n[network.interface.eth0]\nmode = \"dhcp\"\n",
    ];
    for text in cases {
        assert!(parse(text).is_err(), "accepted {text:?}");
    }
}

#[test]
fn hostname_rules_are_shared_with_the_config_crate() {
    assert!(validate_hostname("raven").is_ok());
    assert!(validate_hostname("raven-4g").is_ok());
    assert!(validate_hostname("").is_err());
    assert!(validate_hostname("bad name").is_err());
    assert!(validate_hostname("bad/name").is_err());
    assert!(validate_hostname(&"a".repeat(HOSTNAME_MAX + 1)).is_err());
}

#[test]
fn comments_and_blank_lines_are_ignored() {
    let text = "# leading\n\n[network] # section\nmode = \"dhcp\" # trailing\n";
    let config = parse(text).unwrap();
    assert_eq!(config.mode_for("eth0"), NetworkMode::Dhcp);
}
