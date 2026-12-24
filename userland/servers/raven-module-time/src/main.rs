// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Executable entry point for the Raven Setup Date & Time module.

use std::process::ExitCode;

use raven_module_time::{TimeModule, manifest};

fn main() -> ExitCode {
    let mut module = TimeModule::live();
    match raven_setup::sdk::serve(&mut module, &manifest()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("raven-module-time: {error}");
            ExitCode::from(2)
        }
    }
}
