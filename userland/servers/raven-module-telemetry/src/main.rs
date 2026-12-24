// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Executable entry point for the Raven Setup Telemetry module.

use std::process::ExitCode;

use raven_module_telemetry::{TelemetryModule, manifest};

fn main() -> ExitCode {
    let mut module = TelemetryModule::live();
    match raven_setup::sdk::serve(&mut module, &manifest()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("raven-module-telemetry: {error}");
            ExitCode::from(2)
        }
    }
}
