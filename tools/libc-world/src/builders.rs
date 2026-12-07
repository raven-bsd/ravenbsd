// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The implemented builders: command vectors only, no process spawn here (section 4.5).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::model::linux_triple;
use crate::world::Package;
use crate::wrapper::LinkMode;

/// `--host` spelling for `configure`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostAlias {
    /// `x86_64-unknown-ravenbsd`.
    Raven,
    /// `x86_64-unknown-linux-gnu` (configure only; the compiler triple stays Raven).
    Linux,
    /// `x86_64-unknown-freebsd` (configure only; matches the BSD headers Raven exports).
    Freebsd,
}

impl HostAlias {
    /// Parse the CLI value.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "raven" => Some(Self::Raven),
            "linux" => Some(Self::Linux),
            "freebsd" => Some(Self::Freebsd),
            _ => None,
        }
    }

    /// The wire text.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Raven => "raven",
            Self::Linux => "linux",
            Self::Freebsd => "freebsd",
        }
    }
}

/// Everything a builder needs to form its command vectors.
#[derive(Clone, Debug)]
pub struct BuildContext {
    /// Repository root (the directory that holds `toolchain/` and `xtask/`).
    pub root: PathBuf,
    /// Target architecture.
    pub arch: String,
    /// Compiler triple.
    pub triple: String,
    /// Host triple of the build machine (`clang -dumpmachine`).
    pub build_triple: String,
    /// Generated wrapper path.
    pub wrapper: PathBuf,
    /// Generated C++ wrapper path.
    pub cxx_wrapper: PathBuf,
    /// `llvm-ar`.
    pub ar: String,
    /// `llvm-ranlib`.
    pub ranlib: String,
    /// `make`.
    pub make: String,
    /// Host `cc` for Kconfig tools.
    pub host_cc: String,
    /// Sysroot.
    pub sysroot: PathBuf,
    /// CMake toolchain file.
    pub toolchain_cmake: PathBuf,
    /// Meson program.
    pub meson: String,
    /// CMake toolchain file for a static row.
    pub static_toolchain_cmake: PathBuf,
    /// Sysroot for a static row (the dynamic sysroot plus the staged static inputs).
    pub static_sysroot: PathBuf,
    /// Host alias.
    pub host_alias: HostAlias,
    /// Link mode selected for this row.
    pub link: LinkMode,
}

/// One command vector of the pipeline.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlannedStep {
    /// Step name.
    pub name: String,
    /// Program.
    pub program: String,
    /// Arguments.
    pub args: Vec<String>,
    /// Working directory.
    pub cwd: PathBuf,
    /// Step-specific environment (applied after the common environment).
    pub env: Vec<(String, String)>,
    /// Feed `/dev/null` to the process (Kconfig `oldconfig`).
    pub stdin_null: bool,
}

impl PlannedStep {
    fn new(
        name: &str,
        program: impl Into<String>,
        args: Vec<String>,
        cwd: impl Into<PathBuf>,
    ) -> Self {
        Self {
            name: name.to_string(),
            program: program.into(),
            args,
            cwd: cwd.into(),
            env: Vec::new(),
            stdin_null: true,
        }
    }

    fn with_env(mut self, key: &str, value: impl Into<String>) -> Self {
        self.env.push((key.to_string(), value.into()));
        self
    }
}

/// The host spelling of `configure`.
#[must_use]
pub fn host_spec(arch: &str, alias: HostAlias) -> String {
    match alias {
        HostAlias::Raven => format!("{arch}-unknown-ravenbsd"),
        HostAlias::Linux => {
            linux_triple(arch).unwrap_or_else(|| format!("{arch}-unknown-linux-gnu"))
        }
        HostAlias::Freebsd => format!("{arch}-unknown-freebsd"),
    }
}

/// Plan the steps of one package.
///
/// `deps` are the staged dependency prefixes (`<name>`, `<out>/<arch>/<name>/dest/usr`) that
/// a `{dep:NAME}` configure placeholder expands to.
pub fn plan(
    kind: &str,
    package: &Package,
    ctx: &BuildContext,
    src: &Path,
    build: &Path,
    dest: &Path,
    deps: &[(String, PathBuf)],
) -> Result<Vec<PlannedStep>> {
    let mut resolved = package.clone();
    let wrapper = ctx.wrapper.display().to_string();
    let sysroot = ctx.sysroot.display().to_string();
    resolved.configure = expand_configure(&package.configure, deps)?
        .into_iter()
        .map(|flag| {
            Ok(expand_env_with(&flag, |name| std::env::var(name).ok())?
                .replace("{cc}", &wrapper)
                .replace("{sysroot}", &sysroot)
                .replace("{src}", &src.display().to_string()))
        })
        .collect::<Result<Vec<_>>>()?;
    resolved.make_args = expand_configure(&package.make_args, deps)?
        .into_iter()
        .map(|arg| {
            Ok(expand_env_with(&arg, |name| std::env::var(name).ok())?
                .replace("{cc}", &wrapper)
                .replace("{sysroot}", &sysroot)
                .replace("{src}", &src.display().to_string()))
        })
        .collect::<Result<Vec<_>>>()?;
    resolved.install_args = expand_configure(&package.install_args, deps)?
        .into_iter()
        .map(|arg| {
            Ok(expand_env_with(&arg, |name| std::env::var(name).ok())?
                .replace("{cc}", &wrapper)
                .replace("{sysroot}", &sysroot)
                .replace("{src}", &src.display().to_string()))
        })
        .collect::<Result<Vec<_>>>()?;
    let package = &resolved;
    let mut ctx = ctx.clone();
    if let Some(value) = package.host_alias.as_deref() {
        let Some(alias) = HostAlias::parse(value) else {
            bail!("host-alias-invalid:{value}");
        };
        ctx.host_alias = alias;
    }
    let ctx = &ctx;
    let jobs = package.jobs_make;
    match kind {
        "ac" => Ok(autotools(package, ctx, src, dest, jobs, deps)),
        "cf" => Ok(custom_configure(package, ctx, src, dest, jobs, deps)),
        "bs" => Ok(build_script(package, ctx, src, dest)),
        "mk" => Ok(make_only(package, ctx, src, dest, jobs)),
        "cm" => Ok(cmake(package, ctx, src, build, dest, deps)),
        "me" => Ok(meson(package, ctx, src, build, dest, jobs, deps)),
        "kc" => Ok(kconfig(package, ctx, src, jobs)),
        "ca" => cargo_app(package, ctx, src, build, dest, jobs),
        "b2" => b2(package, ctx, src, build, dest, jobs),
        "go" => go_toolchain(package, ctx, src, build, dest),
        "py" => python_package(package, src, build, dest, deps),
        other => bail!("builder-not-implemented:{other}"),
    }
}

/// Replace every `{dep:NAME}` in a configure flag with the dependency's staged prefix.
fn expand_configure(flags: &[String], deps: &[(String, PathBuf)]) -> Result<Vec<String>> {
    flags
        .iter()
        .map(|flag| {
            let mut expanded = flag.clone();
            for name in crate::world::dependency_placeholders(flag)? {
                let Some((_, prefix)) = deps.iter().find(|(dep, _)| dep == &name) else {
                    bail!("configure flag `{flag}` needs unstaged dependency `{name}`");
                };
                expanded =
                    expanded.replace(&format!("{{dep:{name}}}"), &prefix.display().to_string());
            }
            Ok(expanded)
        })
        .collect()
}

/// Replace every `{dep:NAME}` in a configure environment value.
fn expand_dep_value(value: &str, deps: &[(String, PathBuf)]) -> String {
    let mut expanded = value.to_string();
    let Ok(names) = crate::world::dependency_placeholders(value) else {
        return expanded;
    };
    for name in names {
        if let Some((_, prefix)) = deps.iter().find(|(dep, _)| dep == &name) {
            expanded = expanded.replace(&format!("{{dep:{name}}}"), &prefix.display().to_string());
        }
    }
    expanded
}

/// Replace every `{env:NAME}` in a configure flag with a value supplied by `lookup`.
fn expand_env_with(flag: &str, lookup: impl Fn(&str) -> Option<String>) -> Result<String> {
    let mut expanded = String::new();
    let mut rest = flag;
    while let Some(start) = rest.find("{env:") {
        expanded.push_str(&rest[..start]);
        let after = &rest[start + "{env:".len()..];
        let Some(end) = after.find('}') else {
            bail!("unterminated environment placeholder in `{flag}`");
        };
        let name = &after[..end];
        let Some(value) = lookup(name) else {
            bail!("environment placeholder `{name}` in `{flag}` is not set");
        };
        expanded.push_str(&value);
        rest = &after[end + 1..];
    }
    expanded.push_str(rest);
    Ok(expanded)
}

fn autotools(
    package: &Package,
    ctx: &BuildContext,
    src: &Path,
    dest: &Path,
    jobs: u32,
    deps: &[(String, PathBuf)],
) -> Vec<PlannedStep> {
    let src = &autotools_root(src);
    let configure = src.join("configure");
    let mut args = vec![
        format!("--build={}", ctx.build_triple),
        format!("--host={}", host_spec(&ctx.arch, ctx.host_alias)),
        "--prefix=/usr".to_string(),
        "--sysconfdir=/etc".to_string(),
        "--localstatedir=/var".to_string(),
        "--disable-dependency-tracking".to_string(),
    ];
    match ctx.link {
        LinkMode::Dynamic => {
            args.push("--enable-shared".to_string());
            args.push("--disable-static".to_string());
        }
        LinkMode::Static => {
            args.push("--disable-shared".to_string());
            args.push("--enable-static".to_string());
        }
    }
    args.extend(package.configure.iter().cloned());
    let mut steps = Vec::new();
    if needs_autoreconf(src) {
        steps.push(PlannedStep::new(
            "autoreconf",
            "autoreconf",
            vec!["-fi".to_string()],
            src,
        ));
    }
    steps.push(PlannedStep::new(
        "configure",
        configure.display().to_string(),
        args,
        src,
    ));
    if !package.configure_env.is_empty() {
        let step = steps.last_mut().expect("configure step");
        step.env = package
            .configure_env
            .iter()
            .map(|(key, value)| (key.clone(), expand_dep_value(value, deps)))
            .collect();
    }
    steps.push(PlannedStep::new(
        "make",
        ctx.make.clone(),
        {
            let mut args = vec![format!("-j{jobs}")];
            args.extend(package.make_args.iter().cloned());
            args
        },
        src,
    ));
    steps.push(PlannedStep::new(
        "install",
        ctx.make.clone(),
        {
            let mut args = vec!["install".to_string()];
            args.push(format!("DESTDIR={}", dest.display()));
            // PHP and a few other upstreams stage installs with INSTALL_ROOT
            // instead of DESTDIR; both point at the same destination.
            args.push(format!("INSTALL_ROOT={}", dest.display()));
            args.extend(package.install_args.iter().cloned());
            args
        },
        src,
    ));
    steps
}

/// A pristine upstream may keep the autotools tree one level down (`tcl/unix`,
/// `icu/source`). The root is the directory that holds `configure`, `configure.ac` or
/// `configure.in`: the source directory itself, or the single child that has one.
#[must_use]
fn autotools_root(src: &Path) -> PathBuf {
    let has_marker = |dir: &Path| {
        dir.join("configure").is_file()
            || dir.join("configure.ac").is_file()
            || dir.join("configure.in").is_file()
    };
    if has_marker(src) {
        return src.to_path_buf();
    }
    let mut candidates: Vec<PathBuf> = std::fs::read_dir(src)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.is_dir() && has_marker(path))
                .collect()
        })
        .unwrap_or_default();
    if candidates.len() == 1 {
        return candidates.remove(0);
    }
    // `tcl` ships both `unix/` and `win/`; `icu` uses `source/`. The POSIX tree is the one
    // a cross build wants, and the name is the upstream convention, not a guess.
    for preferred in ["unix", "source"] {
        if let Some(found) = candidates
            .iter()
            .find(|path| path.file_name().is_some_and(|name| name == preferred))
        {
            return found.clone();
        }
    }
    src.to_path_buf()
}

/// An autotools tree with `configure.ac`/`configure.in` but no generated `configure` (the
/// pristine `.orig.tar` layout) needs `autoreconf -fi` before `./configure`.
#[must_use]
fn needs_autoreconf(src: &Path) -> bool {
    !src.join("configure").is_file()
        && (src.join("configure.ac").is_file() || src.join("configure.in").is_file())
}

/// A pristine upstream may wrap the CMake project one or two levels down (`expat`).
/// The root is the directory that holds `CMakeLists.txt`, searched breadth-first within the
/// unpacked tree; a tree with several candidates keeps the unpacked root so the build fails
/// loudly instead of choosing the wrong project.
#[must_use]
fn cmake_root(src: &Path) -> PathBuf {
    let has_marker = |dir: &Path| dir.join("CMakeLists.txt").is_file();
    if has_marker(src) {
        return src.to_path_buf();
    }
    let mut candidates = Vec::new();
    let children = std::fs::read_dir(src)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    for child in &children {
        if has_marker(child) {
            candidates.push(child.clone());
            continue;
        }
        let grandchildren = std::fs::read_dir(child)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.path())
                    .filter(|path| path.is_dir() && has_marker(path))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        candidates.extend(grandchildren);
    }
    if candidates.len() == 1 {
        return candidates.remove(0);
    }
    src.to_path_buf()
}

/// The configure program of a source tree: OpenSSL ships `Configure`, most other `cf` trees
/// ship `configure`.
#[must_use]
fn configure_program(src: &std::path::Path) -> std::path::PathBuf {
    let lower = src.join("configure");
    if lower.is_file() {
        return lower;
    }
    let upper = src.join("Configure");
    if upper.is_file() {
        return upper;
    }
    lower
}

fn custom_configure(
    package: &Package,
    ctx: &BuildContext,
    src: &Path,
    dest: &Path,
    jobs: u32,
    deps: &[(String, PathBuf)],
) -> Vec<PlannedStep> {
    let configure = configure_program(src);
    let mut args = vec![
        package
            .configure_prefix
            .clone()
            .unwrap_or_else(|| "--prefix=/usr".to_string()),
    ];
    args.extend(package.configure.iter().cloned());
    let mut configure_step =
        PlannedStep::new("configure", configure.display().to_string(), args, src)
            .with_env("CC", ctx.wrapper.display().to_string())
            .with_env("AR", ctx.ar.clone())
            .with_env("RANLIB", ctx.ranlib.clone())
            .with_env("READELF", "readelf")
            .with_env("OBJDUMP", "objdump");
    for (key, value) in &package.configure_env {
        configure_step = configure_step.with_env(key, expand_dep_value(value, deps));
    }
    let mut steps = vec![
        configure_step,
        PlannedStep::new(
            "make",
            ctx.make.clone(),
            {
                let mut args = vec![format!("-j{jobs}")];
                args.extend(package.make_args.iter().cloned());
                args
            },
            src,
        ),
    ];
    if package.install {
        if let Some(script) = &package.install_script {
            steps.push(
                PlannedStep::new("install", "sh", vec![script.clone()], src)
                    .with_env("DESTDIR", dest.display().to_string())
                    .with_env("PREFIX", "/usr"),
            );
        } else {
            steps.push(PlannedStep::new(
                "install",
                ctx.make.clone(),
                vec![
                    "install".to_string(),
                    format!("DESTDIR={}", dest.display()),
                    "PREFIX=/usr".to_string(),
                ],
                src,
            ));
        }
    }
    steps
}

/// The `TARGET_OS` spelling a package's `Build.sh` understands.
fn target_os(alias: HostAlias) -> &'static str {
    match alias {
        HostAlias::Raven | HostAlias::Linux => "Linux",
        HostAlias::Freebsd => "FreeBSD",
    }
}

/// A source tree with its own `Build.sh` (mksh) instead of configure/make.
fn build_script(
    package: &Package,
    ctx: &BuildContext,
    src: &Path,
    dest: &Path,
) -> Vec<PlannedStep> {
    let mut args = vec!["Build.sh".to_string()];
    args.extend(package.build_args.iter().cloned());
    let mut steps = vec![
        PlannedStep::new("build", "sh", args, src)
            .with_env("CC", ctx.wrapper.display().to_string())
            .with_env("CXX", ctx.wrapper.display().to_string())
            .with_env("AR", ctx.ar.clone())
            .with_env("TARGET_OS", target_os(ctx.host_alias)),
    ];
    if package.install {
        if let Some(script) = &package.install_script {
            steps.push(
                PlannedStep::new("install", "sh", vec![script.clone()], src)
                    .with_env("DESTDIR", dest.display().to_string())
                    .with_env("PREFIX", "/usr"),
            );
            return steps;
        }
        let binary = package.name.clone();
        let manual = format!("{binary}.1");
        steps.push(PlannedStep::new(
            "install-binary",
            "install",
            vec![
                "-D".to_string(),
                "-m".to_string(),
                "0555".to_string(),
                binary.clone(),
                dest.join(format!("usr/bin/{binary}")).display().to_string(),
            ],
            src,
        ));
        steps.push(PlannedStep::new(
            "install-man",
            "install",
            vec![
                "-D".to_string(),
                "-m".to_string(),
                "0444".to_string(),
                manual.clone(),
                dest.join(format!("usr/share/man/man1/{manual}"))
                    .display()
                    .to_string(),
            ],
            src,
        ));
    }
    steps
}

/// A Cargo row (`ca`): build the named release binary for the Raven target and install it.
///
/// The row's package name is the binary name. The Raven target is static-only, so the
/// command links the sysroot `libc.a` and startup objects explicitly, exactly as the
/// in-tree Rust userland build does.
fn cargo_app(
    package: &Package,
    ctx: &BuildContext,
    src: &Path,
    build: &Path,
    dest: &Path,
    jobs: u32,
) -> Result<Vec<PlannedStep>> {
    let manifest = cargo_manifest(package, ctx, src)?;
    let cwd = manifest.parent().unwrap_or(src).to_path_buf();
    let home = std::env::var("HOME").context("HOME is not set for the cargo builder")?;
    let cargo_home = std::env::var("CARGO_HOME").unwrap_or_else(|_| format!("{home}/.cargo"));
    let rustup_home = std::env::var("RUSTUP_HOME").unwrap_or_else(|_| format!("{home}/.rustup"));
    let libdir = ctx.sysroot.join("usr/lib");
    let mut rustflags = String::from(
        "--cfg getrandom_backend=\"custom\" -C strip=symbols -C relocation-model=static",
    );
    if ctx.arch == "x86_64" {
        rustflags.push_str(" -C code-model=small");
    }
    for object in ["crt1.o", "crti.o", "libc.a", "crtn.o"] {
        rustflags.push_str(&format!(" -C link-arg={}", libdir.join(object).display()));
    }
    rustflags.push_str(&format!(" -C link-arg=-T{}", cargo_linker(ctx).display()));
    let target_env = ctx.triple.replace('-', "_");
    let build_step = PlannedStep::new(
        "build",
        "cargo",
        vec![
            "+ravenbsd".to_string(),
            "build".to_string(),
            "--release".to_string(),
            "--locked".to_string(),
            "--offline".to_string(),
            "--target".to_string(),
            ctx.triple.clone(),
            "--bin".to_string(),
            package.name.clone(),
            "--manifest-path".to_string(),
            manifest.display().to_string(),
            "--target-dir".to_string(),
            build.display().to_string(),
            "--jobs".to_string(),
            jobs.to_string(),
        ],
        &cwd,
    )
    .with_env("CARGO_HOME", cargo_home)
    .with_env("RUSTUP_HOME", rustup_home)
    .with_env("CARGO_NET_OFFLINE", "true")
    .with_env(
        &format!("CC_{target_env}"),
        ctx.wrapper.display().to_string(),
    )
    .with_env(
        &format!("CXX_{target_env}"),
        ctx.cxx_wrapper.display().to_string(),
    )
    .with_env(&format!("AR_{target_env}"), ctx.ar.clone())
    .with_env(&format!("RANLIB_{target_env}"), ctx.ranlib.clone())
    .with_env(
        &format!("CARGO_TARGET_{}_RUSTFLAGS", target_env.to_uppercase()),
        rustflags,
    );
    let binary = build.join(&ctx.triple).join("release").join(&package.name);
    let installed = dest.join("usr/bin").join(&package.name);
    let install_step = PlannedStep::new(
        "install",
        "install",
        vec![
            "-D".to_string(),
            "-m".to_string(),
            "0555".to_string(),
            binary.display().to_string(),
            installed.display().to_string(),
        ],
        src,
    );
    Ok(vec![build_step, install_step])
}

/// A Go toolchain row (`go`): build the pinned Go source tree with its own `make.bash`.
///
/// The source tree is the official `go<version>.src.tar.gz`; its `src/make.bash` builds the
/// toolchain for the host OS and architecture with a bootstrap Go tree discovered from `PATH`.
/// `GOTOOLCHAIN=local` keeps the build offline: without it the bootstrap `go` may switch to a
/// newer toolchain from the module proxy. The Go tree's C parts are not part of this row, so
/// `CGO_ENABLED=0` and the host C compiler replace the Raven target wrapper.
fn go_toolchain(
    package: &Package,
    ctx: &BuildContext,
    src: &Path,
    build: &Path,
    dest: &Path,
) -> Result<Vec<PlannedStep>> {
    if !src.join("src/make.bash").is_file() {
        bail!(
            "go-builder-no-toolchain-source: `{}` has no src/make.bash; only the Go toolchain source is built",
            package.name
        );
    }
    let cache = build
        .parent()
        .and_then(Path::parent)
        .unwrap_or(build)
        .join(".go");
    let build_step = PlannedStep::new(
        "build",
        "bash",
        vec!["./make.bash".to_string()],
        src.join("src"),
    )
    .with_env("CGO_ENABLED", "0")
    .with_env("GOTOOLCHAIN", "local")
    .with_env("GOENV", "off")
    .with_env("CC", ctx.host_cc.clone())
    .with_env("GOCACHE", cache.join("build").display().to_string())
    .with_env("GOMODCACHE", cache.join("pkg/mod").display().to_string());
    let mut steps = vec![build_step];
    for command in ["go", "gofmt"] {
        steps.push(PlannedStep::new(
            &format!("install-{command}"),
            "install",
            vec![
                "-D".to_string(),
                "-m".to_string(),
                "0555".to_string(),
                src.join("bin").join(command).display().to_string(),
                dest.join("usr/bin").join(command).display().to_string(),
            ],
            src,
        ));
    }
    Ok(steps)
}

/// A pure-Python package (`py`): install the frozen source tree into the staged target
/// Python's site-packages with the host interpreter.
///
/// The target Python is the row's declared `python3` dependency. Its staged
/// `lib/python3.X/site-packages` is the installation directory, so the files land where the
/// target interpreter looks for them. The package's own `setup.py install` runs under the host
/// python and only copies pure-Python files; no target code runs and no target compiler is
/// involved. The generated console scripts use `/usr/bin/python3`, the target interpreter.
///
/// A row has no configure or make step, so `install_args` are its `setup.py` global options
/// (for example `--pure` when the upstream build must not compile its optional C extensions).
/// Distutils accepts global options only before the subcommand, so they go there.
fn python_package(
    package: &Package,
    src: &Path,
    build: &Path,
    dest: &Path,
    deps: &[(String, PathBuf)],
) -> Result<Vec<PlannedStep>> {
    let root = python_source_root(src);
    if !root.join("setup.py").is_file() {
        bail!("py-builder-no-setup: `{}` has no setup.py", root.display());
    }
    let site_packages = target_site_packages(deps)?;
    std::fs::create_dir_all(build).with_context(|| format!("cannot create {}", build.display()))?;
    let record = build.join("install-record.txt");
    let mut args = vec!["setup.py".to_string()];
    args.extend(package.install_args.iter().cloned());
    args.push("install".to_string());
    args.extend([
        format!("--root={}", dest.display()),
        "--prefix=/usr".to_string(),
        format!("--install-lib=/usr/{}", site_packages.display()),
        "--no-compile".to_string(),
        format!("--record={}", record.display()),
    ]);
    Ok(vec![PlannedStep::new("install", "python3", args, root)])
}

/// The directory that holds a Python package's `setup.py`: the source root or its single
/// child, because a pristine upstream may wrap the project one level down.
fn python_source_root(src: &Path) -> PathBuf {
    if src.join("setup.py").is_file() {
        return src.to_path_buf();
    }
    let mut candidates: Vec<PathBuf> = std::fs::read_dir(src)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.is_dir() && path.join("setup.py").is_file())
                .collect()
        })
        .unwrap_or_default();
    if candidates.len() == 1 {
        return candidates.remove(0);
    }
    src.to_path_buf()
}

/// The target Python's site-packages directory relative to `/usr`, from the staged
/// `python3` dependency. A `py` row without a staged target Python cannot place its files.
fn target_site_packages(deps: &[(String, PathBuf)]) -> Result<PathBuf> {
    let Some((_, prefix)) = deps.iter().find(|(name, _)| name == "python3") else {
        bail!("py-builder-missing-python3: the row needs a staged python3 dependency");
    };
    for lib in ["lib", "lib64"] {
        let directory = prefix.join(lib);
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        let mut found: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let path = entry.path();
                let name = path.file_name()?.to_str()?;
                (name.starts_with("python3") && path.join("site-packages").is_dir())
                    .then(|| PathBuf::from(lib).join(name).join("site-packages"))
            })
            .collect();
        found.sort();
        match found.len() {
            0 => continue,
            1 => return Ok(found.remove(0)),
            _ => bail!(
                "py-builder-ambiguous-python3: `{}` has several site-packages trees",
                directory.display()
            ),
        }
    }
    bail!(
        "py-builder-no-site-packages: `{}` has no python3 site-packages tree",
        prefix.display()
    )
}

/// The Cargo manifest a row builds.
///
/// A row whose frozen URL is `in-tree:<path>` names a tree in this repository that carries
/// its own workspace and toolchain-relative dependencies (`raven-getrandom`, the vendored
/// `libc` and `raven-scheme`); build it in place. Every other row builds the extracted
/// frozen archive. The archive is still verified against the frozen row before planning.
fn cargo_manifest(package: &Package, ctx: &BuildContext, src: &Path) -> Result<PathBuf> {
    if let Some(relative) = package.url.strip_prefix("in-tree:") {
        let manifest = ctx.root.join(relative).join("Cargo.toml");
        if manifest.is_file() {
            return Ok(manifest);
        }
        bail!(
            "in-tree package `{}` source is missing: {}",
            package.name,
            manifest.display()
        );
    }
    Ok(src.join("Cargo.toml"))
}

/// The link script for a Cargo row.
///
/// Every Cargo row is a std program: it carries a `PT_TLS` image (Rust `#[thread_local]`)
/// and constructor arrays, so it links with `xtask/brush-<arch>.ld` like the in-tree
/// userland. The generic `userland/linker/<arch>.ld` layout has no TLS segment; a std
/// program linked with it addresses the thread control block instead of its TLS image.
/// Architectures without the std-program script keep the generic layout.
fn cargo_linker(ctx: &BuildContext) -> PathBuf {
    let std_linker = ctx
        .root
        .join("xtask")
        .join(format!("brush-{}.ld", ctx.arch));
    if std_linker.is_file() {
        return std_linker;
    }
    ctx.root
        .join("userland/linker")
        .join(format!("{}.ld", ctx.arch))
}

/// The `target-os` spelling Boost.Build understands for the host alias.
fn boost_target_os(alias: HostAlias) -> &'static str {
    match alias {
        HostAlias::Raven | HostAlias::Linux => "linux",
        HostAlias::Freebsd => "freebsd",
    }
}

/// A Boost source tree: `bootstrap.sh` builds the host `b2` driver, then `b2`
/// builds and installs the target libraries through a generated `user-config.jam`
/// that points the `gcc` toolset at the generated C++ wrapper.
fn b2(
    package: &Package,
    ctx: &BuildContext,
    src: &Path,
    build: &Path,
    dest: &Path,
    jobs: u32,
) -> Result<Vec<PlannedStep>> {
    std::fs::create_dir_all(build).with_context(|| format!("cannot create {}", build.display()))?;
    let user_config = build.join("user-config.jam");
    std::fs::write(
        &user_config,
        format!(
            "using gcc : raven : \"{}\" : <archiver>\"{}\" <ranlib>\"{}\" ;\n",
            ctx.cxx_wrapper.display(),
            ctx.ar,
            ctx.ranlib
        ),
    )
    .with_context(|| format!("cannot write {}", user_config.display()))?;
    let mut args = vec![format!("-j{jobs}")];
    args.extend(package.make_args.iter().cloned());
    args.push(format!("--user-config={}", user_config.display()));
    args.push("toolset=gcc-raven".to_string());
    args.push(format!("target-os={}", boost_target_os(ctx.host_alias)));
    args.push(format!("--prefix={}", dest.join("usr").display()));
    args.push(format!("--build-dir={}", build.display()));
    args.push("install".to_string());
    Ok(vec![
        PlannedStep::new(
            "configure",
            "sh",
            vec!["./bootstrap.sh".to_string(), "--without-icu".to_string()],
            src,
        ),
        PlannedStep::new("build", "./b2", args, src),
    ])
}

fn make_only(
    package: &Package,
    ctx: &BuildContext,
    src: &Path,
    dest: &Path,
    jobs: u32,
) -> Vec<PlannedStep> {
    let mut args = Vec::new();
    if package.make_e {
        args.push("-e".to_string());
    }
    args.push(format!("-j{jobs}"));
    args.push(format!("CC={}", ctx.wrapper.display()));
    if let Some(dir) = &package.make_dir {
        args.push("-C".to_string());
        args.push(dir.clone());
    }
    args.extend(package.make_args.iter().cloned());
    let mut steps = vec![PlannedStep::new("make", ctx.make.clone(), args, src)];
    if package.install {
        let mut install = Vec::new();
        if let Some(dir) = &package.make_dir {
            install.push("-C".to_string());
            install.push(dir.clone());
        }
        install.push("install".to_string());
        install.push(format!("DESTDIR={}", dest.display()));
        install.push("PREFIX=/usr".to_string());
        install.extend(package.install_args.iter().cloned());
        steps.push(PlannedStep::new("install", ctx.make.clone(), install, src));
    }
    steps
}

fn cmake(
    package: &Package,
    ctx: &BuildContext,
    src: &Path,
    build: &Path,
    dest: &Path,
    deps: &[(String, PathBuf)],
) -> Vec<PlannedStep> {
    let root = src;
    let src = &match &package.cmake_source {
        Some(subdir) => root.join(subdir),
        None => cmake_root(root),
    };
    let build = build.to_path_buf();
    let mut args = vec![
        "-S".to_string(),
        src.display().to_string(),
        "-B".to_string(),
        build.display().to_string(),
        "-G".to_string(),
        package
            .cmake_generator
            .clone()
            .unwrap_or_else(|| "Ninja".to_string()),
        format!("-DCMAKE_TOOLCHAIN_FILE={}", ctx.toolchain_cmake.display()),
        "-DCMAKE_INSTALL_PREFIX=/usr".to_string(),
        "-DCMAKE_BUILD_TYPE=Release".to_string(),
        format!(
            "-DBUILD_SHARED_LIBS={}",
            if ctx.link == LinkMode::Dynamic {
                "ON"
            } else {
                "OFF"
            }
        ),
    ];
    if !package.cflags.is_empty() {
        let flags = package.cflags.join(" ");
        args.push(format!("-DCMAKE_C_FLAGS={flags}"));
        args.push(format!("-DCMAKE_CXX_FLAGS={flags}"));
    }
    args.extend(package.configure.iter().cloned());
    if let Some(cache) = &package.cmake_cache {
        args.push("-C".to_string());
        args.push(src.join(cache).display().to_string());
    }
    if let Some(dep) = &package.cmake_abi_include
        && let Some((_, prefix)) = deps.iter().find(|(name, _)| name == dep)
    {
        args.push(format!(
            "-DLIBCXX_CXX_ABI_INCLUDE_PATHS={}/include/c++/v1",
            prefix.display()
        ));
    }
    if root.join("llvm").is_dir() {
        args.push(format!("-DLLVM_PATH={}", root.join("llvm").display()));
        args.push("-DLLVM_INCLUDE_TESTS=OFF".to_string());
    }
    vec![
        PlannedStep::new("configure", "cmake", args, src),
        PlannedStep::new(
            "build",
            "cmake",
            vec!["--build".to_string(), build.display().to_string()],
            src,
        ),
        PlannedStep::new(
            "install",
            "cmake",
            vec!["--install".to_string(), build.display().to_string()],
            src,
        )
        .with_env("DESTDIR", dest.display().to_string()),
    ]
}

fn meson(
    package: &Package,
    ctx: &BuildContext,
    src: &Path,
    build: &Path,
    dest: &Path,
    jobs: u32,
    deps: &[(String, PathBuf)],
) -> Vec<PlannedStep> {
    let cross = build.join("meson-cross.ini");
    let system = match ctx.host_alias {
        HostAlias::Freebsd => "freebsd",
        HostAlias::Raven | HostAlias::Linux => "linux",
    };
    let mut cross_text = String::new();
    cross_text.push_str("[binaries]\n");
    cross_text.push_str(&format!("c = '{}'\n", ctx.wrapper.display()));
    cross_text.push_str(&format!("cpp = '{}'\n", ctx.cxx_wrapper.display()));
    cross_text.push_str(&format!("ar = '{}'\n", ctx.ar));
    cross_text.push_str(&format!("ranlib = '{}'\n", ctx.ranlib));
    cross_text.push_str("strip = 'llvm-strip'\n");
    cross_text.push_str("pkgconfig = 'pkg-config'\n\n");
    cross_text.push_str("[host_machine]\n");
    cross_text.push_str(&format!("system = '{system}'\n"));
    cross_text.push_str(&format!("cpu_family = '{}'\n", ctx.arch));
    cross_text.push_str(&format!("cpu = '{}'\n", ctx.arch));
    cross_text.push_str("endian = 'little'\n\n");
    cross_text.push_str("[properties]\nneeds_exe_wrapper = true\n");
    let _ = std::fs::create_dir_all(build);
    let _ = std::fs::write(&cross, cross_text);
    let mut pkg_paths: Vec<String> = deps
        .iter()
        .map(|(_, prefix)| format!("{}/lib/pkgconfig", prefix.display()))
        .collect();
    pkg_paths.push(format!("{}/usr/lib/pkgconfig", ctx.sysroot.display()));
    let pkg_path = pkg_paths.join(":");
    let mut args = vec![
        "setup".to_string(),
        build.display().to_string(),
        src.display().to_string(),
        "--cross-file".to_string(),
        cross.display().to_string(),
        "--prefix=/usr".to_string(),
        "--buildtype=release".to_string(),
        "--wrap-mode=nodownload".to_string(),
        format!(
            "--default-library={}",
            if ctx.link == LinkMode::Dynamic {
                "shared"
            } else {
                "static"
            }
        ),
    ];
    args.extend(package.configure.iter().cloned());
    let mut setup = PlannedStep::new("configure", ctx.meson.clone(), args, src);
    setup = setup.with_env("PKG_CONFIG_PATH", pkg_path.clone());
    setup = setup.with_env(
        "PKG_CONFIG_LIBDIR",
        format!("{}/usr/lib/pkgconfig", ctx.sysroot.display()),
    );
    let mut steps = vec![
        setup,
        PlannedStep::new(
            "build",
            ctx.meson.clone(),
            vec![
                "compile".to_string(),
                "-C".to_string(),
                build.display().to_string(),
                format!("-j{jobs}"),
            ],
            src,
        ),
        PlannedStep::new(
            "install",
            ctx.meson.clone(),
            vec![
                "install".to_string(),
                "-C".to_string(),
                build.display().to_string(),
                "--destdir".to_string(),
                dest.display().to_string(),
            ],
            src,
        ),
    ];
    for step in &mut steps {
        step.env
            .push(("PKG_CONFIG_PATH".to_string(), pkg_path.clone()));
        step.env.push((
            "PKG_CONFIG_LIBDIR".to_string(),
            format!("{}/usr/lib/pkgconfig", ctx.sysroot.display()),
        ));
    }
    steps
}

fn kconfig(package: &Package, ctx: &BuildContext, src: &Path, jobs: u32) -> Vec<PlannedStep> {
    let mut steps = vec![PlannedStep::new(
        "configure",
        ctx.make.clone(),
        vec![package.config_target.clone()],
        src,
    )];
    if !package.config_lines.is_empty() {
        steps.push(PlannedStep::new(
            "oldconfig",
            ctx.make.clone(),
            vec!["oldconfig".to_string()],
            src,
        ));
    }
    let mut args = vec![
        format!("-j{jobs}"),
        format!("CC={}", ctx.wrapper.display()),
        format!("HOSTCC={}", ctx.host_cc),
    ];
    args.extend(package.make_args.iter().cloned());
    steps.push(PlannedStep::new("make", ctx.make.clone(), args, src));
    steps
}

/// Append `config_lines` to `src/.config` before `make oldconfig`.
pub fn apply_config_lines(src: &Path, lines: &[String]) -> Result<()> {
    if lines.is_empty() {
        return Ok(());
    }
    let path = src.join(".config");
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    for line in lines {
        let symbol = config_symbol(line);
        if let Some(symbol) = symbol {
            text = text
                .lines()
                .filter(|existing| {
                    !existing.starts_with(&format!("CONFIG_{symbol}="))
                        && *existing != format!("# CONFIG_{symbol} is not set")
                })
                .map(|existing| format!("{existing}\n"))
                .collect();
        }
        text.push_str(line);
        text.push('\n');
    }
    std::fs::write(&path, text)?;
    Ok(())
}

/// The symbol a Kconfig line sets, for replacing an earlier generated value.
fn config_symbol(line: &str) -> Option<&str> {
    if let Some(rest) = line.strip_prefix("# CONFIG_") {
        return rest.strip_suffix(" is not set");
    }
    line.strip_prefix("CONFIG_")?.split('=').next()
}

#[cfg(test)]
#[path = "builders_ut.rs"]
mod tests;
