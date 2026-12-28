// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

#[test]
fn brush_build_does_not_discover_unrelated_registry_locales() {
    let cmd = brush_command(Path::new("/repo"), vec!["build".into()], "flags".into());
    assert!(
        cmd.env
            .contains(&("UUCORE_TARGET_UTIL".into(), "brush".into()))
    );
    assert!(cmd.env.contains(&("RUSTFLAGS".into(), "flags".into())));
    assert!(
        cmd.env_remove
            .iter()
            .any(|key| key == "CARGO_ENCODED_RUSTFLAGS")
    );
}

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

#[test]
fn build_brush_requires_an_arch() {
    assert!(parse_build(&args(&[])).is_err());
    assert!(parse_build(&args(&["--release"])).is_err());
}

#[test]
fn build_brush_defaults_to_release() {
    let options = parse_build(&args(&["--arch", "x86_64"])).unwrap();
    assert_eq!(options.arch, Arch::X86_64);
    assert!(options.release);
    assert!(
        !parse_build(&args(&["--arch", "x86_64", "--debug"]))
            .unwrap()
            .release
    );
}

#[test]
fn build_brush_maps_every_target() {
    assert_eq!(target_for(Arch::X86_64), "x86_64-unknown-ravenbsd");
    assert_eq!(target_for(Arch::Aarch64), "aarch64-unknown-ravenbsd");
    assert_eq!(target_for(Arch::Riscv64), "riscv64gc-unknown-ravenbsd");
}

#[test]
fn brush_stages_the_arch_path_only() {
    assert_eq!(staged_for(Arch::X86_64), "build/x86_64/brush");
    assert_eq!(staged_for(Arch::Aarch64), "build/aarch64/brush");
    assert_eq!(staged_for(Arch::Riscv64), "build/riscv64/brush");
}

#[test]
fn build_brush_accepts_the_check_only_flag() {
    let options = parse_build(&args(&["--arch", "aarch64", "--check"])).unwrap();
    assert_eq!(options.arch, Arch::Aarch64);
    assert!(options.check);
}

#[test]
fn brush_link_plan_selects_each_arch_dynamic_sysroot() {
    let root = Path::new("/repo");
    let x86 = link_plan(root, Arch::X86_64);
    assert!(x86.contains("-C code-model=small"), "{x86}");
    assert!(x86.contains("build/x86_64/sysroot/lib"), "{x86}");
    let aarch64 = link_plan(root, Arch::Aarch64);
    assert!(aarch64.contains("link-arg=text"), "{aarch64}");
    assert!(!aarch64.contains("link-arg=notext"), "{aarch64}");
    assert!(aarch64.contains("build/aarch64/sysroot/lib"), "{aarch64}");
}

#[test]
fn brush_link_plan_does_not_use_a_linker_script() {
    let root = Path::new("/repo");
    for arch in [Arch::X86_64, Arch::Aarch64] {
        let plan = link_plan(root, arch);
        assert!(!plan.contains("link-arg=-T"), "{arch:?}: {plan}");
        assert!(plan.contains("rust-lld-dynamic.sh"), "{arch:?}: {plan}");
    }
}

#[test]
fn brush_link_plan_is_dynamic_for_every_supported_arch() {
    let root = Path::new("/repo");
    for arch in [Arch::X86_64, Arch::Aarch64] {
        let plan = link_plan(root, arch);
        assert!(plan.contains("-C relocation-model=pic"), "{arch:?}: {plan}");
        assert!(plan.contains("link-arg=-pie"), "{arch:?}: {plan}");
        assert!(plan.contains("link-arg=-Bdynamic"), "{arch:?}: {plan}");
        assert!(
            plan.contains("link-arg=/usr/libexec/ld-elf.so.1"),
            "{arch:?}: {plan}"
        );
        // The shared dynamic userland recipe selects the PIE startup and libc.so.1.
        assert!(plan.contains("rust-lld-dynamic.sh"), "{arch:?}: {plan}");
        assert!(plan.contains("link-arg=-lc"), "{arch:?}: {plan}");
        assert!(
            plan.contains(&format!("build/{}/sysroot/lib", arch.as_str())),
            "{arch:?}: {plan}"
        );
        assert!(
            !plan.contains("relocation-model=static"),
            "{arch:?}: {plan}"
        );
        for static_input in [
            "/crt1.o",
            "/crti.o",
            "/crtn.o",
            "/libc.a",
            "brush-x86_64.ld",
            "brush-aarch64.ld",
        ] {
            assert!(
                !plan.contains(static_input),
                "{arch:?} must not link {static_input}: {plan}"
            );
        }
    }
}

#[test]
fn a_missing_linker_script_is_not_required() {
    // The dynamic recipe never falls back to an lld-default link script: it uses the shared
    // user linker wrapper, so a checkout without xtask/brush-*.ld still has a complete plan.
    let plan = link_plan(Path::new("/repo"), Arch::Aarch64);
    assert!(!plan.contains("brush-aarch64.ld"), "{plan}");
    assert!(plan.contains("rust-lld-dynamic.sh"), "{plan}");
}

#[test]
fn build_brush_rejects_an_unknown_flag() {
    let error = parse_build(&args(&["--arch", "x86_64", "--wat"])).unwrap_err();
    assert!(error.to_string().contains("--wat"));
}

#[test]
fn only_the_build_brush_pair_is_intercepted() {
    assert!(try_run(&args(&["build", "user", "--arch", "x86_64"])).is_none());
    assert!(try_run(&args(&["qtest", "--case", "shell-brush"])).is_none());
}

#[test]
fn shell_brush_is_rewritten_to_the_payload_path() {
    let rewritten = rewrite_qtest(args(&[
        "qtest",
        "--case",
        "shell-brush",
        "--arch",
        "x86_64",
    ]));
    assert_eq!(rewritten[2], "tests/brush/shell-brush.toml");
    assert_eq!(rewritten[3], "--arch");
}

#[test]
fn other_qtest_cases_are_untouched() {
    let original = args(&["qtest", "--case", "shell-session"]);
    assert_eq!(rewrite_qtest(original.clone()), original);
}
