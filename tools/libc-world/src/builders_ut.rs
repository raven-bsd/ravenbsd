// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::path::Path;

use super::*;
use crate::testutil::TempDir;

fn package(kind: &str) -> Package {
    Package {
        n: 25,
        name: "zlib".to_string(),
        tier: 1,
        build: kind.to_string(),
        host_alias: None,
        link: None,
        version: "PLACEHOLDER".to_string(),
        url: "PLACEHOLDER".to_string(),
        sha256: "PLACEHOLDER".to_string(),
        tarball: "PLACEHOLDER".to_string(),
        needs: Vec::new(),
        optional: false,
        stresses: "off_t width".to_string(),
        configure: Vec::new(),
        cflags: Vec::new(),
        configure_env: std::collections::BTreeMap::new(),
        make_e: false,
        flag_notes: std::collections::BTreeMap::new(),
        not_required: Vec::new(),
        make_args: Vec::new(),
        build_args: Vec::new(),
        make_dir: None,
        cmake_source: None,
        cmake_cache: None,
        cmake_abi_include: None,
        install_script: None,
        configure_prefix: None,
        overlay: None,
        source_archive: None,
        cmake_generator: None,
        install_args: Vec::new(),
        jobs_make: 4,
        tests: "none".to_string(),
        install: false,
        config_target: "defconfig".to_string(),
        config_lines: Vec::new(),
    }
}

fn context() -> BuildContext {
    BuildContext {
        root: "/w".into(),
        arch: "x86_64".to_string(),
        triple: "x86_64-unknown-ravenbsd".to_string(),
        build_triple: "x86_64-pc-linux-gnu".to_string(),
        wrapper: "/w/bin/raven-cc".into(),
        cxx_wrapper: "/w/bin/raven-c++".into(),
        ar: "llvm-ar".to_string(),
        ranlib: "llvm-ranlib".to_string(),
        make: "make".to_string(),
        host_cc: "cc".to_string(),
        sysroot: "/w/sysroot".into(),
        toolchain_cmake: "/w/toolchain.cmake".into(),
        meson: "meson".to_string(),
        static_toolchain_cmake: "/w/toolchain-static.cmake".into(),
        static_sysroot: "/w/sysroot-static".into(),
        host_alias: HostAlias::Raven,
        link: LinkMode::Dynamic,
    }
}

fn plan_for(kind: &str) -> Vec<PlannedStep> {
    let package = package(kind);
    plan(
        kind,
        &package,
        &context(),
        Path::new("/w/pkg/src"),
        Path::new("/w/pkg/build"),
        Path::new("/w/pkg/dest"),
        &[],
    )
    .expect("plan")
}

#[test]
fn host_spec_uses_the_raven_triple() {
    assert_eq!(
        host_spec("x86_64", HostAlias::Raven),
        "x86_64-unknown-ravenbsd"
    );
    assert_eq!(
        host_spec("aarch64", HostAlias::Linux),
        "aarch64-unknown-linux-gnu"
    );
}

#[test]
fn host_alias_parses_both_values() {
    assert_eq!(HostAlias::parse("raven"), Some(HostAlias::Raven));
    assert_eq!(HostAlias::parse("linux"), Some(HostAlias::Linux));
    assert_eq!(HostAlias::parse("freebsd"), Some(HostAlias::Freebsd));
    assert_eq!(HostAlias::parse("bsd"), None);
    assert_eq!(HostAlias::Linux.as_str(), "linux");
    assert_eq!(
        host_spec("x86_64", HostAlias::Freebsd),
        "x86_64-unknown-freebsd"
    );
}

#[test]
fn an_autotools_source_without_configure_runs_autoreconf_first() {
    let temp = TempDir::new("builders-autoreconf");
    let src = temp.join("src");
    std::fs::create_dir_all(&src).expect("src");
    std::fs::write(src.join("configure.ac"), "AC_INIT([t], [1])\n").expect("configure.ac");
    let steps = plan(
        "ac",
        &package("ac"),
        &context(),
        &src,
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    assert_eq!(steps[0].name, "autoreconf");
    assert_eq!(steps[0].program, "autoreconf");
    assert_eq!(steps[0].args, vec!["-fi"]);
    assert_eq!(steps[0].cwd, src);
    assert_eq!(steps[1].name, "configure");
}

#[test]
fn an_autotools_source_with_configure_does_not_run_autoreconf() {
    let temp = TempDir::new("builders-autoreconf-sh");
    let src = temp.join("src");
    std::fs::create_dir_all(&src).expect("src");
    std::fs::write(src.join("configure"), "#!/bin/sh\n").expect("configure");
    std::fs::write(src.join("configure.ac"), "AC_INIT([t], [1])\n").expect("configure.ac");
    let steps = plan(
        "ac",
        &package("ac"),
        &context(),
        &src,
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    assert_eq!(steps[0].name, "configure");
}

#[test]
fn an_autotools_tree_one_level_down_is_used_as_the_root() {
    let temp = TempDir::new("builders-subdir-root");
    let src = temp.join("src");
    let unix = src.join("unix");
    std::fs::create_dir_all(&unix).expect("unix");
    std::fs::write(unix.join("configure"), "#!/bin/sh\n").expect("configure");
    let steps = plan(
        "ac",
        &package("ac"),
        &context(),
        &src,
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    assert_eq!(
        steps[0].program,
        unix.join("configure").display().to_string()
    );
    assert_eq!(steps[0].cwd, unix);
    assert_eq!(steps[1].cwd, unix);
    assert_eq!(steps[2].cwd, unix);
}

#[test]
fn the_posix_subdirectory_wins_when_two_autotools_roots_exist() {
    let temp = TempDir::new("builders-two-roots");
    let src = temp.join("src");
    for dir in ["unix", "win"] {
        let path = src.join(dir);
        std::fs::create_dir_all(&path).expect("dir");
        std::fs::write(path.join("configure"), "#!/bin/sh\n").expect("configure");
    }
    let steps = plan(
        "ac",
        &package("ac"),
        &context(),
        &src,
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    assert_eq!(
        steps[0].program,
        src.join("unix/configure").display().to_string()
    );
    assert_eq!(steps[0].cwd, src.join("unix"));
}

#[test]
fn a_config_line_replaces_the_generated_value() {
    let temp = TempDir::new("builders-config-lines");
    let src = temp.join("src");
    std::fs::create_dir_all(&src).expect("src");
    std::fs::write(
        src.join(".config"),
        "CONFIG_KBD_MODE=y\nCONFIG_OTHER=y\n# CONFIG_TUNCTL is not set\n",
    )
    .expect("config");
    apply_config_lines(
        &src,
        &[
            "# CONFIG_KBD_MODE is not set".to_string(),
            "CONFIG_OTHER=1".to_string(),
        ],
    )
    .expect("apply");
    let text = std::fs::read_to_string(src.join(".config")).expect("read");
    assert_eq!(
        text,
        "# CONFIG_TUNCTL is not set\n# CONFIG_KBD_MODE is not set\nCONFIG_OTHER=1\n"
    );
}

#[test]
fn a_cmake_tree_two_levels_down_is_used_as_the_root() {
    let temp = TempDir::new("builders-cmake-subdir-root");
    let src = temp.join("src");
    let root = src.join("libexpat-R_2_9_0").join("expat");
    std::fs::create_dir_all(&root).expect("root");
    std::fs::write(root.join("CMakeLists.txt"), "project(expat)\n").expect("cmake");
    let steps = plan(
        "cm",
        &package("cm"),
        &context(),
        &src,
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    let source = steps[0]
        .args
        .windows(2)
        .find(|pair| pair[0] == "-S")
        .expect("-S");
    assert_eq!(source[1], root.display().to_string());
}

#[test]
fn cmake_uses_the_package_generator_override() {
    let mut package = package("cm");
    package.cmake_generator = Some("Unix Makefiles".to_string());
    let steps = plan(
        "cm",
        &package,
        &context(),
        Path::new("/w/src"),
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    let generator = steps[0]
        .args
        .windows(2)
        .find(|pair| pair[0] == "-G")
        .expect("-G");
    assert_eq!(generator[1], "Unix Makefiles");
}

#[test]
fn a_cmake_source_override_wins_over_the_tree_scan() {
    let temp = TempDir::new("builders-cmake-source");
    let src = temp.join("src");
    let chosen = src.join("libcxx");
    std::fs::create_dir_all(&chosen).expect("chosen");
    std::fs::write(chosen.join("CMakeLists.txt"), "project(libcxx)\n").expect("cmake");
    let other = src.join("libunwind");
    std::fs::create_dir_all(&other).expect("other");
    std::fs::write(other.join("CMakeLists.txt"), "project(libunwind)\n").expect("cmake");
    let mut package = package("cm");
    package.cmake_source = Some("libcxx".to_string());
    let steps = plan(
        "cm",
        &package,
        &context(),
        &src,
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    let source = steps[0]
        .args
        .windows(2)
        .find(|pair| pair[0] == "-S")
        .expect("-S");
    assert_eq!(source[1], chosen.display().to_string());
}

#[test]
fn a_cmake_cache_is_passed_with_c() {
    let temp = TempDir::new("builders-cmake-cache");
    let src = temp.join("src");
    let project = src.join("libcxx");
    std::fs::create_dir_all(project.join("cmake/caches")).expect("cache dir");
    std::fs::write(project.join("CMakeLists.txt"), "project(libcxx)\n").expect("cmake");
    std::fs::write(project.join("cmake/caches/Raven.cmake"), "set(X ON)\n").expect("cache");
    let mut package = package("cm");
    package.cmake_source = Some("libcxx".to_string());
    package.cmake_cache = Some("cmake/caches/Raven.cmake".to_string());
    let steps = plan(
        "cm",
        &package,
        &context(),
        &src,
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    let cache = steps[0]
        .args
        .windows(2)
        .find(|pair| pair[0] == "-C")
        .expect("-C");
    assert_eq!(
        cache[1],
        project
            .join("cmake/caches/Raven.cmake")
            .display()
            .to_string()
    );
}

#[test]
fn a_cmake_abi_include_uses_the_staged_dependency_prefix() {
    let temp = TempDir::new("builders-cmake-abi");
    let src = temp.join("src");
    std::fs::create_dir_all(&src).expect("src");
    std::fs::write(src.join("CMakeLists.txt"), "project(libcxx)\n").expect("cmake");
    let mut package = package("cm");
    package.cmake_source = Some(".".to_string());
    package.cmake_abi_include = Some("libcxxrt".to_string());
    let deps = vec![(
        "libcxxrt".to_string(),
        std::path::PathBuf::from("/w/deps/libcxxrt/usr"),
    )];
    let steps = plan(
        "cm",
        &package,
        &context(),
        &src,
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &deps,
    )
    .expect("plan");
    assert!(steps[0].args.iter().any(|arg| {
        arg == "-DLIBCXX_CXX_ABI_INCLUDE_PATHS=/w/deps/libcxxrt/usr/include/c++/v1"
    }));
}

#[test]
fn an_install_script_runs_after_the_build_with_destdir_and_cxx() {
    let mut package = package("bs");
    package.name = "libcxxrt".to_string();
    package.install = true;
    package.install_script = Some("Install.sh".to_string());
    let steps = plan(
        "bs",
        &package,
        &context(),
        Path::new("/w/src"),
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].name, "build");
    assert!(
        steps[0]
            .env
            .iter()
            .any(|(key, value)| key == "CXX" && value == "/w/bin/raven-cc")
    );
    assert_eq!(steps[1].name, "install");
    assert_eq!(steps[1].args, vec!["Install.sh"]);
    assert!(
        steps[1]
            .env
            .iter()
            .any(|(key, value)| key == "DESTDIR" && value == "/w/dest")
    );
    assert!(
        steps[1]
            .env
            .iter()
            .any(|(key, value)| key == "PREFIX" && value == "/usr")
    );
}

#[test]
fn make_only_honours_a_make_dir_and_install_args() {
    let mut package = package("mk");
    package.install = true;
    package.make_dir = Some("unix".to_string());
    package.install_args = vec!["BINDIR=$(DESTDIR)/usr/bin".to_string()];
    let steps = plan(
        "mk",
        &package,
        &context(),
        Path::new("/w/src"),
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    assert_eq!(
        steps[0].args,
        vec!["-j4", "CC=/w/bin/raven-cc", "-C", "unix"]
    );
    assert_eq!(
        steps[1].args,
        vec![
            "-C",
            "unix",
            "install",
            "DESTDIR=/w/dest",
            "PREFIX=/usr",
            "BINDIR=$(DESTDIR)/usr/bin"
        ]
    );
}

#[test]
fn autotools_configure_has_the_fixed_flags() {
    let steps = plan_for("ac");
    let configure = &steps[0];
    assert_eq!(configure.name, "configure");
    assert_eq!(configure.program, "/w/pkg/src/configure");
    for flag in [
        "--build=x86_64-pc-linux-gnu",
        "--host=x86_64-unknown-ravenbsd",
        "--prefix=/usr",
        "--sysconfdir=/etc",
        "--localstatedir=/var",
        "--disable-dependency-tracking",
        "--enable-shared",
        "--disable-static",
    ] {
        assert!(configure.args.iter().any(|arg| arg == flag), "{flag}");
    }
}

#[test]
fn autotools_configure_applies_the_row_configure_environment() {
    let mut package = package("ac");
    package
        .configure_env
        .insert("LIBS".to_string(), "-ltinfo".to_string());
    let steps = plan(
        "ac",
        &package,
        &context(),
        Path::new("/w/src"),
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    assert_eq!(steps[0].name, "configure");
    assert!(
        steps[0]
            .env
            .iter()
            .any(|(key, value)| key == "LIBS" && value == "-ltinfo")
    );
    assert!(steps[1].env.iter().all(|(key, _)| key != "LIBS"));
}

#[test]
fn cmake_configure_selects_shared_libraries() {
    let steps = plan_for("cm");
    let configure = &steps[0];
    assert_eq!(configure.name, "configure");
    assert!(
        configure
            .args
            .iter()
            .any(|arg| arg == "-DBUILD_SHARED_LIBS=ON"),
        "{:?}",
        configure.args
    );
}

#[test]
fn autotools_make_uses_jobs_make() {
    let steps = plan_for("ac");
    assert_eq!(steps[1].program, "make");
    assert_eq!(steps[1].args, vec!["-j4"]);
}

#[test]
fn autotools_install_passes_destdir() {
    let steps = plan_for("ac");
    let install = steps
        .iter()
        .find(|step| step.name == "install")
        .expect("install");
    assert_eq!(
        install.args,
        vec!["install", "DESTDIR=/w/pkg/dest", "INSTALL_ROOT=/w/pkg/dest"]
    );
}

#[test]
fn a_pure_python_row_passes_its_setup_options_before_the_subcommand() {
    let temp = TempDir::new("py-setup-args");
    let src = temp.join("src");
    std::fs::create_dir_all(&src).expect("src");
    std::fs::write(src.join("setup.py"), "").expect("setup.py");
    let python = temp.join("python3");
    std::fs::create_dir_all(python.join("lib/python3.13/site-packages")).expect("site-packages");
    let mut package = package("py");
    package.install_args = vec!["--pure".to_string()];
    let steps = plan(
        "py",
        &package,
        &context(),
        &src,
        &temp.join("build"),
        &temp.join("dest"),
        &[("python3".to_string(), python)],
    )
    .expect("plan");
    let install = steps
        .iter()
        .find(|step| step.name == "install")
        .expect("install");
    assert_eq!(install.program, "python3");
    assert_eq!(
        &install.args[..3],
        [
            "setup.py".to_string(),
            "--pure".to_string(),
            "install".to_string()
        ]
    );
    assert!(install.args.contains(&"--no-compile".to_string()));
}

#[test]
fn autotools_install_passes_install_args() {
    let mut package = package("ac");
    package.install_args = vec!["install-private-headers".to_string()];
    let steps = plan(
        "ac",
        &package,
        &context(),
        Path::new("/w/pkg/src"),
        Path::new("/w/pkg/build"),
        Path::new("/w/pkg/dest"),
        &[],
    )
    .expect("plan");
    let install = steps
        .iter()
        .find(|step| step.name == "install")
        .expect("install");
    assert_eq!(
        install.args,
        vec![
            "install",
            "DESTDIR=/w/pkg/dest",
            "INSTALL_ROOT=/w/pkg/dest",
            "install-private-headers"
        ]
    );
}

#[test]
fn a_linux_host_alias_changes_only_the_configure_host() {
    let package = package("ac");
    let mut ctx = context();
    ctx.host_alias = HostAlias::Linux;
    let steps = plan(
        "ac",
        &package,
        &ctx,
        Path::new("/w/src"),
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    assert!(
        steps[0]
            .args
            .iter()
            .any(|arg| arg == "--host=x86_64-unknown-linux-gnu")
    );
    assert!(
        !steps[0]
            .args
            .iter()
            .any(|arg| arg == "--host=x86_64-unknown-ravenbsd")
    );
}

#[test]
fn a_row_host_alias_overrides_the_cli_default() {
    let mut package = package("ac");
    package.host_alias = Some("freebsd".to_string());
    let mut ctx = context();
    ctx.host_alias = HostAlias::Linux;
    let steps = plan(
        "ac",
        &package,
        &ctx,
        Path::new("/w/src"),
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    assert!(
        steps[0]
            .args
            .iter()
            .any(|arg| arg == "--host=x86_64-unknown-freebsd")
    );
    assert!(
        !steps[0]
            .args
            .iter()
            .any(|arg| arg == "--host=x86_64-unknown-linux-gnu")
    );
}

#[test]
fn an_invalid_row_host_alias_is_rejected() {
    let mut package = package("ac");
    package.host_alias = Some("solaris".to_string());
    assert!(
        plan(
            "ac",
            &package,
            &context(),
            Path::new("/w/src"),
            Path::new("/w/build"),
            Path::new("/w/dest"),
            &[],
        )
        .is_err()
    );
}

#[test]
fn a_custom_configure_install_script_runs_with_destdir() {
    let mut package = package("cf");
    package.configure = Vec::new();
    package.install = true;
    package.install_script = Some("Install.sh".to_string());
    let steps = plan(
        "cf",
        &package,
        &context(),
        Path::new("/w/src"),
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    let last = steps.last().expect("install");
    assert_eq!(last.name, "install");
    assert_eq!(last.program, "sh");
    assert_eq!(last.args, vec!["Install.sh"]);
    assert!(
        last.env
            .iter()
            .any(|(key, value)| key == "DESTDIR" && value == "/w/dest")
    );
}

#[test]
fn a_configure_flag_can_reference_the_sysroot() {
    let mut package = package("cf");
    package.configure = vec!["--sysroot={sysroot}".to_string()];
    let steps = plan(
        "cf",
        &package,
        &context(),
        Path::new("/w/src"),
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    assert!(
        steps[0]
            .args
            .iter()
            .any(|arg| arg == "--sysroot=/w/sysroot")
    );
}

#[test]
fn a_configure_flag_can_reference_the_wrapper_compiler() {
    let mut package = package("cf");
    package.configure = vec!["-Dcc={cc}".to_string()];
    let steps = plan(
        "cf",
        &package,
        &context(),
        Path::new("/w/src"),
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    assert!(
        steps[0]
            .args
            .iter()
            .any(|arg| arg == "-Dcc=/w/bin/raven-cc")
    );
}

#[test]
fn a_configure_flag_expands_an_environment_placeholder() {
    let expanded = expand_env_with("--llvm-config={env:LLVM_CONFIG}/bin/llvm-config", |name| {
        (name == "LLVM_CONFIG").then(|| "/w/host-llvm/19.1.7".to_string())
    })
    .expect("expand");
    assert_eq!(
        expanded,
        "--llvm-config=/w/host-llvm/19.1.7/bin/llvm-config"
    );
}

#[test]
fn a_missing_environment_placeholder_is_rejected() {
    let error = expand_env_with("--llvm-config={env:LLVM_CONFIG}", |_| None).expect_err("unset");
    let message = error.to_string();
    assert!(message.contains("environment placeholder `LLVM_CONFIG`"));
    assert!(message.contains("is not set"));
}

#[test]
fn a_configure_flag_can_reference_the_package_source() {
    let mut package = package("cf");
    package.configure = vec!["-Dsrc={src}/third_party".to_string()];
    let steps = plan(
        "cf",
        &package,
        &context(),
        Path::new("/w/pkg/src"),
        Path::new("/w/pkg/build"),
        Path::new("/w/pkg/dest"),
        &[],
    )
    .expect("plan");
    assert!(
        steps[0]
            .args
            .iter()
            .any(|arg| arg == "-Dsrc=/w/pkg/src/third_party")
    );
}

#[test]
fn a_custom_configure_applies_the_row_configure_environment() {
    let mut package = package("cf");
    package
        .configure_env
        .insert("NGX_CROSSBUILD".to_string(), "yes".to_string());
    let steps = plan(
        "cf",
        &package,
        &context(),
        Path::new("/w/src"),
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    assert_eq!(steps[0].name, "configure");
    assert!(
        steps[0]
            .env
            .iter()
            .any(|(key, value)| key == "NGX_CROSSBUILD" && value == "yes")
    );
    assert!(steps[1].env.iter().all(|(key, _)| key != "NGX_CROSSBUILD"));
}

#[test]
fn a_custom_configure_uses_the_row_prefix_argument() {
    let mut package = package("cf");
    package.configure = Vec::new();
    package.configure_prefix = Some("-Dprefix=/usr".to_string());
    let steps = plan(
        "cf",
        &package,
        &context(),
        Path::new("/w/src"),
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    assert_eq!(steps[0].args[0], "-Dprefix=/usr");
    assert!(!steps[0].args.iter().any(|arg| arg == "--prefix=/usr"));
}

#[test]
fn a_build_script_runs_sh_build_sh() {
    let mut package = package("bs");
    package.name = "mksh".to_string();
    package.build_args = vec!["-r".to_string()];
    let steps = plan(
        "bs",
        &package,
        &context(),
        Path::new("/w/src"),
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0].name, "build");
    assert_eq!(steps[0].program, "sh");
    assert_eq!(steps[0].args, vec!["Build.sh", "-r"]);
    assert!(
        steps[0]
            .env
            .iter()
            .any(|(key, value)| key == "CC" && value == "/w/bin/raven-cc")
    );
    assert!(
        steps[0]
            .env
            .iter()
            .any(|(key, value)| key == "TARGET_OS" && value == "Linux")
    );
}

#[test]
fn a_boost_build_bootstraps_then_installs_with_the_target_toolset() {
    let temp = TempDir::new("builders-b2");
    let build = temp.join("build");
    let mut package = package("b2");
    package.name = "boost-subset".to_string();
    package.make_args = vec!["link=static".to_string(), "--with-filesystem".to_string()];
    let steps = plan(
        "b2",
        &package,
        &context(),
        Path::new("/w/src"),
        &build,
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].name, "configure");
    assert_eq!(steps[0].program, "sh");
    assert_eq!(steps[0].args, vec!["./bootstrap.sh", "--without-icu"]);
    assert_eq!(steps[1].name, "build");
    assert_eq!(steps[1].program, "./b2");
    assert!(steps[1].args.iter().any(|arg| arg == "-j4"));
    assert!(steps[1].args.iter().any(|arg| arg == "link=static"));
    assert!(steps[1].args.iter().any(|arg| arg == "--with-filesystem"));
    assert!(steps[1].args.iter().any(|arg| arg == "toolset=gcc-raven"));
    assert!(steps[1].args.iter().any(|arg| arg == "target-os=linux"));
    assert!(
        steps[1]
            .args
            .iter()
            .any(|arg| arg == "--prefix=/w/dest/usr")
    );
    assert!(
        steps[1]
            .args
            .iter()
            .any(|arg| arg == &format!("--build-dir={}", build.display()))
    );
    assert_eq!(steps[1].args.last().expect("last"), "install");
    let config = std::fs::read_to_string(build.join("user-config.jam")).expect("user config");
    assert_eq!(
        config,
        "using gcc : raven : \"/w/bin/raven-c++\" : <archiver>\"llvm-ar\" <ranlib>\"llvm-ranlib\" ;\n"
    );
}

#[test]
fn a_boost_build_uses_the_freebsd_target_os_for_the_freebsd_alias() {
    let temp = TempDir::new("builders-b2-freebsd");
    let mut context = context();
    context.host_alias = HostAlias::Freebsd;
    let steps = plan(
        "b2",
        &package("b2"),
        &context,
        Path::new("/w/src"),
        &temp.join("build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    assert!(steps[1].args.iter().any(|arg| arg == "target-os=freebsd"));
}

#[test]
fn a_build_script_installs_the_shell_binary() {
    let mut package = package("bs");
    package.name = "mksh".to_string();
    package.install = true;
    let steps = plan(
        "bs",
        &package,
        &context(),
        Path::new("/w/src"),
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    assert_eq!(steps.len(), 3);
    assert_eq!(steps[1].name, "install-binary");
    assert_eq!(steps[1].program, "install");
    assert!(
        steps[1]
            .args
            .iter()
            .any(|arg| arg == "/w/dest/usr/bin/mksh")
    );
    assert_eq!(steps[2].name, "install-man");
    assert!(
        steps[2]
            .args
            .iter()
            .any(|arg| arg == "/w/dest/usr/share/man/man1/mksh.1")
    );
}

#[test]
fn custom_configure_sets_the_wrapper() {
    let steps = plan_for("cf");
    assert_eq!(steps[0].name, "configure");
    assert_eq!(steps[0].args[0], "--prefix=/usr");
    assert!(
        steps[0]
            .env
            .iter()
            .any(|(key, value)| key == "CC" && value == "/w/bin/raven-cc")
    );
    assert!(steps[0].env.iter().any(|(key, _)| key == "AR"));
}

#[test]
fn custom_configure_has_no_install_by_default() {
    let steps = plan_for("cf");
    assert!(!steps.iter().any(|step| step.name == "install"));
}

#[test]
fn custom_configure_installs_when_asked() {
    let mut package = package("cf");
    package.install = true;
    let steps = plan(
        "cf",
        &package,
        &context(),
        Path::new("/w/src"),
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    let install = steps
        .iter()
        .find(|step| step.name == "install")
        .expect("install");
    assert!(install.args.contains(&"DESTDIR=/w/dest".to_string()));
    assert!(install.args.contains(&"PREFIX=/usr".to_string()));
}

#[test]
fn plain_make_passes_the_toolchain_on_the_command_line() {
    let steps = plan_for("mk");
    let make = &steps[0];
    assert_eq!(make.program, "make");
    for arg in ["-j4", "CC=/w/bin/raven-cc"] {
        assert!(make.args.iter().any(|value| value == arg), "{arg}");
    }
    // A make-based tree spells `AR` with the archive operation (`ar rcu` in lua), so the
    // harness leaves its default instead of overriding it with a bare path.
    assert!(!make.args.iter().any(|value| value.starts_with("AR=")));
    assert!(!make.args.iter().any(|value| value.starts_with("RANLIB=")));
}

#[test]
fn plain_make_install_is_optional() {
    let mut package = package("mk");
    package.install = true;
    let steps = plan(
        "mk",
        &package,
        &context(),
        Path::new("/w/src"),
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    assert!(steps.iter().any(|step| step.name == "install"));
}

#[test]
fn cmake_configure_uses_the_generated_toolchain() {
    let steps = plan_for("cm");
    let configure = &steps[0];
    assert_eq!(configure.program, "cmake");
    assert!(configure.args.contains(&"-G".to_string()));
    assert!(configure.args.contains(&"Ninja".to_string()));
    assert!(
        configure
            .args
            .contains(&"-DCMAKE_TOOLCHAIN_FILE=/w/toolchain.cmake".to_string())
    );
    assert!(
        configure
            .args
            .contains(&"-DCMAKE_INSTALL_PREFIX=/usr".to_string())
    );
    assert!(
        configure
            .args
            .contains(&"-DCMAKE_BUILD_TYPE=Release".to_string())
    );
}

#[test]
fn cmake_configure_applies_package_cflags() {
    let mut package = package("cm");
    package.cflags = vec!["-D__linux__=1".to_string(), "-D_GNU_SOURCE".to_string()];
    let steps = plan(
        "cm",
        &package,
        &context(),
        Path::new("/w/pkg/src"),
        Path::new("/w/pkg/build"),
        Path::new("/w/pkg/dest"),
        &[],
    )
    .expect("plan");
    let configure = &steps[0];
    assert!(
        configure
            .args
            .contains(&"-DCMAKE_C_FLAGS=-D__linux__=1 -D_GNU_SOURCE".to_string())
    );
    assert!(
        configure
            .args
            .contains(&"-DCMAKE_CXX_FLAGS=-D__linux__=1 -D_GNU_SOURCE".to_string())
    );
}

#[test]
fn cmake_build_and_install_use_the_build_directory() {
    let steps = plan_for("cm");
    assert_eq!(steps[1].args, vec!["--build", "/w/pkg/build"]);
    assert_eq!(steps[2].args, vec!["--install", "/w/pkg/build"]);
    assert!(
        steps[2]
            .env
            .iter()
            .any(|(key, value)| key == "DESTDIR" && value == "/w/pkg/dest")
    );
}

#[test]
fn kconfig_runs_defconfig_then_make_with_hostcc() {
    let steps = plan_for("kc");
    assert_eq!(steps[0].args, vec!["defconfig"]);
    let make = steps.last().expect("make");
    assert_eq!(make.name, "make");
    assert!(make.args.contains(&"CC=/w/bin/raven-cc".to_string()));
    assert!(make.args.contains(&"HOSTCC=cc".to_string()));
}

#[test]
fn kconfig_allnoconfig_and_config_lines_add_oldconfig() {
    let mut package = package("kc");
    package.config_target = "allnoconfig".to_string();
    package.config_lines = vec!["CONFIG_X=y".to_string()];
    let steps = plan(
        "kc",
        &package,
        &context(),
        Path::new("/w/src"),
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect("plan");
    assert_eq!(steps[0].args, vec!["allnoconfig"]);
    assert!(steps.iter().any(|step| step.name == "oldconfig"));
}

#[test]
fn an_unimplemented_builder_is_named() {
    let package = package("zz");
    let error = plan(
        "zz",
        &package,
        &context(),
        Path::new("/w/src"),
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect_err("builder");
    assert!(error.to_string().contains("builder-not-implemented:zz"));
}

#[test]
fn config_lines_are_appended_to_dot_config() {
    let temp = TempDir::new("builders-config");
    let src = temp.join("src");
    std::fs::create_dir_all(&src).expect("src");
    std::fs::write(src.join(".config"), "CONFIG_A=y\n").expect("config");
    apply_config_lines(&src, &["CONFIG_B=y".to_string()]).expect("append");
    let text = std::fs::read_to_string(src.join(".config")).expect("read");
    assert_eq!(text, "CONFIG_A=y\nCONFIG_B=y\n");
}

#[test]
fn empty_config_lines_do_not_create_a_file() {
    let temp = TempDir::new("builders-config-empty");
    let src = temp.join("src");
    std::fs::create_dir_all(&src).expect("src");
    apply_config_lines(&src, &[]).expect("none");
    assert!(!src.join(".config").exists());
}

#[test]
fn custom_configure_accepts_openssl_configure() {
    let dir = std::env::temp_dir().join(format!("k600-cfg-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    std::fs::write(dir.join("Configure"), b"").expect("Configure");
    assert_eq!(configure_program(&dir), dir.join("Configure"));
    std::fs::write(dir.join("configure"), b"").expect("configure");
    assert_eq!(configure_program(&dir), dir.join("configure"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_dependency_placeholder_expands_to_the_staged_prefix() {
    let mut package = package("ac");
    package.needs = vec!["tcl".to_string()];
    package.configure = vec![
        "--with-tcl={dep:tcl}/lib".to_string(),
        "--with-tclinclude={dep:tcl}/include".to_string(),
        "--enable-shared".to_string(),
    ];
    let deps = vec![("tcl".to_string(), PathBuf::from("/w/k600/tcl/dest/usr"))];
    let steps = plan(
        "ac",
        &package,
        &context(),
        Path::new("/w/pkg/src"),
        Path::new("/w/pkg/build"),
        Path::new("/w/pkg/dest"),
        &deps,
    )
    .expect("plan");
    let configure = &steps[0];
    assert!(
        configure
            .args
            .contains(&"--with-tcl=/w/k600/tcl/dest/usr/lib".to_string())
    );
    assert!(
        configure
            .args
            .contains(&"--with-tclinclude=/w/k600/tcl/dest/usr/include".to_string())
    );
    assert!(configure.args.contains(&"--enable-shared".to_string()));
}

#[test]
fn an_unstaged_dependency_placeholder_is_a_hard_error() {
    let mut package = package("ac");
    package.needs = vec!["tcl".to_string()];
    package.configure = vec!["--with-tcl={dep:tcl}/lib".to_string()];
    let error = plan(
        "ac",
        &package,
        &context(),
        Path::new("/w/pkg/src"),
        Path::new("/w/pkg/build"),
        Path::new("/w/pkg/dest"),
        &[],
    )
    .expect_err("unstaged dependency");
    assert!(
        error
            .to_string()
            .contains("needs unstaged dependency `tcl`")
    );
}

#[test]
fn an_unterminated_dependency_placeholder_is_a_hard_error() {
    let mut package = package("ac");
    package.configure = vec!["--with-tcl={dep:tcl/lib".to_string()];
    let error = plan(
        "ac",
        &package,
        &context(),
        Path::new("/w/pkg/src"),
        Path::new("/w/pkg/build"),
        Path::new("/w/pkg/dest"),
        &[],
    )
    .expect_err("unterminated placeholder");
    assert!(
        error
            .to_string()
            .contains("unterminated dependency placeholder")
    );
}

#[test]
fn a_cargo_row_builds_the_named_binary_and_installs_it() {
    let temp = TempDir::new("builders-cargo");
    let src = temp.join("out/x86_64/zlib/src");
    std::fs::create_dir_all(&src).expect("src");
    std::fs::write(src.join("Cargo.toml"), "[package]\nname = \"zlib\"\n").expect("manifest");
    let steps = plan(
        "ca",
        &package("ca"),
        &context(),
        &src,
        &temp.join("out/x86_64/zlib/build"),
        &temp.join("out/x86_64/zlib/dest"),
        &[],
    )
    .expect("plan");
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].name, "build");
    assert_eq!(steps[0].program, "cargo");
    for arg in [
        "+ravenbsd",
        "build",
        "--release",
        "--offline",
        "--bin",
        "zlib",
    ] {
        assert!(steps[0].args.contains(&arg.to_string()), "missing {arg}");
    }
    assert!(
        steps[0]
            .args
            .contains(&"x86_64-unknown-ravenbsd".to_string())
    );
    assert_eq!(steps[1].name, "install");
    assert_eq!(
        steps[1].args.last().expect("destination"),
        &temp
            .join("out/x86_64/zlib/dest/usr/bin/zlib")
            .display()
            .to_string()
    );
}

#[test]
fn an_in_tree_cargo_row_builds_the_declared_repository_tree() {
    let temp = TempDir::new("builders-cargo-in-tree");
    let root = temp.join("repo");
    std::fs::create_dir_all(root.join("userland/brush")).expect("source");
    std::fs::write(root.join("userland/brush/Cargo.toml"), "[workspace]\n").expect("manifest");
    std::fs::create_dir_all(root.join("xtask")).expect("xtask");
    std::fs::write(root.join("xtask/brush-x86_64.ld"), "ENTRY(_start)\n").expect("linker");
    let src = temp.join("out/x86_64/brush/src");
    std::fs::create_dir_all(&src).expect("src");
    let mut package = package("ca");
    package.name = "brush".to_string();
    package.url = "in-tree:userland/brush".to_string();
    let mut ctx = context();
    ctx.root = root.clone();
    let steps = plan(
        "ca",
        &package,
        &ctx,
        &src,
        &temp.join("out/x86_64/brush/build"),
        &temp.join("out/x86_64/brush/dest"),
        &[],
    )
    .expect("plan");
    assert_eq!(steps[0].cwd, root.join("userland/brush"));
    let manifest = root.join("userland/brush/Cargo.toml");
    let index = steps[0]
        .args
        .iter()
        .position(|arg| arg == "--manifest-path")
        .expect("manifest flag");
    assert_eq!(steps[0].args[index + 1], manifest.display().to_string());
    assert_eq!(
        steps[1].args.last().expect("destination"),
        &temp
            .join("out/x86_64/brush/dest/usr/bin/brush")
            .display()
            .to_string()
    );
}

/// Whether an ELF executable carries a `PT_TLS` program header.
fn has_pt_tls(path: &Path) -> bool {
    let bytes = std::fs::read(path).expect("read linked program");
    let phoff = u64::from_le_bytes(bytes[32..40].try_into().expect("e_phoff"));
    let phentsize = u16::from_le_bytes(bytes[54..56].try_into().expect("e_phentsize"));
    let phnum = u16::from_le_bytes(bytes[56..58].try_into().expect("e_phnum"));
    (0..u64::from(phnum)).any(|index| {
        let offset = usize::try_from(phoff + index * u64::from(phentsize)).expect("offset");
        u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("p_type")) == 7
    })
}

/// A static Rust program keeps its `#[thread_local]` state in the executable's `PT_TLS`
/// image. The generic user linker script has no TLS segment, so the program's local-exec
/// TLS offsets address the thread control block instead of the image.
#[test]
fn an_external_cargo_row_links_a_tls_image_with_pt_tls() {
    if !crate::testutil::require(&["cc", "ld"]) {
        return;
    }
    let temp = TempDir::new("builders-cargo-tls");
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root");
    let root = temp.join("repo");
    std::fs::create_dir_all(root.join("xtask")).expect("xtask");
    std::fs::create_dir_all(root.join("userland/linker")).expect("linker directory");
    std::fs::copy(
        repo.join("xtask/brush-x86_64.ld"),
        root.join("xtask/brush-x86_64.ld"),
    )
    .expect("std linker script");
    std::fs::copy(
        repo.join("userland/linker/x86_64.ld"),
        root.join("userland/linker/x86_64.ld"),
    )
    .expect("generic linker script");
    let source = temp.join("tls.c");
    crate::testutil::write(
        &source,
        "_Thread_local int tls_var = 7;\nint _start(void) { return tls_var; }\n",
    );
    let object = temp.join("tls.o");
    let compiled = std::process::Command::new("cc")
        .args(["-c", "-fno-pie", "-fno-stack-protector", "-o"])
        .arg(&object)
        .arg(&source)
        .status()
        .expect("cc");
    assert!(compiled.success(), "cc failed");
    let mut package = package("ca");
    package.name = "ripgrep".to_string();
    package.url = "https://example.invalid/ripgrep.tar.gz".to_string();
    let mut ctx = context();
    ctx.root = root.clone();
    let steps = plan(
        "ca",
        &package,
        &ctx,
        &temp.join("src"),
        &temp.join("build"),
        &temp.join("dest"),
        &[],
    )
    .expect("cargo plan");
    let rustflags = steps[0]
        .env
        .iter()
        .find(|(key, _)| key == "CARGO_TARGET_X86_64_UNKNOWN_RAVENBSD_RUSTFLAGS")
        .map(|(_, value)| value.as_str())
        .expect("target rustflags");
    let script = rustflags
        .split_whitespace()
        .find_map(|flag| flag.strip_prefix("link-arg=-T"))
        .expect("linker script");
    let program = temp.join("program");
    let linked = std::process::Command::new("ld")
        .args(["-static", "-T", script, "-o"])
        .arg(&program)
        .arg(&object)
        .status()
        .expect("ld");
    assert!(linked.success(), "ld failed with {script}");
    assert!(
        has_pt_tls(&program),
        "a Cargo row linked with {script} has no PT_TLS image"
    );
}

#[test]
fn a_cargo_row_builds_and_installs_the_named_binary() {
    let mut package = package("ca");
    package.name = "bat".to_string();
    let steps = plan(
        "ca",
        &package,
        &context(),
        Path::new("/w/pkg/src"),
        Path::new("/w/pkg/build"),
        Path::new("/w/pkg/dest"),
        &[],
    )
    .expect("cargo plan");
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].name, "build");
    assert_eq!(steps[0].program, "cargo");
    assert_eq!(steps[0].cwd, Path::new("/w/pkg/src"));
    for expected in [
        "+ravenbsd",
        "build",
        "--release",
        "--locked",
        "--offline",
        "--target",
        "x86_64-unknown-ravenbsd",
        "--bin",
        "bat",
        "--target-dir",
        "/w/pkg/build",
    ] {
        assert!(
            steps[0].args.iter().any(|arg| arg == expected),
            "missing cargo argument {expected}: {:?}",
            steps[0].args
        );
    }
    let env = &steps[0].env;
    let lookup = |key: &str| {
        env.iter()
            .find(|(candidate, _)| candidate == key)
            .map(|(_, value)| value.as_str())
    };
    assert_eq!(
        lookup("CC_x86_64_unknown_ravenbsd"),
        Some("/w/bin/raven-cc")
    );
    assert_eq!(
        lookup("CXX_x86_64_unknown_ravenbsd"),
        Some("/w/bin/raven-c++")
    );
    assert_eq!(lookup("AR_x86_64_unknown_ravenbsd"), Some("llvm-ar"));
    assert!(
        lookup("CARGO_TARGET_X86_64_UNKNOWN_RAVENBSD_RUSTFLAGS")
            .expect("target rustflags")
            .contains("-C link-arg=/w/sysroot/usr/lib/libc.a")
    );
    assert_eq!(steps[1].name, "install");
    assert_eq!(steps[1].program, "install");
    assert_eq!(
        steps[1].args,
        vec![
            "-D",
            "-m",
            "0555",
            "/w/pkg/build/x86_64-unknown-ravenbsd/release/bat",
            "/w/pkg/dest/usr/bin/bat",
        ]
    );
}

#[test]
fn a_go_toolchain_row_runs_make_bash_and_installs_the_commands() {
    let temp = TempDir::new("builders-go-toolchain");
    let src = temp.join("src");
    std::fs::create_dir_all(src.join("src")).expect("src");
    std::fs::write(src.join("src/make.bash"), "#!/usr/bin/env bash\n").expect("make.bash");
    let mut package = package("go");
    package.name = "go".to_string();
    let steps = plan(
        "go",
        &package,
        &context(),
        &src,
        Path::new("/w/out/x86_64/go/build"),
        Path::new("/w/out/x86_64/go/dest"),
        &[],
    )
    .expect("go plan");
    assert_eq!(steps.len(), 3);
    assert_eq!(steps[0].name, "build");
    assert_eq!(steps[0].program, "bash");
    assert_eq!(steps[0].args, vec!["./make.bash"]);
    assert_eq!(steps[0].cwd, src.join("src"));
    let env = &steps[0].env;
    let lookup = |key: &str| {
        env.iter()
            .find(|(candidate, _)| candidate == key)
            .map(|(_, value)| value.as_str())
    };
    assert_eq!(lookup("CGO_ENABLED"), Some("0"));
    assert_eq!(lookup("GOTOOLCHAIN"), Some("local"));
    assert_eq!(lookup("GOENV"), Some("off"));
    assert_eq!(lookup("CC"), Some("cc"));
    assert_eq!(lookup("GOCACHE"), Some("/w/out/x86_64/.go/build"));
    assert_eq!(lookup("GOMODCACHE"), Some("/w/out/x86_64/.go/pkg/mod"));
    assert_eq!(steps[1].name, "install-go");
    assert_eq!(
        steps[1].args,
        vec![
            "-D",
            "-m",
            "0555",
            &src.join("bin/go").display().to_string(),
            "/w/out/x86_64/go/dest/usr/bin/go",
        ]
    );
    assert_eq!(steps[2].name, "install-gofmt");
    assert_eq!(
        steps[2].args,
        vec![
            "-D",
            "-m",
            "0555",
            &src.join("bin/gofmt").display().to_string(),
            "/w/out/x86_64/go/dest/usr/bin/gofmt",
        ]
    );
}

#[test]
fn a_go_row_without_the_toolchain_source_is_refused() {
    let error = plan(
        "go",
        &package("go"),
        &context(),
        Path::new("/w/src"),
        Path::new("/w/build"),
        Path::new("/w/dest"),
        &[],
    )
    .expect_err("a module row is not a toolchain source");
    assert!(
        error.to_string().contains("go-builder-no-toolchain-source"),
        "unexpected error: {error}"
    );
}

#[test]
fn a_python_row_installs_into_the_staged_target_site_packages() {
    let temp = TempDir::new("builders-py");
    let src = temp.join("src");
    std::fs::create_dir_all(&src).expect("src");
    std::fs::write(src.join("setup.py"), "from setuptools import setup\n").expect("setup");
    let prefix = temp.join("python3/usr");
    std::fs::create_dir_all(prefix.join("lib/python3.13/site-packages")).expect("site");
    let dest = temp.join("dest");
    let steps = plan(
        "py",
        &package("py"),
        &context(),
        &src,
        &temp.join("build"),
        &dest,
        &[("python3".to_string(), prefix)],
    )
    .expect("py plan");
    assert_eq!(steps.len(), 1);
    let install = &steps[0];
    assert_eq!(install.name, "install");
    assert_eq!(install.program, "python3");
    assert_eq!(install.cwd, src);
    assert_eq!(install.args[0], "setup.py");
    assert_eq!(install.args[1], "install");
    assert!(install.args.contains(&format!("--root={}", dest.display())));
    assert!(
        install
            .args
            .contains(&"--install-lib=/usr/lib/python3.13/site-packages".to_string())
    );
    assert!(install.args.contains(&"--no-compile".to_string()));
    assert!(install.args.contains(&format!(
        "--record={}",
        temp.join("build/install-record.txt").display()
    )));
}

#[test]
fn a_python_site_packages_path_follows_the_staged_interpreter() {
    let temp = TempDir::new("builders-py-version");
    let src = temp.join("src");
    std::fs::create_dir_all(&src).expect("src");
    std::fs::write(src.join("setup.py"), "from setuptools import setup\n").expect("setup");
    let prefix = temp.join("python3/usr");
    std::fs::create_dir_all(prefix.join("lib64/python3.12/site-packages")).expect("site");
    let steps = plan(
        "py",
        &package("py"),
        &context(),
        &src,
        &temp.join("build"),
        &temp.join("dest"),
        &[("python3".to_string(), prefix)],
    )
    .expect("py plan");
    assert!(
        steps[0]
            .args
            .contains(&"--install-lib=/usr/lib64/python3.12/site-packages".to_string()),
        "{:?}",
        steps[0].args
    );
}

#[test]
fn a_python_row_without_setup_py_is_refused() {
    let temp = TempDir::new("builders-py-no-setup");
    let src = temp.join("src");
    std::fs::create_dir_all(&src).expect("src");
    let prefix = temp.join("python3/usr");
    std::fs::create_dir_all(prefix.join("lib/python3.13/site-packages")).expect("site");
    let error = plan(
        "py",
        &package("py"),
        &context(),
        &src,
        &temp.join("build"),
        &temp.join("dest"),
        &[("python3".to_string(), prefix)],
    )
    .expect_err("a py row needs setup.py");
    assert!(
        error.to_string().contains("py-builder-no-setup"),
        "unexpected error: {error}"
    );
}

#[test]
fn a_python_row_without_a_staged_target_python_is_refused() {
    let temp = TempDir::new("builders-py-no-python");
    let src = temp.join("src");
    std::fs::create_dir_all(&src).expect("src");
    std::fs::write(src.join("setup.py"), "from setuptools import setup\n").expect("setup");
    let error = plan(
        "py",
        &package("py"),
        &context(),
        &src,
        &temp.join("build"),
        &temp.join("dest"),
        &[],
    )
    .expect_err("a py row needs the target python");
    assert!(
        error.to_string().contains("py-builder-missing-python3"),
        "unexpected error: {error}"
    );
}
