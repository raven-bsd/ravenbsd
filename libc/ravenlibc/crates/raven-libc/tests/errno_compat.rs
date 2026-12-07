// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The Solaris/STREAMS compatibility error names are opt-in and collision-free.
//!
//! The native namespace is the FreeBSD set (`sys/sys/errno.h`
//! @133344405f532bd54ff3629a77d4c4e062f01fdb), which has no `ETIME` or `EBADFD`. The
//! Solaris values (62 and 81) collide with the native `ELOOP` and `ENEEDAUTH`, so the names
//! live behind `_RAVEN_COMPAT_ERRNO` with values outside the native 1..97 range. The rump
//! host translation (`lib/librumpuser/rumpuser_errtrans.c`) is compiled against the native
//! surface and therefore needs no `#undef` workaround.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const COMPAT_MACRO: &str = "_RAVEN_COMPAT_ERRNO";

fn repo_root() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../.."))
}

fn read(relative: &str) -> String {
    let path = repo_root().join(relative);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
}

fn clang() -> String {
    std::env::var("RAVEN_CLANG").unwrap_or_else(|_| "clang".to_string())
}

fn resource_include() -> PathBuf {
    let output = Command::new(clang())
        .args(["-print-resource-dir"])
        .output()
        .unwrap_or_else(|error| panic!("cannot run {}: {error}", clang()));
    assert!(
        output.status.success(),
        "clang -print-resource-dir failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let directory = String::from_utf8_lossy(&output.stdout);
    PathBuf::from(directory.trim()).join("include")
}

fn include_args() -> Vec<String> {
    let root = repo_root();
    vec![
        "--target=x86_64-unknown-ravenbsd".to_string(),
        "-nostdinc".to_string(),
        "-isystem".to_string(),
        resource_include().display().to_string(),
        "-isystem".to_string(),
        root.join("libc/ravenlibc/abi/generated/include")
            .display()
            .to_string(),
        "-isystem".to_string(),
        root.join("libc/ravenlibc/include").display().to_string(),
        "-isystem".to_string(),
        root.join("libc/ravenlibc/arch/x86_64/include")
            .display()
            .to_string(),
    ]
}

fn run_clang(extra: &[&str], source: &str) -> std::process::Output {
    let mut child = Command::new(clang())
        .args(include_args())
        .args(extra)
        .args(["-x", "c", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| panic!("cannot run {}: {error}", clang()));
    child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(source.as_bytes())
        .expect("write probe source");
    child.wait_with_output().expect("clang output")
}

fn macro_dump(extra: &[&str]) -> BTreeMap<String, String> {
    let mut arguments: Vec<&str> = extra.to_vec();
    arguments.extend(["-E", "-dM"]);
    let output = run_clang(&arguments, "#include <errno.h>\n");
    assert!(
        output.status.success(),
        "clang -dM failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    let mut macros = BTreeMap::new();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("#define ") else {
            continue;
        };
        let Some((name, value)) = rest.split_once(' ') else {
            continue;
        };
        macros.insert(name.to_string(), value.trim().to_string());
    }
    macros
}

fn native_values() -> BTreeMap<String, i32> {
    let text = read("libc/ravenlibc/abi/generated/include/bits/errno.h");
    let mut rows = BTreeMap::new();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("#define ") else {
            continue;
        };
        let Some((name, value)) = rest.split_once(' ') else {
            continue;
        };
        if !name.starts_with('E')
            || !name.chars().all(|character| {
                character.is_ascii_uppercase() || character == '_' || character.is_ascii_digit()
            })
        {
            continue;
        }
        let Ok(value) = value.trim().parse::<i32>() else {
            continue;
        };
        rows.insert(name.to_string(), value);
    }
    rows
}

fn temp_source(tag: &str, source: &str) -> PathBuf {
    let directory =
        std::env::temp_dir().join(format!("raven-k600-errno-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&directory)
        .unwrap_or_else(|error| panic!("cannot create {}: {error}", directory.display()));
    let path = directory.join("probe.c");
    std::fs::write(&path, source)
        .unwrap_or_else(|error| panic!("write {}: {error}", path.display()));
    path
}

fn value_of(macros: &BTreeMap<String, String>, name: &str) -> i32 {
    let text = macros
        .get(name)
        .unwrap_or_else(|| panic!("{name} is not defined by the compatibility surface"));
    text.parse::<i32>()
        .unwrap_or_else(|error| panic!("{name} = {text:?} is not a decimal number: {error}"))
}

fn compile_probe(tag: &str, source: &str, extra: &[&str]) {
    let path = temp_source(tag, source);
    let output = Command::new(clang())
        .args(include_args())
        .args(extra)
        .args(["-std=gnu17", "-Wall", "-Wextra", "-Werror", "-fsyntax-only"])
        .arg(Path::new(&path))
        .output()
        .unwrap_or_else(|error| panic!("cannot run {}: {error}", clang()));
    let _ = std::fs::remove_file(&path);
    assert!(
        output.status.success(),
        "the compatibility probe did not compile: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn streams_errno_names_do_not_collide_with_native_values() {
    let native = native_values();
    assert!(!native.is_empty(), "the native errno table is empty");

    let compat = format!("-D{COMPAT_MACRO}=1");
    let macros = macro_dump(&[compat.as_str()]);
    let etime = value_of(&macros, "ETIME");
    let ebadfd = value_of(&macros, "EBADFD");
    for (name, value) in [("ETIME", etime), ("EBADFD", ebadfd)] {
        assert!(
            !(1..=97).contains(&value),
            "{name} = {value} is inside the native FreeBSD range"
        );
        for (native_name, native_value) in &native {
            assert_ne!(
                value, *native_value,
                "{name} = {value} collides with native {native_name}"
            );
        }
    }
    assert_ne!(
        etime, ebadfd,
        "the compatibility names collide with each other"
    );

    let default = macro_dump(&[]);
    assert!(
        !default.contains_key("ETIME")
            && !default.contains_key("EBADFD")
            && !default.contains_key("ENODATA"),
        "the Solaris/STREAMS names leak into the native errno surface"
    );

    compile_probe(
        "streams",
        "#include <errno.h>\nstatic int probe = ETIME + EBADFD + ENODATA;\nint main(void) { return probe == 0; }\n",
        &[compat.as_str()],
    );

    let rump = read("addons/drivers/rump/include/rumpuser_errno.h");
    for line in rump.lines() {
        assert!(
            !line.trim_start().starts_with("#undef"),
            "the rump host header still hides an errno name: {line}"
        );
    }
}
