// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::path::PathBuf;

use super::{load_service_state, load_services};

fn scratch(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "raven-config-services-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("etc/services.d")).expect("services dir");
    root
}

#[test]
fn lenient_service_state_keeps_observation_working_for_incomplete_graphs() {
    let root = scratch("lenient");
    std::fs::write(
        root.join("etc/services.d/a.toml"),
        "name = \"a\"\ndescription = \"test a\"\nexec = \"/usr/bin/a\"\nneeds = [\"b\"]\n",
    )
    .expect("a");
    std::fs::write(
        root.join("etc/services.d/b.toml"),
        "name = \"b\"\ndescription = \"test b\"\nexec = \"/usr/bin/b\"\nneeds = [\"scheme:missing\"]\n",
    )
    .expect("b");
    let error = load_services(&root).expect_err("strict graph");
    assert!(error.to_string().contains("start order"));
    let state = load_service_state(&root).expect("lenient state");
    assert_eq!(state.manifests.len(), 2);
    assert!(state.manifests.iter().all(|manifest| manifest.enable));
    let _ = std::fs::remove_dir_all(&root);
}
