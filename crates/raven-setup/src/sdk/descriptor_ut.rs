// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use crate::catalog::{
    CapabilityDescriptor, CapabilityKind, CliCommandDescriptor, ConfigurationDescriptor,
    ConfirmedCommitDescriptor, ModuleKind, Navigation, PageDescriptor,
};
use crate::sdk::{
    DescriptorBuilder, ModuleManifest, validate_capability, validate_class_descriptor,
};
use crate::session::StateCategory;
use crate::transaction::TransactionSemantics;
use crate::wire::{ErrorCode, ProtocolRange};

fn class_manifest() -> ModuleManifest {
    ModuleManifest {
        id: "raven-module-network".to_owned(),
        kind: ModuleKind::Class,
        title: "Network".to_owned(),
        version: "1.0.0".to_owned(),
        disabled: false,
        class: Some("network".to_owned()),
        own_class: None,
        target_class: None,
        target_category: None,
        category: "network".to_owned(),
        navigation_order: 20,
        mode: Some("net".to_owned()),
        protocol: ProtocolRange::CURRENT,
        executable: "network-module".to_owned(),
        service_identity: "raven-setup-network".to_owned(),
        service_args: Vec::new(),
        privileges: Vec::new(),
        capabilities: Vec::new(),
        dependencies: Vec::new(),
        provides: Vec::new(),
        resources: Vec::new(),
        packaging: None,
        pages: Vec::new(),
        capability_meta: Vec::new(),
    }
}

fn mutation_capability() -> CapabilityDescriptor {
    CapabilityDescriptor {
        id: "interfaces.address".to_owned(),
        kind: CapabilityKind::Mutation,
        summary: "Set interface addressing".to_owned(),
        schema: serde_json::json!({
            "type": "object",
            "properties": {
                "interface": {"type": "string"},
                "mode": {"enum": ["dhcp", "static"]}
            },
            "required": ["interface", "mode"],
            "additionalProperties": false
        }),
        semantics: Some(TransactionSemantics::Compensating),
        confirmed_commit: Some(ConfirmedCommitDescriptor {
            supported: true,
            min_seconds: 15,
            max_seconds: 300,
        }),
    }
}

#[test]
fn unknown_manifest_category_normalizes_to_misc() {
    let mut manifest = class_manifest();
    manifest.category = "yield".to_owned();
    let descriptor = DescriptorBuilder::new(&manifest).expect("builder").build();
    assert_eq!(descriptor.category, "misc");
    assert_eq!(descriptor.navigation.category_title, "Misc");
    validate_class_descriptor(&descriptor).expect("normalized descriptor is valid");
}

#[test]
fn descriptor_builder_serializes_the_golden_shape() {
    let mut builder = DescriptorBuilder::new(&class_manifest()).expect("builder");
    builder = builder
        .state_model(vec![
            StateCategory::Observed,
            StateCategory::Running,
            StateCategory::Persistent,
            StateCategory::Candidate,
        ])
        .expect("state model")
        .supports_confirmed_commit(true)
        .page("interfaces", "Interfaces", 10)
        .expect("page")
        .page("wifi", "Wi-Fi", 20)
        .expect("page")
        .capability(mutation_capability())
        .expect("capability");
    let descriptor = builder.build();
    validate_class_descriptor(&descriptor).expect("valid descriptor");

    assert_eq!(descriptor.id, "network");
    assert_eq!(descriptor.module, "raven-module-network");
    assert_eq!(descriptor.navigation.category_title, "Network");
    assert_eq!(descriptor.navigation.order, 20);
    assert_eq!(descriptor.pages.len(), 2);
    assert_eq!(descriptor.capabilities.len(), 1);
    assert_eq!(
        descriptor.configuration,
        ConfigurationDescriptor {
            state_model: vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ],
            supports_confirmed_commit: true,
        }
    );

    let value = serde_json::to_value(&descriptor).expect("serialize");
    assert_eq!(value["id"], serde_json::json!("network"));
    assert_eq!(value["pages"][1]["id"], serde_json::json!("wifi"));
    assert_eq!(
        value["capabilities"][0]["semantics"],
        serde_json::json!("compensating")
    );
    assert_eq!(
        value["capabilities"][0]["confirmed_commit"]["max_seconds"],
        serde_json::json!(300)
    );
    let parsed: crate::catalog::ClassDescriptor =
        serde_json::from_value(value).expect("deserialize");
    assert_eq!(parsed, descriptor);
}

#[test]
fn descriptor_builder_rejects_stateless_extensions_and_supports_state_extensions() {
    let mut manifest = class_manifest();
    manifest.kind = ModuleKind::Extension;
    manifest.class = None;
    manifest.target_class = Some("network".to_owned());
    assert_eq!(
        DescriptorBuilder::new(&manifest)
            .expect_err("extension without own_class")
            .code,
        ErrorCode::Usage
    );
    let mut stateful = manifest.clone();
    stateful.id = "vendor.vpn".to_owned();
    stateful.own_class = Some("vpn".to_owned());
    stateful.provides = vec!["vendor.vpn.peers".to_owned()];
    let descriptor = DescriptorBuilder::new(&stateful)
        .expect("stateful extension descriptor")
        .build();
    assert_eq!(descriptor.id, "vpn");
    assert_eq!(descriptor.module, "vendor.vpn");

    let builder = DescriptorBuilder::new(&class_manifest())
        .expect("builder")
        .page("interfaces", "Interfaces", 10)
        .expect("page");
    let error = builder
        .page("interfaces", "Other", 20)
        .expect_err("duplicate page");
    assert_eq!(error.code, ErrorCode::Conflict);

    let builder = DescriptorBuilder::new(&class_manifest())
        .expect("builder")
        .capability(mutation_capability())
        .expect("capability");
    let error = builder
        .capability(mutation_capability())
        .expect_err("duplicate capability");
    assert_eq!(error.code, ErrorCode::Conflict);
}

#[test]
fn descriptor_builder_validates_module_cli_command_metadata() {
    let commands = vec![
        CliCommandDescriptor::new("set", "interfaces.address")
            .positional(["interface"])
            .default_value("mode", serde_json::json!("dhcp")),
    ];
    let descriptor = DescriptorBuilder::new(&class_manifest())
        .expect("builder")
        .page("interfaces", "Interfaces", 10)
        .expect("page")
        .capability(mutation_capability())
        .expect("capability")
        .cli_commands(commands)
        .expect("cli commands")
        .build();
    validate_class_descriptor(&descriptor).expect("valid descriptor");
    assert_eq!(descriptor.cli_commands.len(), 1);
    assert_eq!(descriptor.cli_commands[0].name, "set");

    let error = DescriptorBuilder::new(&class_manifest())
        .expect("builder")
        .capability(mutation_capability())
        .expect("capability")
        .cli_commands(vec![CliCommandDescriptor::new(
            "missing",
            "interfaces.missing",
        )])
        .expect_err("unknown capability");
    assert_eq!(error.code, ErrorCode::Usage);

    let error = DescriptorBuilder::new(&class_manifest())
        .expect("builder")
        .capability(mutation_capability())
        .expect("capability")
        .cli_commands(vec![
            CliCommandDescriptor::new("set", "interfaces.address").positional(["unknown"]),
        ])
        .expect_err("unknown schema property");
    assert_eq!(error.code, ErrorCode::Usage);
}

#[test]
fn capability_and_descriptor_validation_reject_invalid_shapes() {
    let mut capability = mutation_capability();
    capability.semantics = None;
    assert_eq!(
        validate_capability(&capability)
            .expect_err("mutation semantics")
            .code,
        ErrorCode::Usage
    );

    let mut capability = mutation_capability();
    capability.confirmed_commit = Some(ConfirmedCommitDescriptor {
        supported: true,
        min_seconds: 0,
        max_seconds: 300,
    });
    assert_eq!(
        validate_capability(&capability)
            .expect_err("min seconds")
            .code,
        ErrorCode::Usage
    );

    let mut capability = mutation_capability();
    capability.confirmed_commit = Some(ConfirmedCommitDescriptor {
        supported: true,
        min_seconds: 300,
        max_seconds: 15,
    });
    assert_eq!(
        validate_capability(&capability)
            .expect_err("range order")
            .code,
        ErrorCode::Usage
    );

    let mut capability = mutation_capability();
    capability.schema = serde_json::json!("not an object");
    assert_eq!(
        validate_capability(&capability)
            .expect_err("schema type")
            .code,
        ErrorCode::Usage
    );

    let descriptor = crate::catalog::ClassDescriptor {
        id: "network".to_owned(),
        category: "network".to_owned(),
        navigation: Navigation {
            category_title: "Network".to_owned(),
            order: 20,
        },
        title: "Network".to_owned(),
        module: "raven-module-network".to_owned(),
        version: "1.0.0".to_owned(),
        configuration: ConfigurationDescriptor {
            state_model: vec![StateCategory::Observed, StateCategory::Observed],
            supports_confirmed_commit: false,
        },
        pages: vec![PageDescriptor {
            id: "interfaces".to_owned(),
            title: "Interfaces".to_owned(),
            order: 10,
        }],
        capabilities: Vec::new(),
        cli_commands: Vec::new(),
    };
    assert_eq!(
        validate_class_descriptor(&descriptor)
            .expect_err("duplicate state category")
            .code,
        ErrorCode::Usage
    );
}
