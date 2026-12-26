// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::path::PathBuf;

use serde_json::json;

use super::AppearanceModule;
use raven_setup::registry::SetupModule;
use raven_setup::session::InvokeResult;
use raven_setup::transaction::TransactionSemantics;
use raven_setup::wire::ErrorCode;

fn scratch_path(name: &str) -> (PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!(
        "raven-setup-appearance-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let path = root.join("etc/raven/theme.toml");
    (root, path)
}

#[test]
fn theme_validation_and_persistence_round_trip() {
    let (root, path) = scratch_path("persist");
    let mut module = AppearanceModule::new(&path);
    let descriptor = module.descriptor().expect("descriptor");
    assert_eq!(descriptor.id, "appearance");
    assert_eq!(descriptor.pages[0].id, "themes");
    let probe = module.probe().expect("probe");
    assert_eq!(probe.persistent["name"], json!("ravenbsd"));

    let mut draft = probe.persistent.clone();
    let result = module
        .invoke(&mut draft, "themes.set", &json!({"name": "mono"}))
        .expect("invoke");
    assert!(result.draft_revision.is_some());
    let plan = module.plan(&probe, &draft).expect("plan");
    assert_eq!(plan.steps.len(), 1);
    assert_eq!(plan.semantics, TransactionSemantics::Compensating);
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module.apply(&draft, &plan.steps, &prepared).expect("apply");
    let after = module.probe().expect("after");
    assert_eq!(after.persistent["name"], json!("mono"));
    assert_ne!(after.revision, probe.revision);
    assert!(
        std::fs::read_to_string(&path)
            .expect("file")
            .contains("mono")
    );
    let parsed = raven_theme::ThemeFile::parse(&std::fs::read_to_string(&path).expect("file"))
        .expect("parse persisted");
    assert_eq!(parsed.palette().expect("palette").name, "mono");

    module.compensate(&prepared).expect("compensate");
    assert!(!path.exists());
    let restored = module.probe().expect("restored");
    assert_eq!(restored.revision, probe.revision);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn invalid_theme_values_are_rejected_and_revision_tracks_external_edits() {
    let (root, path) = scratch_path("validation");
    let mut module = AppearanceModule::new(&path);
    let probe = module.probe().expect("probe");
    assert!(
        !module
            .validate(&json!({"name": "mono", "variant": "light"}))
            .expect("validate")
            .valid
    );
    let mut draft = probe.persistent.clone();
    let error = module
        .invoke(&mut draft, "themes.set", &json!({"variant": "light"}))
        .expect_err("light rejected");
    assert_eq!(error.code, ErrorCode::Validation);

    std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    std::fs::write(&path, "[theme]\nname = \"mono\"\n").expect("write");
    let first = module.probe().expect("probe").revision;
    std::fs::write(
        &path,
        "[theme]\nname = \"classic\"\n\n[colors]\naccent = \"#00ff00\"\n",
    )
    .expect("external edit");
    let second = module.probe().expect("probe").revision;
    assert_ne!(first, second);
    let view = module
        .view(&json!({"name": "mono"}), "themes")
        .expect("view");
    assert_eq!(view.title.as_deref(), Some("Themes"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn mutation_shapes_are_typed_query_and_mutation_results() {
    let (root, path) = scratch_path("invoke");
    let mut module = AppearanceModule::new(&path);
    let probe = module.probe().expect("probe");
    let mut draft = probe.persistent.clone();
    let result = module
        .invoke(&mut draft, "themes.list", &json!({}))
        .expect("list");
    let listed = match &result {
        InvokeResult {
            result: Some(value),
            ..
        } => value["themes"]
            .as_array()
            .expect("themes array")
            .iter()
            .map(|value| value.as_str().expect("theme name").to_owned())
            .collect::<Vec<_>>(),
        other => panic!("unexpected result: {other:?}"),
    };
    assert_eq!(listed, raven_theme::Palette::builtin_names());
    let current = module
        .invoke(&mut draft, "themes.current", &json!({}))
        .expect("current");
    assert!(current.result.is_some());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn view_exposes_generic_field_binding_metadata() {
    let (root, path) = scratch_path("binding");
    let module = AppearanceModule::new(&path);
    let draft = json!({"name": "mono"});
    let view = module.view(&draft, "themes").expect("view");
    let children = &view.nodes[0].children;
    let text = children
        .iter()
        .find(|node| node.id == "theme_name")
        .expect("theme_name");
    let choice = children
        .iter()
        .find(|node| node.id == "theme_choice")
        .expect("theme_choice");
    for node in [text, choice] {
        assert_eq!(
            node.extensions
                .get(raven_setup::sdk::BINDING_EXTENSION)
                .expect("binding"),
            &json!({"capability": "themes.set", "argument": "name"})
        );
    }
    assert_eq!(
        choice
            .extensions
            .get(raven_setup::sdk::OPTIONS_EXTENSION)
            .expect("options"),
        &json!({"capability": "themes.list", "result_path": "themes"})
    );
    assert_eq!(
        choice
            .extensions
            .get(raven_setup::sdk::CHOICE_LIST_EXTENSION),
        Some(&json!(true))
    );
    assert!(choice.required.as_ref().is_some_and(|features| {
        features
            .iter()
            .any(|feature| feature == raven_setup::sdk::CHOICE_LIST_FEATURE)
    }));
    assert!(choice.fallback.is_some(), "radio fallback is declared");
    let _ = std::fs::remove_dir_all(&root);
}
