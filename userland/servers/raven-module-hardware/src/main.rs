// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Executable entry point for the Raven Setup Hardware module.

use std::process::ExitCode;

use raven_module_hardware::{HardwareModule, manifest};

fn main() -> ExitCode {
    let mut module = HardwareModule::live();
    match raven_setup::sdk::serve(&mut module, &manifest()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("raven-module-hardware: {error}");
            ExitCode::from(2)
        }
    }
}
