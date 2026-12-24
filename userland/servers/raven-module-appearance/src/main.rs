// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Executable entry point for the Raven Setup Appearance module.

use std::path::PathBuf;
use std::process::ExitCode;

use raven_module_appearance::{AppearanceModule, manifest};

/// Resolve the theme path from `--theme`, `RAVEN_SETUP_THEME_PATH` or the default.
fn theme_path() -> PathBuf {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--theme" {
            if let Some(path) = args.next() {
                return PathBuf::from(path);
            }
        } else if let Some(path) = arg.strip_prefix("--theme=") {
            return PathBuf::from(path);
        }
    }
    std::env::var_os("RAVEN_SETUP_THEME_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/etc/raven/theme.toml"))
}

fn main() -> ExitCode {
    let mut module = AppearanceModule::new(theme_path());
    match raven_setup::sdk::serve(&mut module, &manifest()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("raven-module-appearance: {error}");
            ExitCode::from(2)
        }
    }
}
