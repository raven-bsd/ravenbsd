// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Executable entry point for the Raven Setup Services module.

use std::process::ExitCode;

use raven_module_services::{ServicesModule, manifest};

fn main() -> ExitCode {
    let mut module = ServicesModule::live();
    match raven_setup::sdk::serve(&mut module, &manifest()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("raven-module-services: {error}");
            ExitCode::from(2)
        }
    }
}
