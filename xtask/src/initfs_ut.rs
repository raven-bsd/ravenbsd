// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Initfs packing and uutils staging-detection tests.

use super::*;
use crate::profiles::{Boot, File, Image, Initfs as InitfsSpec, Profile, Program};
use raven_initfs::Initfs;

#[test]
fn pi4_bsp_uses_pinned_files_and_current_product_checkout() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("product");
    let bsp = temp.path().join("bsp");
    fs::create_dir_all(root.join("build")).unwrap();
    fs::create_dir_all(bsp.join("apps/pwm-audio")).unwrap();
    let manifest = "members = [\"crates/*\", \"apps/*\"]\n";
    fs::write(bsp.join("Cargo.toml"), manifest).unwrap();
    fs::write(bsp.join("apps/pwm-audio/Cargo.toml"), "../../../ravenbsd/").unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(&bsp)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        String::from_utf8(output.stdout).unwrap()
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    let tree = git(&["write-tree"]);
    fs::write(bsp.join("Cargo.toml"), "local change").unwrap();
    let stage = stage_pwm_bsp(&root, &bsp, tree.trim()).unwrap();
    assert_eq!(
        fs::read_to_string(stage.join("Cargo.toml")).unwrap(),
        manifest
    );
    assert_eq!(
        stage
            .join("apps/pwm-audio/../../../ravenbsd")
            .canonicalize()
            .unwrap(),
        root.canonicalize().unwrap()
    );
}

#[test]
fn pi4_release_stages_hosted_genet_and_its_licenses() {
    assert_hosted_genet_profile("pi4-release");
}

#[test]
fn pi4_rootfs_stages_hosted_genet_and_its_licenses() {
    assert_hosted_genet_profile("pi4-rootfs");
}

#[test]
fn pi4_ufs_service_selects_root_after_the_firmware_boot_partition() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let profile = Profile::load(root, "pi4-rootfs").unwrap();
    let staged = profile
        .initfs
        .files
        .iter()
        .find(|file| file.path == "/etc/services.d/fsd-ufs.toml")
        .expect("staged UFS service");
    let manifest: toml::Value =
        toml::from_str(&fs::read_to_string(root.join(&staged.src)).unwrap()).unwrap();
    // image::build_pi4_sd puts FAT BOOT first and UFS ROOT second.
    // blockd exposes GPT entry numbers starting at one; zero is the entire disk.
    assert_eq!(manifest["env"]["FSD_UFS_DEVICE"].as_str(), Some("block:0"));
    assert_eq!(manifest["env"]["FSD_UFS_PARTITION"].as_str(), Some("2"));
    assert_eq!(manifest["env"]["FSD_UFS_READ_ONLY"].as_str(), Some("0"));
}

#[test]
fn pi4_driver_children_can_open_the_late_platform_scheme() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    for name in ["pi4-release", "pi4-rootfs", "pi4-eink"] {
        let profile = Profile::load(root, name).unwrap();
        let launcher = profile
            .initfs
            .files
            .iter()
            .find(|file| file.path == "/etc/services.d/devd.toml")
            .unwrap();
        let manifest: toml::Value =
            toml::from_str(&fs::read_to_string(root.join(&launcher.src)).unwrap()).unwrap();
        assert!(
            manifest
                .get("namespace")
                .and_then(toml::Value::as_array)
                .is_some_and(|names| names.iter().any(|name| name.as_str() == Some("plat"))),
            "{name}: devd children need an inherited grant for late plat:"
        );
        assert!(
            !manifest["needs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|need| need.as_str() == Some("scheme:plat")),
            "{name}: devd must launch its provider before waiting for plat:"
        );
    }
}

fn assert_hosted_genet_profile(name: &str) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let profile = Profile::load(root, name).unwrap();
    let driver_table = profile
        .initfs
        .files
        .iter()
        .find(|file| file.path == "/etc/drivers.toml")
        .unwrap();
    let table: toml::Value =
        toml::from_str(&fs::read_to_string(root.join(&driver_table.src)).unwrap()).unwrap();
    let driver = table
        .get("driver")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .find(|driver| driver.get("name").and_then(toml::Value::as_str) == Some("genet"))
        .unwrap();
    assert_eq!(driver.get("exec").unwrap().as_str(), Some("/usr/libexec/genet"));
    let args = driver.get("args").unwrap().as_array().unwrap();
    for token in [
        "bar=0",
        "resources=dma+irq",
        "dma_size=1048576",
        "slots=platform",
    ] {
        assert!(
            args.iter().any(|arg| arg.as_str() == Some(token)),
            "{token}"
        );
    }
    assert!(
        args.iter().all(|arg| {
            let value = arg.as_str().unwrap();
            !value.starts_with("phy=") && !value.starts_with("phy_mode=")
        }),
        "PHY address and mode must come from the matched device tree"
    );
    assert!(!profile.initfs.programs.iter().any(|p| p.package == "genet"));
    for (name, destination, mode) in [
        ("bin/rump-host", "/usr/libexec/genet", 0o755),
        ("NOTICE", "/usr/share/licenses/rump-genet/NOTICE", 0o644),
        (
            "SOURCE-LICENSES.txt",
            "/usr/share/licenses/rump-genet/SOURCE-LICENSES.txt",
            0o644,
        ),
        (
            "manifest.json",
            "/usr/share/licenses/rump-genet/manifest.json",
            0o644,
        ),
        (
            "licenses/BSD-2-Clause.txt",
            "/usr/share/licenses/rump-genet/licenses/BSD-2-Clause.txt",
            0o644,
        ),
        (
            "licenses/BSD-3-Clause.txt",
            "/usr/share/licenses/rump-genet/licenses/BSD-3-Clause.txt",
            0o644,
        ),
    ] {
        assert!(
            profile.initfs.files.iter().any(|f| {
                f.src == format!("build/rump-host-aarch64-genet-dynamic/{name}")
                    && f.path == destination
                    && f.mode == mode
                    && f.generated
            }),
            "{name}"
        );
    }
}

fn profile(files: &[(&str, &str)]) -> Profile {
    Profile {
        name: "test".to_string(),
        initfs: InitfsSpec {
            programs: Vec::new(),
            program_overrides: Vec::new(),
            file_overrides: Vec::new(),
            files: files
                .iter()
                .map(|(src, path)| File {
                    src: (*src).to_string(),
                    path: (*path).to_string(),
                    mode: 0o755,
                    uid: 0,
                    gid: 0,
                    generated: true,
                })
                .collect(),
            release: false,
            dynamic: false,
            dynamic_override: None,
        },
        image: Image::default(),
        boot: Boot {
            cmdline: "console=ttyS0".to_string(),
            log_level: "info".to_string(),
        },
    }
}

fn program(package: &str, path: &str) -> Program {
    Program {
        package: package.to_string(),
        path: path.to_string(),
        mode: 0o755,
        features: Vec::new(),
    }
}

#[test]
fn every_userspace_program_links_dynamically_except_kernel_bootstrap_init() {
    for package in [
        "curl",
        "ed",
        "man",
        "raven-date",
        "raven-grep",
        "raven-hostname",
        "raven-ps",
        "raven-rsh",
        "raven-sleep",
        "raven-svcctl",
        "raven-uname",
        "wget",
    ] {
        assert!(
            !program_is_static(&program(package, "/usr/bin/tool")),
            "{package} must be dynamic"
        );
    }
    assert!(!program_is_static(&program("raven-getty", "/usr/libexec/getty")));
    assert!(!program_is_static(&program("login", "/usr/bin/login")));
    assert!(!program_is_static(&program("raven-other", "/usr/bin/other")));
    assert!(!program_is_static(&program("raven-vfsd", "/usr/libexec/vfsd")));
    assert!(!program_is_static(&program("raven-blockd", "/usr/libexec/blockd")));
    assert!(!program_is_static(&program("raven", "/usr/bin/raven")));
    assert!(program_is_static(&program("raven-init", "/init")));
}

#[test]
fn packed_image_round_trips_through_the_reader() {
    let mut builder = InitfsBuilder::new();
    builder.add_file("/init", b"init-binary", 0o755).unwrap();
    builder
        .add_file("/usr/bin/uname", b"uname-binary", 0o755)
        .unwrap();
    let image = builder.build();
    let parsed = Initfs::parse(&image).unwrap();
    assert_eq!(parsed.len(), 2);
    let init = parsed.get("/init").unwrap();
    assert_eq!(init.data, b"init-binary");
    assert_eq!(init.mode, 0o755);
    let uname = parsed.get("/usr/bin/uname").unwrap();
    assert_eq!(uname.data, b"uname-binary");
}

#[test]
fn release_user_programs_follow_the_profile_without_an_override() {
    assert!(release_user_programs(true, None));
    assert!(!release_user_programs(false, None));
}

#[test]
fn release_user_programs_env_overrides_the_profile() {
    assert!(release_user_programs(false, Some("1")));
    assert!(!release_user_programs(true, Some("0")));
    // Unrecognised values do not silently override the profile.
    assert!(release_user_programs(true, Some("true")));
    assert!(!release_user_programs(false, Some("true")));
}

#[test]
fn extra_file_keeps_its_mode_and_contents() {
    let mut builder = InitfsBuilder::new();
    builder.add_file("/etc/example", b"value\n", 0o640).unwrap();
    let image = builder.build();
    let parsed = Initfs::parse(&image).unwrap();
    let file = parsed.get("/etc/example").unwrap();
    assert_eq!(file.data, b"value\n");
    assert_eq!(file.mode, 0o640);
}

#[test]
fn only_the_matching_arch_uutils_tree_is_detected() {
    assert_eq!(
        uutils_source_name(Arch::X86_64, "build/x86_64/uutils/ls"),
        Some("ls")
    );
    assert_eq!(
        uutils_source_name(Arch::Aarch64, "build/aarch64/uutils/cat"),
        Some("cat")
    );
    assert_eq!(
        uutils_source_name(Arch::X86_64, "build/aarch64/uutils/ls"),
        None
    );
    assert_eq!(
        uutils_source_name(Arch::X86_64, "build/x86_64/uutils/"),
        None
    );
    assert_eq!(
        uutils_source_name(Arch::X86_64, "build/x86_64/uutils/sub/ls"),
        None
    );
    assert_eq!(
        uutils_source_name(Arch::Aarch64, "build/{arch}/uutils/ls"),
        Some("ls")
    );
    assert_eq!(uutils_source_name(Arch::X86_64, "services/ls.toml"), None);
}

#[test]
fn a_partial_uutils_tree_reports_only_the_missing_names() {
    let profile = profile(&[
        ("build/x86_64/uutils/ls", "/usr/bin/ls"),
        ("build/x86_64/uutils/cat", "/usr/bin/cat"),
        ("etc/example", "/etc/example"),
    ]);
    let exists = |source: &str| source.ends_with("/ls");
    assert_eq!(uutils_missing(&profile, Arch::X86_64, exists), ["cat"]);
}

#[test]
fn a_complete_uutils_tree_needs_no_build() {
    let profile = profile(&[("build/x86_64/uutils/ls", "/usr/bin/ls")]);
    assert!(uutils_missing(&profile, Arch::X86_64, |_| true).is_empty());
}

#[test]
fn an_empty_uutils_tree_reports_every_required_name_once() {
    let profile = profile(&[
        ("build/x86_64/uutils/ls", "/usr/bin/ls"),
        ("build/x86_64/uutils/cat", "/usr/bin/cat"),
        ("build/x86_64/uutils/ls", "/usr/bin/ls-again"),
    ]);
    assert_eq!(
        uutils_missing(&profile, Arch::X86_64, |_| false),
        ["ls", "cat"]
    );
}

#[test]
fn non_uutils_profile_files_do_not_trigger_the_slice_build() {
    let profile = profile(&[("etc/example", "/etc/example")]);
    assert!(uutils_missing(&profile, Arch::X86_64, |_| false).is_empty());
}

#[test]
fn libc_outputs_are_arch_specific_and_ordered() {
    assert_eq!(
        libc_missing(Arch::X86_64, false, |_| false),
        [
            "build/x86_64/libc.a",
            "build/x86_64/crt1.o",
            "build/x86_64/crti.o",
            "build/x86_64/crtn.o"
        ]
    );
    assert_eq!(
        libc_missing(Arch::Aarch64, false, |_| false),
        [
            "build/aarch64/libc.a",
            "build/aarch64/crt1.o",
            "build/aarch64/crti.o",
            "build/aarch64/crtn.o"
        ]
    );
    assert!(libc_missing(Arch::X86_64, false, |_| true).is_empty());
}

#[test]
fn a_partial_libc_pack_reports_only_the_missing_output() {
    let missing = libc_missing(Arch::X86_64, false, |path| !path.ends_with("crt1.o"));
    assert_eq!(missing, ["build/x86_64/crt1.o"]);
}

#[test]
fn dynamic_stage_files_cover_x86_64_and_aarch64() {
    assert_eq!(
        dynamic_stage_files(Arch::X86_64, true),
        [
            ("/usr/lib/libc.so.1", "build/x86_64/libc.so.1".to_string()),
            (
                "/usr/libexec/ld-elf.so.1",
                "build/x86_64/ld-elf.so.1".to_string()
            ),
        ]
    );
    assert_eq!(
        dynamic_stage_files(Arch::Aarch64, true),
        [
            ("/usr/lib/libc.so.1", "build/aarch64/libc.so.1".to_string()),
            (
                "/usr/libexec/ld-elf.so.1",
                "build/aarch64/ld-elf.so.1".to_string()
            ),
        ]
    );
    assert!(dynamic_stage_files(Arch::X86_64, false).is_empty());
    assert!(dynamic_stage_files(Arch::Aarch64, false).is_empty());
    assert!(dynamic_stage_files(Arch::Riscv64, true).is_empty());
}

#[test]
fn a_dynamic_profile_requires_the_loader_and_libc_prerequisites() {
    let mut profile = profile(&[]);
    profile.initfs.dynamic = true;
    let plan = prerequisite_plan(&profile, Arch::X86_64, |_| false);
    assert_eq!(
        plan.libc,
        [
            "build/x86_64/libc.a",
            "build/x86_64/crt1.o",
            "build/x86_64/crti.o",
            "build/x86_64/crtn.o",
            "build/x86_64/libc.so.1",
            "build/x86_64/ld-elf.so.1",
        ]
    );
    let aarch64 = prerequisite_plan(&profile, Arch::Aarch64, |_| false);
    assert!(
        aarch64
            .libc
            .contains(&"build/aarch64/libc.so.1".to_string())
    );
    assert!(
        aarch64
            .libc
            .contains(&"build/aarch64/ld-elf.so.1".to_string())
    );
    let riscv = prerequisite_plan(&profile, Arch::Riscv64, |_| false);
    assert!(!riscv.libc.iter().any(|path| path.ends_with(".so.1")));
}

#[test]
fn staged_loader_or_dynamic_userland_needs_the_dynamic_runtime() {
    let staged = profile(&[("build/x86_64/ld-elf.so.1", "/usr/libexec/ld-elf.so.1")]);
    assert!(stages_dynamic_runtime(&staged));
    let mut dynamic = profile(&[]);
    dynamic.initfs.dynamic = true;
    assert!(stages_dynamic_runtime(&dynamic));
    let static_profile = profile(&[("etc/profile", "/etc/profile")]);
    assert!(!stages_dynamic_runtime(&static_profile));
}

#[test]
fn a_staged_loader_requires_the_dynamic_prerequisites() {
    // 85-ssh stages the dynamic pair for the static release userland. The purge still has to
    // rebuild the pair and its manifest from the current sources, so a staged loader is a
    // dynamic-runtime profile even when the `/bin` userland stays static.
    let staged = profile(&[
        ("build/x86_64/libc.so.1", "/usr/lib/libc.so.1"),
        ("build/x86_64/ld-elf.so.1", "/usr/libexec/ld-elf.so.1"),
    ]);
    let plan = prerequisite_plan(&staged, Arch::X86_64, |_| false);
    assert!(
        plan.libc.contains(&"build/x86_64/libc.so.1".to_string()),
        "staged loader profile must require libc.so.1: {:?}",
        plan.libc
    );
    assert!(
        plan.libc.contains(&"build/x86_64/ld-elf.so.1".to_string()),
        "staged loader profile must require ld-elf.so.1: {:?}",
        plan.libc
    );
}

#[test]
fn legacy_and_arch_brush_sources_select_the_arch_path() {
    assert!(is_brush_source("build/brush", Arch::X86_64));
    assert!(is_brush_source("build/x86_64/brush", Arch::X86_64));
    assert!(!is_brush_source("build/aarch64/brush", Arch::X86_64));
    assert!(!is_brush_source("build/x86_64/brush", Arch::Aarch64));
    assert!(!is_brush_source("build/x86_64/uutils/ls", Arch::X86_64));
    assert!(!is_brush_source("etc/profile", Arch::X86_64));
}

#[test]
fn brush_is_requested_only_when_the_profile_stages_it() {
    let legacy = profile(&[("build/brush", "/usr/bin/brush")]);
    assert!(brush_requested(&legacy, Arch::X86_64));
    let arch = profile(&[("build/x86_64/brush", "/usr/bin/brush")]);
    assert!(brush_requested(&arch, Arch::X86_64));
    assert!(!brush_requested(&arch, Arch::Aarch64));
    let none = profile(&[("etc/profile", "/etc/profile")]);
    assert!(!brush_requested(&none, Arch::X86_64));
}

#[test]
fn brush_missing_checks_the_arch_path_not_the_legacy_source() {
    let legacy = profile(&[("build/brush", "/usr/bin/brush")]);
    assert!(brush_missing(&legacy, Arch::X86_64, |_| false));
    assert!(!brush_missing(&legacy, Arch::X86_64, |path| {
        path == "build/x86_64/brush"
    }));
    assert!(brush_missing(&legacy, Arch::X86_64, |path| {
        // A stale mutable `build/brush` must not satisfy the prerequisite.
        path == "build/brush"
    }));
}

#[test]
fn source_path_maps_the_arch_placeholder_and_legacy_brush() {
    let root = std::path::Path::new("/repo");
    assert_eq!(
        source_path(root, Arch::X86_64, "build/brush"),
        std::path::PathBuf::from("/repo/build/x86_64/brush")
    );
    assert_eq!(
        source_path(root, Arch::Aarch64, "build/brush"),
        std::path::PathBuf::from("/repo/build/aarch64/brush")
    );
    assert_eq!(
        source_path(root, Arch::X86_64, "build/x86_64/brush"),
        std::path::PathBuf::from("/repo/build/x86_64/brush")
    );
    assert_eq!(
        source_path(root, Arch::Aarch64, "build/{arch}/uutils/ls"),
        std::path::PathBuf::from("/repo/build/aarch64/uutils/ls")
    );
    assert_eq!(
        source_path(root, Arch::X86_64, "build/{arch}/uutils/ls"),
        std::path::PathBuf::from("/repo/build/x86_64/uutils/ls")
    );
    assert_eq!(
        source_path(root, Arch::X86_64, "tests/brush/bash-compat.sh"),
        std::path::PathBuf::from("/repo/tests/brush/bash-compat.sh")
    );
}

#[test]
fn uutils_requested_detects_staged_sources_only() {
    let staged = profile(&[("build/x86_64/uutils/ls", "/usr/bin/ls")]);
    assert!(uutils_requested(&staged, Arch::X86_64));
    assert!(!uutils_requested(&staged, Arch::Aarch64));
    let other = profile(&[("etc/profile", "/etc/profile")]);
    assert!(!uutils_requested(&other, Arch::X86_64));
}

#[test]
fn prerequisite_plan_lists_every_missing_step_once() {
    let staged = profile(&[
        ("build/brush", "/usr/bin/brush"),
        ("build/x86_64/uutils/ls", "/usr/bin/ls"),
        ("build/x86_64/uutils/cat", "/usr/bin/cat"),
        ("build/x86_64/uutils/ls", "/usr/bin/ls-again"),
        ("etc/profile", "/etc/profile"),
    ]);
    let plan = prerequisite_plan(&staged, Arch::X86_64, |_| false);
    assert_eq!(
        plan.libc,
        [
            "build/x86_64/libc.a",
            "build/x86_64/crt1.o",
            "build/x86_64/crti.o",
            "build/x86_64/crtn.o"
        ]
    );
    assert!(plan.brush);
    assert_eq!(plan.uutils, ["ls", "cat"]);

    let complete = prerequisite_plan(&staged, Arch::X86_64, |_| true);
    assert!(complete.libc.is_empty());
    assert!(!complete.brush);
    assert!(complete.uutils.is_empty());

    let no_prerequisites = profile(&[("etc/profile", "/etc/profile")]);
    let plan = prerequisite_plan(&no_prerequisites, Arch::X86_64, |_| false);
    assert!(plan.libc.is_empty());
    assert!(!plan.brush);
    assert!(plan.uutils.is_empty());
}

#[test]
fn missing_fixtures_lists_each_directory_once() {
    let profile = profile(&[
        ("build/fixtures/pi4-release/one.dtb", "/one"),
        ("build/fixtures/pi4-release/other/two.dtb", "/two"),
    ]);
    let missing = missing_fixtures(&profile, |_| false);
    assert_eq!(missing, ["pi4-release"]);
}

#[test]
fn missing_fixtures_skips_existing_sources() {
    let profile = profile(&[("build/fixtures/pi4-release/one.dtb", "/one")]);
    assert!(missing_fixtures(&profile, |_| true).is_empty());
}

#[test]
fn release_userspace_paths_keep_the_cargo_target_caches() {
    let root = Path::new("/repo");
    let x86 = release_userspace_paths(root, Arch::X86_64);
    assert_eq!(
        x86,
        [
            PathBuf::from("/repo/build/x86_64/brush"),
            PathBuf::from("/repo/build/x86_64/uutils"),
            PathBuf::from("/repo/build/x86_64/libc.so.1"),
            PathBuf::from("/repo/build/x86_64/ld-elf.so.1"),
            PathBuf::from("/repo/build/x86_64/loader-manifest.toml"),
        ]
    );
    assert!(!x86.iter().any(|path| path.starts_with("/repo/build/cargo")));
    let arm = release_userspace_paths(root, Arch::Aarch64);
    assert_eq!(
        arm,
        [
            PathBuf::from("/repo/build/aarch64/brush"),
            PathBuf::from("/repo/build/aarch64/uutils"),
            PathBuf::from("/repo/build/aarch64/libc.so.1"),
            PathBuf::from("/repo/build/aarch64/ld-elf.so.1"),
            PathBuf::from("/repo/build/aarch64/loader-manifest.toml"),
        ]
    );
    assert!(!arm.iter().any(|path| path.starts_with("/repo/build/cargo")));
}

#[test]
fn release_purge_removes_staged_outputs_and_keeps_target_caches() {
    let root = std::env::temp_dir().join(format!("raven-k131-purge-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("build/x86_64/uutils")).unwrap();
    std::fs::create_dir_all(root.join("build/cargo/brush-x86_64")).unwrap();
    std::fs::create_dir_all(root.join("build/cargo/uutils-x86_64")).unwrap();
    std::fs::write(root.join("build/x86_64/brush"), b"stale").unwrap();
    std::fs::write(root.join("build/x86_64/uutils/ls"), b"stale").unwrap();
    std::fs::write(root.join("build/cargo/brush-x86_64/artifact"), b"warm").unwrap();
    std::fs::write(root.join("build/cargo/uutils-x86_64/artifact"), b"warm").unwrap();
    // The K131 stale shape: a non-ELF loader plus a manifest from another build.
    std::fs::write(root.join("build/x86_64/ld-elf.so.1"), b"STALE-NOT-ELF").unwrap();
    std::fs::write(root.join("build/x86_64/libc.so.1"), b"stale libc").unwrap();
    std::fs::write(root.join("build/x86_64/loader-manifest.toml"), b"stale").unwrap();

    purge_release_userspace(&root, Arch::X86_64).unwrap();
    for path in release_userspace_paths(&root, Arch::X86_64) {
        assert!(!path.exists(), "{} still exists", path.display());
    }
    // The cargo target caches are reused: cargo fingerprints features and RUSTFLAGS, and the
    // staged outputs are rebuilt from them, so a stale image binary still cannot be packed.
    assert!(root.join("build/cargo/brush-x86_64/artifact").exists());
    assert!(root.join("build/cargo/uutils-x86_64/artifact").exists());
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn libc_stamp_tracks_the_source_hash() {
    let root = std::env::temp_dir().join(format!("raven-k548-libc-stamp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let source = root.join("libc/ravenlibc/crates/raven-libc/src.rs");
    std::fs::create_dir_all(source.parent().expect("parent")).expect("mkdir");
    std::fs::write(&source, b"one").expect("write");
    let stamp = root.join("build/x86_64/libc.stamp");
    std::fs::create_dir_all(stamp.parent().expect("parent")).expect("mkdir");
    let hash = crate::libc_pack::source_hash(&root).expect("hash");
    std::fs::write(
        &stamp,
        format!("format=k441.1\narch=x86_64\nset=server\nsources={hash:016x}\n"),
    )
    .expect("stamp");
    assert!(libc_stamp_current(&root, Arch::X86_64));
    std::fs::write(&source, b"two").expect("rewrite");
    assert!(!libc_stamp_current(&root, Arch::X86_64));
    std::fs::remove_file(&stamp).expect("remove stamp");
    assert!(!libc_stamp_current(&root, Arch::X86_64));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn source_path_resolves_arch_in_any_position() {
    let root = Path::new("/repo");
    assert_eq!(
        source_path(root, Arch::Aarch64, "build/ssh/{arch}/bin/sshd"),
        root.join("build/ssh/aarch64/bin/sshd")
    );
    assert_eq!(
        source_path(root, Arch::X86_64, "build/{arch}/uutils/ls"),
        root.join("build/x86_64/uutils/ls")
    );
}

/// Write one temporary profile and return its repository root.
fn temp_profile(name: &str, programs: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "raven-k600-privilege-{}-{}",
        std::process::id(),
        name
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("profiles")).expect("mkdir profiles");
    std::fs::write(
        root.join("profiles").join(format!("{name}.toml")),
        format!(
            "name = \"{name}\"\n\n[initfs]\n{programs}\n[boot]\ncmdline = \"console=ttyS0\"\nlog_level = \"info\"\n"
        ),
    )
    .expect("write profile");
    root
}

#[test]
fn program_mode_defaults_to_0755_and_an_explicit_setuid_mode_round_trips() {
    let root = temp_profile(
        "program-mode",
        "[[initfs.programs]]\npackage = \"raven-init\"\npath = \"/init\"\n\n\
         [[initfs.programs]]\npackage = \"su\"\npath = \"/usr/bin/su\"\nmode = 0o4755\n",
    );
    let profile = Profile::load(&root, "program-mode").expect("profile");
    assert_eq!(profile.initfs.programs[0].mode, 0o755);
    assert_eq!(profile.initfs.programs[1].mode, 0o4755);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_initfs_packer_carries_each_program_mode() {
    let mut builder = InitfsBuilder::new();
    pack_program(
        &mut builder,
        &Program {
            package: "raven-init".to_string(),
            path: "/init".to_string(),
            mode: 0o755,
            features: Vec::new(),
        },
        b"init",
    )
    .expect("pack init");
    pack_program(
        &mut builder,
        &Program {
            package: "su".to_string(),
            path: "/usr/bin/su".to_string(),
            mode: 0o4755,
            features: Vec::new(),
        },
        b"su",
    )
    .expect("pack su");
    let image = builder.build();
    let initfs = Initfs::parse(&image).expect("parse");
    assert_eq!(initfs.get("/init").expect("init").mode, 0o755);
    assert_eq!(initfs.get("/usr/bin/su").expect("su").mode, 0o4755);
}

fn elf_header(machine: u16) -> Vec<u8> {
    let mut data = vec![0u8; 64];
    data[..4].copy_from_slice(b"\x7fELF");
    data[4] = 2;
    data[5] = 1;
    data[6] = 1;
    data[16..18].copy_from_slice(&2u16.to_le_bytes());
    data[18..20].copy_from_slice(&machine.to_le_bytes());
    data
}

#[test]
fn foreign_arch_elf_is_rejected_for_aarch64() {
    let data = elf_header(62);
    let error = verify_staged_elf(Arch::Aarch64, Path::new("build/ssh/x86_64/bin/sshd"), &data)
        .expect_err("a foreign-arch ELF must not be staged");
    let text = format!("{error:#}");
    assert!(text.contains("BadMachine"), "{text}");
    assert!(text.contains("aarch64"), "{text}");
}

#[test]
fn matching_arch_elf_is_accepted() {
    let data = elf_header(183);
    assert!(
        verify_staged_elf(
            Arch::Aarch64,
            Path::new("build/ssh/aarch64/bin/sshd"),
            &data
        )
        .is_ok()
    );
}

#[test]
fn non_elf_staged_file_is_ignored() {
    assert!(verify_staged_elf(Arch::Aarch64, Path::new("etc/rc.conf"), b"sshd=YES\n").is_ok());
}
