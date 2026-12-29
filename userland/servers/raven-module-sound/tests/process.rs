// SPDX-License-Identifier: BSD-3-Clause
//! Validate the actual executable's SDK framing without requiring a device.
use raven_setup::{
    registry::{ProcessModuleBackend, SetupModule},
    sdk::ModuleManifest,
    wire::ProtocolRange,
};

#[test]
fn module_negotiates_and_acknowledges_preview_release() {
    let manifest = ModuleManifest::parse_toml(include_str!("../module.toml")).unwrap();
    let mut backend = ProcessModuleBackend::spawn(
        std::path::Path::new(env!("CARGO_BIN_EXE_raven-module-sound")),
        &manifest,
        ProtocolRange::CURRENT,
    )
    .unwrap();
    assert_eq!(backend.descriptor().unwrap().id, "sound");
    assert!(backend.supports_preview());
    backend.preview("session", None).unwrap();
}
