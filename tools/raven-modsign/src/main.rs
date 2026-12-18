// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host-side signing for boot-loaded Raven kernel modules.

use std::env;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{self, ExitCode};

use ed25519_dalek::{Signer, SigningKey};
use raven_module::{ModuleMetadata, pack_signed_module};
use zeroize::Zeroizing;

const USAGE: &str = "usage: raven-modsign NAME ABI BUILD_ID_HEX KEY_ID SEED_FILE ELF OUTPUT [DEPENDENCY ...]\n\
     SEED_FILE holds a raw 32-byte Ed25519 seed; list dependencies in ascending order.";

fn main() -> ExitCode {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    if args.len() == 1 && args[0] == "--help" {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    match sign(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("raven-modsign: {error}");
            ExitCode::FAILURE
        }
    }
}

fn sign(args: &[OsString]) -> Result<(), Box<dyn std::error::Error>> {
    let [name, abi, build, key, seed, elf, output, dependencies @ ..] = args else {
        return Err(USAGE.into());
    };
    let dependencies = dependencies
        .iter()
        .map(|name| text(name))
        .collect::<Result<Vec<_>, _>>()?;
    let metadata = ModuleMetadata {
        name: text(name)?,
        dependencies: &dependencies,
        abi: text(abi)?.parse()?,
        key: text(key)?.parse()?,
        build: build_id(text(build)?)?,
    };
    let image = fs::read(elf)?;
    let manifest = metadata
        .encode(&image)
        .map_err(|error| format!("cannot encode manifest: {error:?}"))?;

    let mut payload = Zeroizing::new([0u8; 32]);
    let mut input = File::open(seed)?;
    input
        .read_exact(&mut *payload)
        .map_err(|error| format!("cannot read 32-byte signing seed: {error}"))?;
    let mut extra = Zeroizing::new([0u8; 1]);
    if input.read(&mut *extra)? != 0 {
        return Err("signing seed must contain exactly 32 bytes".into());
    }
    let signer = SigningKey::from_bytes(&payload);
    let signature = signer.sign(&manifest).to_bytes();
    let package = pack_signed_module(&manifest, &signature, &image)
        .map_err(|error| format!("cannot assemble package: {error:?}"))?;
    publish(Path::new(output), &package)?;
    Ok(())
}

fn text(arg: &OsString) -> Result<&str, &'static str> {
    arg.to_str().ok_or("metadata arguments must be UTF-8")
}

fn build_id(value: &str) -> Result<[u8; 32], &'static str> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("build ID must be exactly 64 hexadecimal digits");
    }
    let mut bytes = [0; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[2 * index..2 * index + 2], 16)
            .map_err(|_| "invalid build ID")?;
    }
    Ok(bytes)
}

fn publish(output: &Path, package: &[u8]) -> io::Result<()> {
    let temporary = output.with_file_name(format!(".raven-modsign.{}.tmp", process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let result = (|| {
        file.write_all(package)?;
        file.sync_all()?;
        drop(file);
        // A hard link publishes the complete file without replacing an earlier package.
        fs::hard_link(&temporary, output)
    })();
    let cleanup = fs::remove_file(&temporary);
    result.and(cleanup)
}
