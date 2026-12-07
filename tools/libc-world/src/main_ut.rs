// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::fs;
use std::path::Path;

use super::*;
use libc_world::builders::PlannedStep;
use libc_world::testutil::{TempDir, require, tool_available, write};

#[test]
fn host_python_bins_are_discovered_under_the_out_tree() {
    let temp = TempDir::new("host-python-path");
    let bin = temp.join("host-python/3.13.5/bin");
    fs::create_dir_all(&bin).expect("bin dir");
    let bins = host_python_bins(temp.path());
    assert_eq!(bins, vec![bin.display().to_string()]);
}

#[test]
fn a_value_parser_reads_a_flag_and_its_value() {
    let args = vec!["--arch".to_string(), "x86_64".to_string()];
    let mut parser = ValueParser::new(&args);
    assert_eq!(parser.next(), Some("--arch"));
    assert_eq!(parser.value("--arch").expect("value"), "x86_64");
    assert_eq!(parser.next(), None);
}

#[test]
fn a_missing_value_is_an_error() {
    let args = vec!["--arch".to_string()];
    let mut parser = ValueParser::new(&args);
    assert_eq!(parser.next(), Some("--arch"));
    assert!(parser.value("--arch").is_err());
}

#[test]
fn a_flag_is_not_accepted_as_a_value() {
    let args = vec!["--arch".to_string(), "--all".to_string()];
    let mut parser = ValueParser::new(&args);
    assert_eq!(parser.next(), Some("--arch"));
    assert!(parser.value("--arch").is_err());
}

#[test]
fn resolve_keeps_absolute_paths() {
    assert_eq!(
        resolve(Path::new("/root"), "/abs/path"),
        Path::new("/abs/path")
    );
}

#[test]
fn resolve_joins_relative_paths() {
    assert_eq!(
        resolve(Path::new("/root"), "build/x"),
        Path::new("/root/build/x")
    );
}

#[test]
fn resources_are_found_in_an_ancestor() {
    let temp = TempDir::new("main-resources");
    let resources = temp.join("ravenbsd-resources");
    fs::create_dir_all(&resources).expect("resources");
    let deep = temp.join("a/b/c");
    fs::create_dir_all(&deep).expect("deep");
    assert_eq!(discover_resources(&deep), resources);
}

#[test]
fn find_tool_finds_sh() {
    assert!(find_tool(&std::env::var("PATH").unwrap_or_default(), "sh").is_some());
}

#[test]
fn find_tool_returns_none_for_an_absent_name() {
    assert!(find_tool("/usr/bin:/bin", "definitely-not-a-tool-xyz").is_none());
}

#[test]
fn find_tool_accepts_an_absolute_path() {
    let path = find_tool("/usr/bin:/bin", "sh").expect("sh");
    assert_eq!(find_tool("/usr/bin:/bin", &path), Some(path));
}

#[test]
fn a_cmake_package_scans_only_its_install_tree() {
    let mut package = package();
    package.cmake_source = Some("libcxx".to_string());
    assert_eq!(
        scan_roots(
            &package,
            Path::new("/w/src"),
            Path::new("/w/build"),
            Path::new("/w/dest")
        ),
        vec![Path::new("/w/dest").to_path_buf()]
    );
}

#[test]
fn a_plain_package_scans_its_source_build_and_install_trees() {
    let package = package();
    assert_eq!(
        scan_roots(
            &package,
            Path::new("/w/src"),
            Path::new("/w/build"),
            Path::new("/w/dest")
        ),
        vec![
            Path::new("/w/src").to_path_buf(),
            Path::new("/w/build").to_path_buf(),
            Path::new("/w/dest").to_path_buf()
        ]
    );
}

#[test]
fn staged_libtool_archives_are_removed_and_static_archives_kept() {
    let temp = TempDir::new("main-la");
    let lib = temp.join("dest/usr/lib");
    fs::create_dir_all(&lib).expect("lib");
    write(&lib.join("libgmp.la"), "libdir='/usr/lib'\n");
    write(&lib.join("libgmp.a"), "archive\n");
    write(&lib.join("libgmp.so"), "shared\n");
    strip_libtool_archives(&temp.join("dest")).expect("strip");
    assert!(!lib.join("libgmp.la").exists());
    assert!(lib.join("libgmp.a").is_file());
    assert!(lib.join("libgmp.so").is_file());
}

#[test]
fn directory_size_sums_regular_files() {
    let temp = TempDir::new("main-size");
    write(&temp.join("a.txt"), "12345");
    write(&temp.join("sub/b.txt"), "678");
    assert_eq!(directory_size(temp.path()).expect("size"), 8);
}

#[test]
fn directory_size_is_zero_for_a_missing_directory() {
    let temp = TempDir::new("main-size-missing");
    assert_eq!(directory_size(&temp.join("nope")).expect("size"), 0);
}

fn options(temp: &TempDir) -> BuildOptions {
    BuildOptions {
        arch: "x86_64".to_string(),
        sysroot: temp.join("sysroot"),
        tarballs: temp.join("tarballs"),
        packages: None,
        out: temp.join("out"),
        results: temp.join("results"),
        symbols: temp.join("symbols.toml"),
        jobs: 1,
        timeout_secs: 5,
        link: LinkMode::Static,
        host_alias: HostAlias::Raven,
        keep: false,
    }
}

fn tools(temp: &TempDir) -> Tools {
    let _ = temp;
    Tools {
        clang: "clang".to_string(),
        ld_lld: Some("ld.lld".to_string()),
        ar: "llvm-ar".to_string(),
        ranlib: "llvm-ranlib".to_string(),
        nm: "llvm-nm".to_string(),
        strip: "llvm-strip".to_string(),
        tar: "tar".to_string(),
        patch: "patch".to_string(),
        make: "make".to_string(),
        host_cc: "cc".to_string(),
        host_cxx: "c++".to_string(),
        pkg_config: "pkg-config".to_string(),
        cmake: Some("cmake".to_string()),
        meson: Some("meson".to_string()),
        ninja: Some("ninja".to_string()),
        path: std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string()),
    }
}

fn package() -> Package {
    Package {
        n: 25,
        name: "zlib".to_string(),
        tier: 1,
        build: "cf".to_string(),
        host_alias: None,
        link: None,
        version: "1.0".to_string(),
        url: "x".to_string(),
        sha256: "0".repeat(64),
        tarball: "zlib.tar.gz".to_string(),
        needs: Vec::new(),
        optional: false,
        stresses: "stdio".to_string(),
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
        jobs_make: 1,
        tests: "none".to_string(),
        install: false,
        config_target: "defconfig".to_string(),
        config_lines: Vec::new(),
    }
}

#[test]
fn a_placeholder_py_row_is_not_in_the_fetch_all_selection() {
    let mut package = package();
    package.build = "py".to_string();
    package.version = "PLACEHOLDER".to_string();
    assert!(!fetch_all_eligible(&package));
    package.version = "1.7.0-1".to_string();
    assert!(fetch_all_eligible(&package));
    package.optional = true;
    assert!(!fetch_all_eligible(&package));
}

#[test]
fn a_dependency_built_in_an_earlier_invocation_is_still_staged() {
    let temp = TempDir::new("main-dep-dest");
    let arch = temp.join("x86_64");
    std::fs::create_dir_all(arch.join("zlib/dest/usr/lib")).expect("dest");
    let mut package = package();
    package.needs = vec!["zlib".to_string(), "libmissing".to_string()];
    let empty = std::collections::BTreeMap::new();
    let dests = dependency_dests(&package, &arch, &empty);
    assert_eq!(dests, vec![arch.join("zlib/dest")]);
}

#[test]
fn a_staged_dependency_prefix_is_the_dest_usr_directory() {
    let temp = TempDir::new("main-dep-prefix");
    let arch = temp.join("x86_64");
    std::fs::create_dir_all(arch.join("tcl/dest/usr/lib")).expect("dest");
    let mut package = package();
    package.needs = vec!["tcl".to_string(), "libmissing".to_string()];
    let empty = std::collections::BTreeMap::new();
    let prefixes = dependency_prefixes(&package, &arch, &empty);
    assert_eq!(
        prefixes,
        vec![("tcl".to_string(), arch.join("tcl/dest/usr"))]
    );
}

#[test]
fn a_build_compiler_overrides_the_target_tool_paths() {
    let mut env = vec![("CC_FOR_TARGET".to_string(), "wrapper".to_string())];
    target_tool_overrides(&mut env, |key| {
        (key == "CC_FOR_TARGET").then(|| "build-gcc".to_string())
    });
    assert_eq!(
        env.last()
            .map(|(key, value)| (key.as_str(), value.as_str())),
        Some(("CC_FOR_TARGET", "build-gcc"))
    );
}

#[test]
fn the_step_environment_stages_the_toolchain_and_dependencies() {
    let temp = TempDir::new("main-env");
    let options = options(&temp);
    let ctx = BuildContext {
        root: temp.path().to_path_buf(),
        arch: "x86_64".to_string(),
        triple: "x86_64-unknown-ravenbsd".to_string(),
        build_triple: "x86_64-pc-linux-gnu".to_string(),
        wrapper: temp.join("bin/raven-cc"),
        cxx_wrapper: temp.join("bin/raven-c++"),
        ar: "llvm-ar".to_string(),
        ranlib: "llvm-ranlib".to_string(),
        make: "make".to_string(),
        host_cc: "cc".to_string(),
        sysroot: temp.join("sysroot"),
        toolchain_cmake: temp.join("toolchain.cmake"),
        meson: "meson".to_string(),
        static_toolchain_cmake: temp.join("toolchain-static.cmake"),
        static_sysroot: temp.join("sysroot-static"),
        host_alias: HostAlias::Raven,
        link: LinkMode::Static,
    };
    let dep = temp.join("depdest");
    let mut package = package();
    package.cflags = vec!["-D__linux__=1".to_string()];
    let env = step_environment(
        &package,
        &options,
        &tools(&temp),
        &ctx,
        &temp.join("log"),
        &temp.join("dest"),
        std::slice::from_ref(&dep),
    );
    let map: std::collections::BTreeMap<&str, &str> = env
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    assert_eq!(map["CC"], ctx.wrapper.to_str().expect("path"));
    assert_eq!(map["CXX"], ctx.cxx_wrapper.to_str().expect("path"));
    assert_eq!(map["CC_FOR_TARGET"], ctx.wrapper.to_str().expect("path"));
    assert_eq!(
        map["CXX_FOR_TARGET"],
        ctx.cxx_wrapper.to_str().expect("path")
    );
    assert_eq!(map["CC_FOR_BUILD"], "cc");
    assert_eq!(map["CXX_FOR_BUILD"], "c++");
    assert_eq!(map["HOST_CC"], "cc");
    assert_eq!(map["TZ"], "UTC");
    assert_eq!(map["LC_ALL"], "C");
    assert_eq!(map["MAKEINFO"], "true");
    assert_eq!(map["gt_cv_locale_ja"], "none");
    assert_eq!(map["gt_cv_locale_tr_utf8"], "none");
    assert_eq!(map["gt_cv_locale_en_utf8"], "none");
    assert!(map["PKG_CONFIG_LIBDIR"].ends_with("usr/lib/pkgconfig"));
    assert!(!map.contains_key("PKG_CONFIG_SYSROOT_DIR"));
    assert!(map["PKG_CONFIG"].ends_with("pkg-config-static"));
    let wrapper = std::fs::read_to_string(map["PKG_CONFIG"]).expect("pkg-config wrapper");
    assert!(wrapper.contains("pkg-config --static"));
    let include = format!("-I{}/usr/include", dep.display());
    let library = format!("-L{}/usr/lib -L{}/usr/lib64", dep.display(), dep.display());
    let with_define = format!("{include} -D__linux__=1");
    assert_eq!(map["CPPFLAGS"], with_define);
    assert_eq!(map["CFLAGS"], with_define);
    assert_eq!(map["CXXFLAGS"], with_define);
    assert_eq!(map["LDFLAGS"], library);
    assert_eq!(
        map["PKG_CONFIG_PATH"],
        format!(
            "{}/usr/lib/pkgconfig:{}/usr/lib64/pkgconfig",
            dep.display(),
            dep.display()
        )
    );
    assert_eq!(map["CMAKE_PREFIX_PATH"], format!("{}/usr", dep.display()));
    assert_eq!(
        map["CMAKE_INCLUDE_PATH"],
        format!("{}/usr/include", dep.display())
    );
    assert_eq!(
        map["CMAKE_LIBRARY_PATH"],
        format!("{}/usr/lib:{}/usr/lib64", dep.display(), dep.display())
    );
}

#[test]
fn execute_step_records_the_log() {
    if !require(&["sh"]) {
        return;
    }
    let temp = TempDir::new("main-run");
    let planned = PlannedStep {
        name: "make".to_string(),
        program: "sh".to_string(),
        args: vec!["-c".to_string(), "echo hello".to_string()],
        cwd: temp.path().to_path_buf(),
        env: Vec::new(),
        stdin_null: true,
    };
    let env = vec![(
        "PATH".to_string(),
        std::env::var("PATH").unwrap_or_default(),
    )];
    let output = execute_step(&planned, &env, 5, temp.path()).expect("step");
    assert_eq!(output.exit, Some(0));
    assert!(output.text.contains("hello"));
}

#[test]
fn cmake_system_name_follows_the_host_alias() {
    assert_eq!(cmake_system_name(HostAlias::Linux), "Linux");
    assert_eq!(cmake_system_name(HostAlias::Freebsd), "FreeBSD");
    assert_eq!(cmake_system_name(HostAlias::Raven), "Generic");
}

#[test]
fn tools_missing_reports_ld_lld() {
    let temp = TempDir::new("main-tools");
    let mut value = tools(&temp);
    value.ld_lld = None;
    assert_eq!(value.missing(false).as_deref(), Some("ld.lld"));
}

#[test]
fn tools_missing_checks_cmake_only_when_needed() {
    let temp = TempDir::new("main-tools-cmake");
    let mut value = tools(&temp);
    value.cmake = None;
    assert!(!value.missing(false).is_some_and(|tool| tool == "cmake"));
    assert_eq!(value.missing(true).as_deref(), Some("cmake"));
}

#[test]
fn tool_available_is_used_by_the_fixture_helpers() {
    assert!(tool_available("sh"));
}

#[test]
fn a_config_log_yes_pair_becomes_a_probe_yes_line() {
    let text = "configure:1: checking for getrusage\nconfigure:1: result: yes\nconfigure:2: checking for wizbang\nconfigure:2: result: no\n";
    let yes = super::config_yes_lines(text);
    assert_eq!(yes, "checking for getrusage... yes\n");
}

#[test]
fn a_pure_python_install_uses_the_build_host_interpreter() {
    let temp = TempDir::new("py-step-path");
    let bin = temp.join("host-python/3.13.5/bin");
    fs::create_dir_all(&bin).expect("bin dir");
    // `py` installs pure Python with the build host interpreter: the staged
    // native interpreters serve configure version probes and may lack the
    // stdlib modules (`_bz2`) and setuptools that a setup.py install needs.
    assert_eq!(
        step_path("py", temp.path(), "/usr/bin:/bin"),
        "/usr/bin:/bin"
    );
    // Every other builder keeps the staged interpreter ahead of the host tools.
    assert_eq!(
        step_path("ac", temp.path(), "/usr/bin:/bin"),
        format!("{}:/usr/bin:/bin", bin.display())
    );
}
