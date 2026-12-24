// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Executable entry point for the Raven Setup Security module.

use std::process::ExitCode;

use raven_module_security::{SecurityModule, manifest};

fn main() -> ExitCode {
    let mut module = SecurityModule::live();
    match raven_setup::sdk::serve(&mut module, &manifest()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("raven-module-security: {error}");
            ExitCode::from(2)
        }
    }
}
