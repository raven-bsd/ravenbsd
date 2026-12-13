// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Copy an existing initfs, replace or add the S804 collector entries and write it back.
//!
//! Usage: `overlay <source.img> <output.img> <path-in-image>=<host-file>[:<octal-mode>]...`
//! Every source entry keeps its bytes, mode and mtime unless a spec names the same path; added
//! entries use the image epoch, so the result is deterministic for a fixed source and inputs.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use raven_initfs::{Initfs, InitfsBuilder};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("overlay: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut args = env::args_os().skip(1);
    let source = args.next().ok_or_else(usage)?;
    let output = args.next().ok_or_else(usage)?;
    let specs: Vec<String> = args
        .map(|value| {
            value
                .into_string()
                .map_err(|_| String::from("file spec is not UTF-8"))
        })
        .collect::<Result<_, _>>()?;
    if specs.is_empty() {
        return Err(usage());
    }

    let mut replacements: BTreeMap<Vec<u8>, (PathBuf, u32)> = BTreeMap::new();
    for spec in &specs {
        let (path, host, mode) = parse_spec(spec)?;
        replacements.insert(path.into_bytes(), (host, mode));
    }

    let source_path = PathBuf::from(source);
    let bytes = fs::read(&source_path)
        .map_err(|error| format!("{}: {error}", source_path.to_string_lossy()))?;
    let initfs = Initfs::parse(&bytes)
        .map_err(|error| format!("{}: {error}", source_path.to_string_lossy()))?;

    fs::write(&output, overlay(&initfs, replacements)?)
        .map_err(|error| format!("{}: {error}", output.to_string_lossy()))?;
    Ok(())
}

fn overlay(
    initfs: &Initfs<'_>,
    mut replacements: BTreeMap<Vec<u8>, (PathBuf, u32)>,
) -> Result<Vec<u8>, String> {
    let mut builder = InitfsBuilder::new().with_image_epoch(initfs.image_epoch());
    for entry in initfs.entries() {
        match replacements.remove(entry.path) {
            Some((host, mode)) => {
                let data =
                    fs::read(&host).map_err(|error| format!("{}: {error}", host.display()))?;
                builder
                    .add_file_bytes(entry.path, &data, mode)
                    .map_err(|error| format!("{:?}: {error}", entry.path))?;
            }
            None => {
                builder
                    .add_file_bytes_with_mtime(entry.path, entry.data, entry.mode, entry.mtime)
                    .map_err(|error| format!("{:?}: {error}", entry.path))?;
            }
        }
    }
    for (path, (host, mode)) in replacements {
        let data = fs::read(&host).map_err(|error| format!("{}: {error}", host.display()))?;
        builder
            .add_file_bytes(&path, &data, mode)
            .map_err(|error| format!("{path:?}: {error}"))?;
    }

    Ok(builder.build())
}

fn usage() -> String {
    String::from(
        "usage: overlay <source.img> <output.img> <path-in-image>=<host-file>[:<octal-mode>]...",
    )
}

fn parse_spec(spec: &str) -> Result<(String, PathBuf, u32), String> {
    let (path, rest) = spec.split_once('=').ok_or_else(|| {
        format!("bad file spec '{spec}': expected <path-in-image>=<host-file>[:<mode>]")
    })?;
    let (host, mode) = split_mode(rest);
    let mode = mode.unwrap_or_else(|| default_mode(path));
    Ok((String::from(path), PathBuf::from(host), mode))
}

fn split_mode(rest: &str) -> (&str, Option<u32>) {
    if let Some((host, mode_text)) = rest.rsplit_once(':')
        && !mode_text.is_empty()
        && mode_text.chars().all(|character| character.is_digit(8))
        && let Ok(mode) = u32::from_str_radix(mode_text, 8)
        && mode <= 0o7777
    {
        return (host, Some(mode));
    }
    (rest, None)
}

fn default_mode(path: &str) -> u32 {
    if path == "/init" || path.starts_with("/bin/") || path.starts_with("/sbin/") {
        0o755
    } else {
        0o644
    }
}

#[cfg(test)]
#[path = "overlay_ut.rs"]
mod tests;
