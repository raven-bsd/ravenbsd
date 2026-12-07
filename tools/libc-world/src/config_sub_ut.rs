// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use super::*;
use crate::testutil::{TempDir, write};

const TRIPLE: &str = "x86_64-unknown-ravenbsd";
const BUILD: &str = "x86_64-pc-linux-gnu";

fn write_script(path: &Path, body: &str) {
    write(path, body);
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("mode");
}

fn rejecting_sub(path: &Path) {
    write_script(
        path,
        "#!/bin/sh\ncase \"$1\" in\n  x86_64-pc-linux-gnu) echo \"$1\" ;;\n  *) echo \"Invalid configuration \\`$1'\" >&2; exit 1 ;;\nesac\n",
    );
}

fn run(path: &Path, arg: &str) -> std::process::Output {
    Command::new(path)
        .arg(arg)
        .output()
        .expect("run config.sub")
}

#[test]
fn a_rejecting_config_sub_is_shimmed_to_accept_the_raven_triple() {
    let temp = TempDir::new("config-sub-reject");
    let sub = temp.join("build-aux/config.sub");
    rejecting_sub(&sub);

    let shimmed = prepare(temp.path(), TRIPLE).expect("prepare");

    assert_eq!(shimmed, vec![sub.clone()]);
    let output = run(&sub, TRIPLE);
    assert!(output.status.success(), "known triple must be accepted");
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), TRIPLE);
}

#[test]
fn the_shim_delegates_every_other_triple_to_the_packaged_copy() {
    let temp = TempDir::new("config-sub-delegate");
    let sub = temp.join("config/config.sub");
    rejecting_sub(&sub);

    prepare(temp.path(), TRIPLE).expect("prepare");

    let output = run(&sub, BUILD);
    assert!(output.status.success(), "delegated build triple must pass");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        BUILD,
        "the packaged canonicalisation is preserved"
    );
    assert!(sub.with_file_name("config.sub.raven-real").is_file());
}

#[test]
fn the_shim_still_rejects_a_triple_the_packaged_copy_rejects() {
    let temp = TempDir::new("config-sub-reject-unknown");
    let sub = temp.join("config.sub");
    rejecting_sub(&sub);

    prepare(temp.path(), TRIPLE).expect("prepare");

    let output = run(&sub, "mips-unknown-plan9");
    assert!(
        !output.status.success(),
        "the shim must not turn a real config.sub rejection into a success"
    );
}

#[test]
fn an_accepting_config_sub_is_left_untouched() {
    let temp = TempDir::new("config-sub-accept");
    let sub = temp.join("build-aux/config.sub");
    write_script(&sub, "#!/bin/sh\necho \"$1\"\n");
    let before = fs::read(&sub).expect("read");

    let shimmed = prepare(temp.path(), TRIPLE).expect("prepare");

    assert!(shimmed.is_empty());
    assert_eq!(fs::read(&sub).expect("read"), before);
    assert!(!sub.with_file_name("config.sub.raven-real").exists());
}

#[test]
fn preparing_twice_shims_each_copy_once() {
    let temp = TempDir::new("config-sub-idempotent");
    let sub = temp.join("build-aux/config.sub");
    rejecting_sub(&sub);

    prepare(temp.path(), TRIPLE).expect("first");
    let second = prepare(temp.path(), TRIPLE).expect("second");

    assert!(second.is_empty(), "an already shimmed copy is accepted");
    let output = run(&sub, TRIPLE);
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), TRIPLE);
}

#[test]
fn the_shim_delegates_to_a_non_executable_packaged_copy() {
    let temp = TempDir::new("config-sub-non-exec");
    let sub = temp.join("config.sub");
    // Release archives do not always carry the exec bit; configure runs the copy with
    // $SHELL, so the shim must do the same rather than exec it directly.
    write(
        &sub,
        "#!/bin/sh\ncase \"$1\" in\n  x86_64-pc-linux-gnu) echo \"$1\" ;;\n  *) exit 1 ;;\nesac\n",
    );

    prepare(temp.path(), TRIPLE).expect("prepare");

    let output = run(&sub, BUILD);
    assert!(output.status.success(), "shell-delegated copy must run");
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), BUILD);
}

#[test]
fn a_wrapper_keeps_its_configfsf_sibling_working() {
    let temp = TempDir::new("config-sub-gmp-wrapper");
    // GNU MP, MPFR and MPC ship a config.sub wrapper that derives configfsf.sub from
    // its own name; renaming the wrapper breaks it, so only the inner copy may be shimmed.
    write_script(
        &temp.join("config.sub"),
        "#!/bin/sh\nconfigfsf_sub=\"`echo \\\"$0\\\" | sed 's/config.sub$/configfsf.sub/'`\"\n\
if test \"$configfsf_sub\" = \"$0\"; then echo cannot-derive 1>&2; exit 1; fi\n\
exec /bin/sh \"$configfsf_sub\" \"$@\"\n",
    );
    write_script(
        &temp.join("configfsf.sub"),
        "#!/bin/sh\ncase \"$1\" in\n  sun4|x86_64-pc-linux-gnu) echo \"$1\" ;;\n  *) exit 1 ;;\nesac\n",
    );

    let shimmed = prepare(temp.path(), TRIPLE).expect("prepare");

    assert_eq!(shimmed, vec![temp.join("configfsf.sub")]);
    assert!(!temp.join("config.sub.raven-real").exists());
    for argument in [TRIPLE, "sun4"] {
        let output = run(&temp.join("config.sub"), argument);
        assert!(
            output.status.success(),
            "wrapper must pass `{argument}` through"
        );
    }
}

#[test]
fn every_packaged_copy_is_prepared() {
    let temp = TempDir::new("config-sub-many");
    let top = temp.join("config.sub");
    let nested = temp.join("sub/conftools/config.sub");
    rejecting_sub(&top);
    rejecting_sub(&nested);

    let mut shimmed = prepare(temp.path(), TRIPLE).expect("prepare");
    shimmed.sort();

    assert_eq!(shimmed, vec![top, nested]);
}
