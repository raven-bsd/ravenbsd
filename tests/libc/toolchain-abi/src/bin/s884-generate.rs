// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! Generate the on-target Rust assertions for the S884 ABI probe from the C
//! headers. The probe runs the generated function inside the target and compares
//! the vendored `libc` declarations against these C-measured values.

use std::path::PathBuf;
use std::process::ExitCode;

use raven_toolchain_abi::s884::{
    c_measure, module_text, parse_module, render_target_check, repo_root,
};

fn main() -> ExitCode {
    let mut arch = None;
    let mut out = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--arch" => arch = args.next(),
            "--out" => out = args.next().map(PathBuf::from),
            other => {
                eprintln!("s884-generate: unknown argument {other}");
                return ExitCode::FAILURE;
            }
        }
    }
    let (Some(arch), Some(out)) = (arch, out) else {
        eprintln!("usage: s884-generate --arch <x86_64|aarch64> --out <path>");
        return ExitCode::FAILURE;
    };
    let repo = repo_root();
    let (constants, records) = parse_module(module_text());
    let c = match c_measure(&repo, &arch, &constants, &records) {
        Ok(c) => c,
        Err(error) => {
            eprintln!("s884-generate: {error}");
            return ExitCode::FAILURE;
        }
    };
    let text = render_target_check(&arch, &constants, &records, &c);
    if let Err(error) = std::fs::write(&out, text) {
        eprintln!("s884-generate: {}: {error}", out.display());
        return ExitCode::FAILURE;
    }
    println!(
        "s884-generate: {arch}: {} constants, {} records -> {}",
        c.constants.len(),
        c.records.len(),
        out.display()
    );
    ExitCode::SUCCESS
}
