// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Image and provider wiring for the Pi 4 HDMI console.
//!
//! These are source/profile invariants the host image builder and the acceptance packet rely on:
//! `fbconsd` must be staged, its service must publish `scheme:fb` as an optional provider, and
//! `consd` must open the framebuffer console it consumes. A missing registration fails here
//! before the image or the board run can hide it.

use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .expect("repository root")
}

fn read(relative: &str) -> String {
    let path = root().join(relative);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn require(source: &str, needle: &str, what: &str) {
    assert!(source.contains(needle), "{what}: missing `{needle}`");
}

#[test]
fn pi4_release_stages_the_provider_binary_and_service() {
    let userspace = read("profiles/pi4-release.d/20-userspace.toml");
    require(
        &userspace,
        "package = \"raven-fbconsd\"",
        "20-userspace.toml",
    );
    require(&userspace, "path = \"/usr/libexec/fbconsd\"", "20-userspace.toml");
    require(
        &userspace,
        "src = \"profiles/pi4-release.d/fbconsd.manifest\"",
        "20-userspace.toml",
    );
    require(
        &userspace,
        "path = \"/etc/services.d/fbconsd.toml\"",
        "20-userspace.toml",
    );
}

#[test]
fn the_provider_service_is_optional_and_publishes_the_scheme() {
    for relative in [
        "profiles/pi4-release.d/fbconsd.manifest",
        "userland/init/services/fbconsd.toml",
    ] {
        let manifest = read(relative);
        require(&manifest, "name = \"fbconsd\"", relative);
        require(&manifest, "exec = \"/usr/libexec/fbconsd\"", relative);
        require(&manifest, "provides = [\"scheme:fb\"]", relative);
        require(&manifest, "required = false", relative);
        require(&manifest, "enable = true", relative);
    }
}

#[test]
fn consd_orders_after_and_opens_the_framebuffer_console() {
    let manifest = read("profiles/pi4-release.d/consd.manifest");
    require(&manifest, "scheme:fb", "consd.manifest");
    require(&manifest, "scheme:kbd", "consd.manifest");

    let main = read("userland/servers/consd/src/main.rs");
    require(&main, "fb:console", "consd main");
    require(&main, "kbd:console", "consd main");
}

#[test]
fn the_provider_registers_the_fb_scheme_and_forwards_raw_bytes_to_debug_write() {
    let main = read("userland/servers/fbconsd/src/main.rs");
    require(&main, "Server::register(\"fb\")", "fbconsd main");
    require(&main, "raven_rt::debug_write", "fbconsd main");
    require(&main, "forward(buffer", "fbconsd main");
    assert!(
        !main.contains("TextScreen") && !main.contains(".apply("),
        "fbconsd must not parse or filter the terminal byte stream"
    );
}
