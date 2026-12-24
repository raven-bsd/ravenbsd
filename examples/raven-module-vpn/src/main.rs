// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Executable entry point for the independent VPN extension package.

use std::process::ExitCode;

use raven_module_vpn::{VpnModule, manifest};

fn main() -> ExitCode {
    let mut module = VpnModule::new();
    match raven_setup::sdk::serve(&mut module, &manifest()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("vpn-module: {error}");
            ExitCode::from(2)
        }
    }
}
