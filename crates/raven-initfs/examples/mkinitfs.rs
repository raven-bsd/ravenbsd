// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Build an initfs image from host files.
//!
//! Usage: `mkinitfs <out.img> [--base <initfs.img>] <path-in-image>=<host-file>[:<octal-mode>]...`
//! The default mode is `0755` under `/init`, `/bin/` and `/sbin/`, and `0644` elsewhere.

#![forbid(unsafe_code)]

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use raven_initfs::{InitfsBuilder, VerifiedInitfs};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("mkinitfs: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut args = env::args().skip(1).peekable();
    let output = args.next().ok_or_else(usage)?;
    let base = if args.peek().is_some_and(|arg| arg == "--base") {
        args.next();
        let path = args.next().ok_or_else(usage)?;
        Some(fs::read(&path).map_err(|error| format!("{path}: {error}"))?)
    } else {
        None
    };
    if args.peek().is_none() {
        return Err(usage());
    }

    let mut builder = InitfsBuilder::new();
    if let Some(base) = base.as_deref() {
        let base = VerifiedInitfs::parse(base).map_err(|error| format!("base image: {error:?}"))?;
        builder = builder.with_image_epoch(base.image_epoch());
        for entry in base.entries() {
            builder
                .add_file_bytes_with_mtime(entry.path, entry.data, entry.mode, entry.mtime)
                .map_err(|error| format!("{:?}: {error}", entry.path))?;
        }
    }
    for spec in args {
        let (path, host, mode) = parse_spec(&spec)?;
        let data = fs::read(&host).map_err(|error| format!("{}: {error}", host.display()))?;
        builder
            .add_file_bytes(&path, &data, mode)
            .map_err(|error| format!("{:?}: {error}", path))?;
    }

    fs::write(&output, builder.build()).map_err(|error| format!("{output}: {error}"))
}

fn usage() -> String {
    String::from(
        "usage: mkinitfs <out.img> [--base <initfs.img>] <path-in-image>=<host-file>[:<octal-mode>]...\n\
         path-in-image may be hex:<hex-bytes> for a non-UTF-8 name",
    )
}

fn parse_spec(spec: &str) -> Result<(Vec<u8>, PathBuf, u32), String> {
    let (path, rest) = spec.split_once('=').ok_or_else(|| {
        format!("bad file spec '{spec}': expected <path-in-image>=<host-file>[:<mode>]")
    })?;
    let (host, mode) = split_mode(rest);
    let mode = mode.unwrap_or_else(|| default_mode(path));
    let bytes = match path
        .strip_prefix("/hex:")
        .or_else(|| path.strip_prefix("hex:"))
    {
        Some(hex) => decode_hex(hex)?,
        None => path.as_bytes().to_vec(),
    };
    Ok((bytes, PathBuf::from(host), mode))
}

fn decode_hex(text: &str) -> Result<Vec<u8>, String> {
    if !text.len().is_multiple_of(2) {
        return Err(String::from("hex: path must have an even number of digits"));
    }
    let mut bytes = Vec::new();
    for pair in text.as_bytes().chunks(2) {
        let value = |byte: &u8| -> Result<u8, String> {
            match byte {
                b'0'..=b'9' => Ok(byte - b'0'),
                b'a'..=b'f' => Ok(byte - b'a' + 10),
                b'A'..=b'F' => Ok(byte - b'A' + 10),
                _ => Err(String::from("hex: path has a non-hex digit")),
            }
        };
        bytes.push((value(&pair[0])? << 4) | value(&pair[1])?);
    }
    Ok(bytes)
}

/// Split an optional trailing `:<octal-mode>`; anything that is not a valid mode is part of the
/// host file name.
fn split_mode(rest: &str) -> (&str, Option<u32>) {
    if let Some((host, mode_text)) = rest.rsplit_once(':')
        && !mode_text.is_empty()
        && mode_text.chars().all(|character| character.is_digit(8))
        && let Ok(mode) = u32::from_str_radix(mode_text, 8)
        && mode <= 0o170777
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
