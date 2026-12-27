// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Compile the selected unmodified Terminus 4.49.1 BDF faces into compact
//! row-aligned glyph tables and a shared Unicode lookup table.

use std::env;
use std::path::PathBuf;

#[path = "fontgen/mod.rs"]
mod fontgen;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let font_dir = manifest_dir.join("terminus");
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    if let Err(error) = fontgen::generate(&font_dir, &out_dir) {
        panic!("raven-fb: Terminus BDF conversion failed: {error}");
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=fontgen/mod.rs");
    for path in fontgen::source_paths(&font_dir) {
        println!("cargo:rerun-if-changed={}", path.display());
    }
}
