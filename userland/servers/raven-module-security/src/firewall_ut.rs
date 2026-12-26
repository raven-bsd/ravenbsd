// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::path::PathBuf;

use super::{
    DISABLED_MARKER, FirewallDocument, FirewallRule, RuleAction, RuleDirection, RuleForm,
    RuleNetwork, RuleService, parse_document, parse_rules, serialize_document, serialize_rules,
};

fn profile_rules() -> String {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../profiles/0.1.0-ufs.d/pf.conf");
    std::fs::read_to_string(path).expect("read profile pf.conf")
}

fn rule(
    action: RuleAction,
    direction: RuleDirection,
    network: RuleNetwork,
    service: RuleService,
    port: Option<u16>,
) -> FirewallRule {
    FirewallRule {
        action,
        direction,
        network,
        service,
        port,
        source: None,
        destination: None,
    }
}

#[test]
fn default_profile_parses_into_visual_rules_and_roundtrips() {
    let rules = parse_rules(&profile_rules()).expect("parse default policy");
    assert_eq!(rules.len(), 20, "implicit final block-all is hidden");
    assert_eq!(rules[0].network_label(), "Loopback");
    assert_eq!(rules[0].direction_label(), "Both");
    assert_eq!(rules[0].service_label(), "Any traffic");

    let ssh = rules
        .iter()
        .find(|rule| {
            rule.network == RuleNetwork::Wired
                && rule.direction == RuleDirection::Incoming
                && rule.service == RuleService::Ssh
        })
        .expect("wired incoming SSH rule");
    assert_eq!(ssh.action_label(), "Allow");
    assert_eq!(ssh.addresses_label(), "Anywhere");
    assert_eq!(
        ssh.summary(),
        "Allow incoming SSH on Wired, from anywhere to anywhere"
    );

    let dhcp_out = rules
        .iter()
        .find(|rule| {
            rule.network == RuleNetwork::Wired
                && rule.direction == RuleDirection::Outgoing
                && rule.service == RuleService::Dhcp
        })
        .expect("outgoing DHCP rule");
    assert_eq!(dhcp_out.port, None);
    assert!(rules.iter().any(|rule| {
        rule.network == RuleNetwork::Wireless && rule.service == RuleService::Https
    }));

    let text = serialize_rules(&rules).expect("serialize rules");
    assert!(text.ends_with("block all\n"));
    assert!(
        !text.contains("flags any"),
        "netd parser rejects flags: {text}"
    );
    assert!(
        !text.contains("port ="),
        "netd parser expects bare ports: {text}"
    );
    raven_pfctl::parse_config(&text).expect("pfctl validates generated config");
    raven_pf::parse(&text).expect("netd parser accepts generated config");
    assert_eq!(parse_rules(&text).expect("reparse generated config"), rules);
}

#[test]
fn every_visual_service_roundtrips_with_addresses_and_actions() {
    let rules = vec![
        FirewallRule {
            source: Some("192.168.1.10".to_owned()),
            destination: Some("192.168.1.0/24".to_owned()),
            ..rule(
                RuleAction::Allow,
                RuleDirection::Incoming,
                RuleNetwork::Wired,
                RuleService::Any,
                None,
            )
        },
        rule(
            RuleAction::Allow,
            RuleDirection::Incoming,
            RuleNetwork::Wired,
            RuleService::Ssh,
            None,
        ),
        rule(
            RuleAction::Allow,
            RuleDirection::Outgoing,
            RuleNetwork::Wired,
            RuleService::Http,
            None,
        ),
        rule(
            RuleAction::Allow,
            RuleDirection::Outgoing,
            RuleNetwork::Any,
            RuleService::Https,
            None,
        ),
        rule(
            RuleAction::Allow,
            RuleDirection::Outgoing,
            RuleNetwork::Wireless,
            RuleService::Dns,
            None,
        ),
        rule(
            RuleAction::Allow,
            RuleDirection::Outgoing,
            RuleNetwork::Wireless,
            RuleService::Ntp,
            None,
        ),
        rule(
            RuleAction::Allow,
            RuleDirection::Incoming,
            RuleNetwork::Wired,
            RuleService::Dhcp,
            None,
        ),
        rule(
            RuleAction::Allow,
            RuleDirection::Outgoing,
            RuleNetwork::Wired,
            RuleService::Dhcp,
            None,
        ),
        rule(
            RuleAction::Allow,
            RuleDirection::Both,
            RuleNetwork::Any,
            RuleService::Ping,
            None,
        ),
        rule(
            RuleAction::Block,
            RuleDirection::Outgoing,
            RuleNetwork::Any,
            RuleService::CustomTcp,
            Some(8080),
        ),
        rule(
            RuleAction::Block,
            RuleDirection::Incoming,
            RuleNetwork::Wireless,
            RuleService::CustomUdp,
            Some(51820),
        ),
        rule(
            RuleAction::Allow,
            RuleDirection::Outgoing,
            RuleNetwork::Any,
            RuleService::CustomTcp,
            None,
        ),
    ];
    let text = serialize_rules(&rules).expect("serialize");
    raven_pfctl::parse_config(&text).expect("pfctl parses");
    raven_pf::parse(&text).expect("netd parses");
    assert_eq!(parse_rules(&text).expect("visual roundtrip"), rules);
}

#[test]
fn editor_form_builds_rules_and_reports_plain_errors() {
    let rule = RuleForm::default().to_rule().expect("default rule");
    assert_eq!(rule.action, RuleAction::Allow);
    assert_eq!(rule.direction, RuleDirection::Incoming);
    assert_eq!(rule.network, RuleNetwork::Any);
    assert_eq!(rule.service, RuleService::Ssh);
    assert_eq!(RuleForm::from_rule(&rule), RuleForm::default());

    let mut form = RuleForm::default();
    form.apply_argument("service", "Custom TCP port")
        .expect("service");
    form.apply_argument("port", "8443").expect("port");
    form.apply_argument("source", "192.168.2.0/24")
        .expect("source");
    let rule = form.to_rule().expect("custom rule");
    assert_eq!(rule.service, RuleService::CustomTcp);
    assert_eq!(rule.port, Some(8443));
    assert_eq!(rule.source.as_deref(), Some("192.168.2.0/24"));

    form.apply_argument("service", "SSH")
        .expect("preset service");
    assert_eq!(form.port, "", "leaving custom service clears custom port");

    let mut error = RuleForm::default();
    error.apply_argument("port", "70000").expect_err("range");
    error
        .apply_argument("source", "not-an-address")
        .expect_err("address");
    error.apply_argument("action", "Maybe").expect_err("action");

    let mut dhcp = RuleForm::default();
    dhcp.apply_argument("service", "DHCP").expect("dhcp");
    dhcp.apply_argument("direction", "Both").expect("both");
    assert_eq!(
        dhcp.to_rule().expect_err("DHCP both directions"),
        "DHCP rules must be Incoming or Outgoing."
    );
}

#[test]
fn unsupported_or_broken_external_configs_are_rejected() {
    assert!(parse_rules("block everything nonsense\n").is_err());
    assert!(parse_rules("set default pass\npass in all\n").is_err());
    assert!(parse_rules("table <web> { 192.0.2.1 }\npass in all\n").is_err());
    assert!(parse_rules("pass in all\n").is_err(), "non-quick rule");
    assert!(parse_rules("pass quick log in all\n").is_err(), "log rule");
    assert!(parse_rules("pass quick in from { 10.0.0.1, 10.0.0.2 } to any\n").is_err());
    assert!(parse_rules("pass quick in proto tcp from any to any port 80:90\n").is_err());
    assert!(parse_rules("pass quick in on ! eth0 from any to any\n").is_err());
    assert!(
        parse_rules("block return quick all\n").is_err(),
        "return is not supported"
    );
    assert!(
        parse_rules("block all\npass quick in all\n").is_err(),
        "default block must be last"
    );
}

#[test]
fn empty_input_serializes_the_implicit_default_block() {
    assert_eq!(parse_rules("").expect("empty config"), Vec::new());
    assert_eq!(
        serialize_rules(&[]).expect("serialize empty"),
        "block all\n"
    );
}

#[test]
fn disabled_document_preserves_rules_behind_a_stateless_bypass() {
    let rules = parse_rules(&profile_rules()).expect("parse default policy");
    let document = FirewallDocument {
        enabled: false,
        rules: rules.clone(),
    };
    let text = serialize_document(&document).expect("serialize disabled");
    assert!(text.starts_with(DISABLED_MARKER));
    assert!(text.contains("pass quick from any to any no state\n"));
    assert!(text.ends_with("block all\n"));
    raven_pfctl::parse_config(&text).expect("pfctl parses disabled document");
    let ruleset = raven_pf::parse(&text).expect("netd parses disabled document");
    assert_eq!(ruleset.rules.len(), rules.len() + 2);
    assert_eq!(ruleset.rules[0].state, raven_pf::StatePolicy::None);
    assert!(ruleset.rules[0].quick);
    assert_eq!(parse_document(&text).expect("parse disabled"), document);
    assert_eq!(parse_rules(&text).expect("rules only"), rules);

    let on_text = serialize_document(&FirewallDocument {
        enabled: true,
        rules,
    })
    .expect("serialize enabled");
    assert!(!on_text.contains(DISABLED_MARKER));
    assert!(!on_text.contains("no state"));
}

#[test]
fn tampered_disabled_marker_is_rejected() {
    let marked_without_bypass = format!("{DISABLED_MARKER}\nblock all\n");
    assert!(parse_document(&marked_without_bypass).is_err());
    let marker_wrong_rule =
        format!("{DISABLED_MARKER}\npass quick from any to any keep state\nblock all\n");
    assert!(parse_document(&marker_wrong_rule).is_err());
    let marker_after_rules = format!("block all\n{DISABLED_MARKER}\n");
    assert!(parse_document(&marker_after_rules).is_err());
}

#[test]
fn empty_address_text_means_anywhere() {
    let mut form = RuleForm::default();
    form.apply_argument("source", "  ").expect("blank source");
    form.apply_argument("destination", "")
        .expect("blank destination");
    let rule = form.to_rule().expect("rule");
    assert_eq!(rule.source, None);
    assert_eq!(rule.destination, None);
    assert_eq!(rule.addresses_label(), "Anywhere");
}
