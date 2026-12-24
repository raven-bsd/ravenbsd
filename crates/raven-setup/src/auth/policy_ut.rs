// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{Caller, Grant, Permission, Policy};
use crate::wire::ErrorCode;

#[test]
fn default_deny_and_explicit_grants() {
    let mut policy = Policy::new();
    policy.grant(
        "bo",
        Grant::capability(
            "network",
            "interfaces.address",
            [Permission::Observe, Permission::Invoke, Permission::Apply],
        ),
    );
    let caller = Caller::new("bo");
    policy
        .allow(
            &caller,
            Permission::Invoke,
            Some("network"),
            Some("interfaces.address"),
        )
        .expect("granted");
    assert_eq!(
        policy
            .allow(
                &caller,
                Permission::Invoke,
                Some("network"),
                Some("interfaces.status")
            )
            .expect_err("other capability denied")
            .code,
        ErrorCode::Denied
    );
    assert_eq!(
        policy
            .allow(
                &Caller::new("bob"),
                Permission::Observe,
                Some("network"),
                None
            )
            .expect_err("no grants")
            .code,
        ErrorCode::Denied
    );
    assert_eq!(
        policy
            .allow(&Caller::new(""), Permission::Observe, Some("network"), None)
            .expect_err("unbound")
            .code,
        ErrorCode::Auth
    );
}

#[test]
fn class_grants_cover_capabilities_and_agent_is_disabled_by_default() {
    let mut policy = Policy::new();
    policy.grant("bo", Grant::class("appearance", [Permission::Observe]));
    policy.grant("bo", Grant::all("*"));
    let human = Caller::new("bo");
    policy
        .allow(
            &human,
            Permission::Apply,
            Some("appearance"),
            Some("themes.set"),
        )
        .expect("class wildcard admin");

    let agent = Caller::agent("bo");
    assert_eq!(
        policy
            .allow(&agent, Permission::Observe, Some("appearance"), None)
            .expect_err("agent default disabled")
            .code,
        ErrorCode::AgentDisabled
    );

    let mut enabled = policy.with_agent_enabled(true);
    enabled.grant(
        "agent",
        Grant::capability("appearance", "themes.list", [Permission::Observe]),
    );
    enabled
        .allow(
            &Caller::agent("agent"),
            Permission::Observe,
            Some("appearance"),
            Some("themes.list"),
        )
        .expect("enabled agent");
    assert!(enabled.agent_enabled());
}
