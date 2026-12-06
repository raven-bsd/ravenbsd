// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! K600-BUILTINS-SHARED: a shared link through the generated wrapper must export
//! the compiler builtins that its objects use, with default visibility.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use libc_world::testutil::require;
use libc_world::wrapper::{LinkMode, write_wrapper};

fn target_temp(name: &str) -> PathBuf {
    let path =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).expect("temp dir");
    path
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/builtins-shared/div128.c")
        .canonicalize()
        .expect("fixture path")
}

fn clang_resource_dir() -> Option<PathBuf> {
    let output = Command::new("clang")
        .arg("-print-resource-dir")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(PathBuf::from(
        String::from_utf8_lossy(&output.stdout).trim(),
    ))
}

fn run(command: &mut Command) -> std::process::Output {
    command.output().expect("run command")
}

#[test]
fn the_shared_link_exports_the_128_bit_builtins() {
    if !require(&["clang", "readelf", "rustc"]) {
        return;
    }
    let Some(resource) = clang_resource_dir() else {
        eprintln!("SKIP: clang resource dir not found");
        return;
    };
    let archive = resource.join("lib/linux/libclang_rt.builtins-x86_64.a");
    if !archive.is_file() {
        eprintln!("SKIP: {} not found", archive.display());
        return;
    }

    let temp = target_temp("builtins-shared");
    let sysroot = temp.join("sysroot");
    fs::create_dir_all(sysroot.join("usr/lib")).expect("sysroot");
    fs::copy(&archive, sysroot.join("usr/lib/libclang_rt.builtins.a")).expect("builtins archive");

    let wrapper = temp.join("bin/raven-cc");
    write_wrapper(&wrapper, "x86_64", &sysroot, LinkMode::Dynamic).expect("wrapper");

    let object = temp.join("div128.o");
    let compile = run(Command::new(&wrapper)
        .arg("-fPIC")
        .arg("-c")
        .arg(fixture())
        .arg("-o")
        .arg(&object));
    assert!(
        compile.status.success(),
        "compile failed:\n{}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let shared = temp.join("libbuiltins-shared.so");
    let link = run(Command::new(&wrapper)
        .arg("-shared")
        .arg("-o")
        .arg(&shared)
        .arg(&object));
    assert!(
        link.status.success(),
        "shared link failed:\n{}",
        String::from_utf8_lossy(&link.stderr)
    );

    let symbols = run(Command::new("readelf")
        .arg("--dyn-syms")
        .arg("--wide")
        .arg(&shared));
    assert!(
        symbols.status.success(),
        "readelf failed:\n{}",
        String::from_utf8_lossy(&symbols.stderr)
    );
    let text = String::from_utf8_lossy(&symbols.stdout);
    for symbol in ["__umodti3", "__modti3"] {
        let line = text
            .lines()
            .find(|line| line.split_whitespace().last() == Some(symbol))
            .unwrap_or_else(|| {
                panic!("{symbol} is absent from the shared object's .dynsym:\n{text}")
            });
        assert!(line.contains("GLOBAL"), "{symbol} is not global: {line}");
        assert!(
            line.contains("DEFAULT"),
            "{symbol} does not have default visibility: {line}"
        );
        assert!(
            !line.split_whitespace().any(|field| field == "UND"),
            "{symbol} is undefined: {line}"
        );
    }
}
