// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `libc-world` command-line interface and the per-package build pipeline.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};

use libc_world::builders::{self, BuildContext, HostAlias, PlannedStep};
use libc_world::classify::{self, StepLog, SymbolIndex};
use libc_world::extract;
use libc_world::gate;
use libc_world::model::{IMPLEMENTED_BUILDERS, PackageResult, Step, elf_machine, triple};
use libc_world::packages;
use libc_world::patches;
use libc_world::report;
use libc_world::run::{self, RunSpec};
use libc_world::tarball;
use libc_world::world::{Package, World};
use libc_world::wrapper::{self, LinkMode};
use libc_world::{DEFAULT_OUT, DEFAULT_RESULTS, DEFAULT_WORLD};

const USAGE: &str = "\
usage:
  libc-world list    [--world F] [--tier N] [--subset NAME]
  libc-world check   [--world F] [--tarballs DIR] [--packages DIR] [--strict]
  libc-world build   (<name>... | --subset NAME | --tier N | --all) [--arch x86_64|aarch64|riscv64]
                     [--sysroot DIR] [--tarballs DIR] [--packages DIR] [--out build/libc-world] [--world F]
                     [--jobs N] [--timeout-secs N] [--link static|dynamic]
                     [--host-alias raven|linux|freebsd] [--results tools/libc-world/results]
                     [--symbols libc/ravenlibc/abi/census/symbols.toml] [--keep]
  libc-world report  [--results tools/libc-world/results] [--arch A]
  libc-world missing [--results tools/libc-world/results] [--arch A]
                     [--symbols F] [--resources DIR]
  libc-world fetch   --packages DIR [--manifest libc/ravenlibc/world.toml] [--licenses F]
                     [--releases F [--write-world]] [--source DIR]
                     [--subset NAME | --all | <name>...] [--dry-run]
  libc-world gate    [--results tools/libc-world/results] [--arch A] [--phase 1|2]
                     [--min-built N] [--world F]";

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("libc-world: {error:#}");
            ExitCode::from(2)
        }
    }
}

fn run() -> Result<u8> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = args.first().map(String::as_str) else {
        bail!("missing command\n{USAGE}");
    };
    match command {
        "list" => command_list(&args[1..]),
        "check" => command_check(&args[1..]),
        "build" => command_build(&args[1..]),
        "report" => command_report(&args[1..]),
        "missing" => command_missing(&args[1..]),
        "fetch" => command_fetch(&args[1..]),
        "gate" => command_gate(&args[1..]),
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            Ok(0)
        }
        other => bail!("unknown command `{other}`\n{USAGE}"),
    }
}

struct ValueParser<'a> {
    args: &'a [String],
    index: usize,
}

impl<'a> ValueParser<'a> {
    fn new(args: &'a [String]) -> Self {
        Self { args, index: 0 }
    }

    fn next(&mut self) -> Option<&'a str> {
        let value = self.args.get(self.index).map(String::as_str);
        if value.is_some() {
            self.index += 1;
        }
        value
    }

    fn value(&mut self, flag: &str) -> Result<&'a str> {
        let Some(value) = self.args.get(self.index) else {
            bail!("{flag} needs a value");
        };
        if value.starts_with("--") {
            bail!("{flag} needs a value");
        }
        self.index += 1;
        Ok(value)
    }
}

fn resolve(root: &Path, value: &str) -> PathBuf {
    let path = Path::new(value);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    }
}

fn command_list(args: &[String]) -> Result<u8> {
    let root = std::env::current_dir()?;
    let mut parser = ValueParser::new(args);
    let mut world_path = root.join(DEFAULT_WORLD);
    let mut tier = None;
    let mut subset = None;
    while let Some(flag) = parser.next() {
        match flag {
            "--world" => world_path = resolve(&root, parser.value("--world")?),
            "--tier" => {
                tier = Some(
                    parser
                        .value("--tier")?
                        .parse::<u8>()
                        .context("--tier needs a number")?,
                )
            }
            "--subset" => subset = Some(parser.value("--subset")?),
            other => bail!("unknown list flag `{other}`\n{USAGE}"),
        }
    }
    let world = World::load(&world_path)?;
    world.validate()?;
    let order = if tier.is_none() && subset.is_none() {
        let all: Vec<&Package> = world.packages().iter().collect();
        world.build_order(&all)?
    } else {
        world.select(&[], tier, subset)?
    };
    for package in order {
        println!("{}", package.name);
    }
    Ok(0)
}

fn command_check(args: &[String]) -> Result<u8> {
    let root = std::env::current_dir()?;
    let mut parser = ValueParser::new(args);
    let mut world_path = root.join(DEFAULT_WORLD);
    let mut tarballs = None;
    let mut packages_dir = None;
    let mut strict = false;
    while let Some(flag) = parser.next() {
        match flag {
            "--world" => world_path = resolve(&root, parser.value("--world")?),
            "--tarballs" => tarballs = Some(resolve(&root, parser.value("--tarballs")?)),
            "--packages" => packages_dir = Some(resolve(&root, parser.value("--packages")?)),
            "--strict" => strict = true,
            other => bail!("unknown check flag `{other}`\n{USAGE}"),
        }
    }
    let world = World::load(&world_path)?;
    if let Err(error) = world.validate() {
        eprintln!("libc-world: {error:#}");
        return Ok(1);
    }
    if strict && !world.is_frozen() {
        eprintln!(
            "libc-world: --strict requires freeze = `frozen`; the file is `{}`",
            world.freeze
        );
        return Ok(1);
    }
    if let Some(directory) = packages_dir {
        let mut failures = Vec::new();
        for package in world.packages() {
            if packages::required(package, IMPLEMENTED_BUILDERS)
                && let Err(error) = packages::resolve(&directory, package)
            {
                failures.push(format!("{}: {error:#}", package.name));
            }
        }
        if !failures.is_empty() {
            for failure in &failures {
                eprintln!("package input: {failure}");
            }
            eprintln!(
                "libc-world: {} package input(s) invalid under {}",
                failures.len(),
                directory.display()
            );
            return Ok(1);
        }
    }
    if let Some(directory) = tarballs {
        let mut missing = Vec::new();
        for package in world.packages() {
            if package.version == "PLACEHOLDER" {
                continue;
            }
            if !directory.join(&package.tarball).is_file() {
                missing.push(package.name.clone());
            }
        }
        if !missing.is_empty() {
            for name in &missing {
                eprintln!("missing tarball: {name}");
            }
            eprintln!(
                "libc-world: {} tarball(s) absent under {}",
                missing.len(),
                directory.display()
            );
            return Ok(1);
        }
    }
    let documented = world
        .packages()
        .iter()
        .filter(|package| package.n <= 200)
        .count();
    let extensions = world.packages().len().saturating_sub(documented);
    let extension_note = if extensions == 0 {
        String::new()
    } else {
        format!(" + {extensions} extension")
    };
    println!(
        "libc-world: ok ({} packages{}, {} weighted, freeze {})",
        documented,
        extension_note,
        world.weighted_total(),
        world.freeze
    );
    Ok(0)
}

struct BuildOptions {
    arch: String,
    sysroot: PathBuf,
    tarballs: PathBuf,
    packages: Option<PathBuf>,
    out: PathBuf,
    results: PathBuf,
    symbols: PathBuf,
    jobs: usize,
    timeout_secs: u64,
    link: LinkMode,
    host_alias: HostAlias,
    keep: bool,
}

fn command_build(args: &[String]) -> Result<u8> {
    let root = std::env::current_dir()?;
    let mut parser = ValueParser::new(args);
    let mut names = Vec::new();
    let mut tier = None;
    let mut subset = None;
    let mut all = false;
    let mut arch = "x86_64".to_string();
    let mut sysroot = None;
    let mut tarballs = None;
    let mut packages_dir = None;
    let mut out = root.join(DEFAULT_OUT);
    let mut world_path = root.join(DEFAULT_WORLD);
    let mut results = root.join(DEFAULT_RESULTS);
    let mut symbols = root.join("libc/ravenlibc/abi/census/symbols.toml");
    let mut jobs = 1usize;
    let mut timeout_secs = 3600u64;
    let mut link = LinkMode::Dynamic;
    let mut host_alias = HostAlias::Raven;
    let mut keep = false;
    while let Some(flag) = parser.next() {
        match flag {
            "--all" => all = true,
            "--arch" => arch = parser.value("--arch")?.to_string(),
            "--sysroot" => sysroot = Some(resolve(&root, parser.value("--sysroot")?)),
            "--tarballs" => tarballs = Some(resolve(&root, parser.value("--tarballs")?)),
            "--packages" => packages_dir = Some(resolve(&root, parser.value("--packages")?)),
            "--out" => out = resolve(&root, parser.value("--out")?),
            "--world" => world_path = resolve(&root, parser.value("--world")?),
            "--results" => results = resolve(&root, parser.value("--results")?),
            "--symbols" => symbols = resolve(&root, parser.value("--symbols")?),
            "--jobs" => jobs = parser.value("--jobs")?.parse().context("--jobs")?,
            "--timeout-secs" => {
                timeout_secs = parser
                    .value("--timeout-secs")?
                    .parse()
                    .context("--timeout-secs")?
            }
            "--link" => {
                let value = parser.value("--link")?;
                link = LinkMode::parse(value)
                    .ok_or_else(|| anyhow::anyhow!("unknown link mode `{value}`"))?;
            }
            "--host-alias" => {
                let value = parser.value("--host-alias")?;
                host_alias = HostAlias::parse(value)
                    .ok_or_else(|| anyhow::anyhow!("unknown host alias `{value}`"))?;
            }
            "--keep" => keep = true,
            "--tier" => tier = Some(parser.value("--tier")?.parse::<u8>().context("--tier")?),
            "--subset" => subset = Some(parser.value("--subset")?.to_string()),
            value if value.starts_with('-') => bail!("unknown build flag `{value}`\n{USAGE}"),
            value => names.push(value.to_string()),
        }
    }
    if jobs == 0 {
        bail!("--jobs must be at least 1");
    }
    if elf_machine(&arch).is_none() {
        bail!("unknown architecture `{arch}`");
    }
    let sysroot = sysroot.unwrap_or_else(|| root.join("build").join(&arch).join("sysroot"));
    if !sysroot.is_dir() {
        bail!(
            "missing sysroot {}; run `cargo xtask libc-pack --arch {arch}` first",
            sysroot.display()
        );
    }
    let tarballs = tarballs.unwrap_or_else(|| discover_resources(&root).join("world-src"));
    let world = World::load(&world_path)?;
    world.validate_structure(200, 197.0)?;
    let selection = if all {
        let every: Vec<&Package> = world.packages().iter().collect();
        world.build_order(&every)?
    } else {
        world.select(&names, tier, subset.as_deref())?
    };
    if let Some(directory) = &packages_dir {
        for package in &selection {
            if package.optional || !IMPLEMENTED_BUILDERS.contains(&package.build.as_str()) {
                continue;
            }
            if package.version == "PLACEHOLDER" {
                // A fully placeholder row is outside the frozen selection; it is skipped and
                // never counted. A selected row with missing inputs still fails hard below.
                continue;
            }
            packages::resolve(directory, package)
                .with_context(|| format!("package input for `{}`", package.name))?;
        }
    }
    let options = BuildOptions {
        arch,
        sysroot,
        tarballs,
        packages: packages_dir,
        out,
        results,
        symbols,
        jobs,
        timeout_secs,
        link,
        host_alias,
        keep,
    };
    let tools = Tools::discover();
    let needs_cmake = selection.iter().any(|package| package.build == "cm");
    if let Some(tool) = tools.missing(needs_cmake) {
        eprintln!("skipped: {tool} not found");
        return Ok(77);
    }
    let build_triple = tools.dumpmachine()?;
    run_build(&selection, &options, &tools, &build_triple)?;
    Ok(0)
}

fn command_report(args: &[String]) -> Result<u8> {
    let root = std::env::current_dir()?;
    let mut parser = ValueParser::new(args);
    let mut results = root.join(DEFAULT_RESULTS);
    let mut arch = "x86_64".to_string();
    while let Some(flag) = parser.next() {
        match flag {
            "--results" => results = resolve(&root, parser.value("--results")?),
            "--arch" => arch = parser.value("--arch")?.to_string(),
            "--out" => {
                let _ = parser.value("--out")?;
            }
            other => bail!("unknown report flag `{other}`\n{USAGE}"),
        }
    }
    let world = World::load(&root.join(DEFAULT_WORLD))?;
    let all = report::read_results(&results.join(&arch))?;
    if all.is_empty() {
        bail!("no results under {}", results.join(&arch).display());
    }
    report::write_world(&results, &arch, &all, &world)?;
    let built = all.iter().filter(|result| result.is_built()).count();
    println!(
        "libc-world report: {} package(s), {} built, written to {}",
        all.len(),
        built,
        results.join(&arch).display()
    );
    Ok(0)
}

fn command_missing(args: &[String]) -> Result<u8> {
    let root = std::env::current_dir()?;
    let mut parser = ValueParser::new(args);
    let mut results = root.join(DEFAULT_RESULTS);
    let mut arch = "x86_64".to_string();
    let mut symbols = root.join("libc/ravenlibc/abi/census/symbols.toml");
    let mut resources = discover_resources(&root);
    while let Some(flag) = parser.next() {
        match flag {
            "--results" => results = resolve(&root, parser.value("--results")?),
            "--arch" => arch = parser.value("--arch")?.to_string(),
            "--symbols" => symbols = resolve(&root, parser.value("--symbols")?),
            "--resources" => resources = resolve(&root, parser.value("--resources")?),
            other => bail!("unknown missing flag `{other}`\n{USAGE}"),
        }
    }
    let index = SymbolIndex::load(&symbols)?;
    print!(
        "{}",
        report::missing_backlog(&results, &arch, &index, &resources)?
    );
    Ok(0)
}

fn command_fetch(args: &[String]) -> Result<u8> {
    let root = std::env::current_dir()?;
    let mut parser = ValueParser::new(args);
    let mut packages = None;
    let mut world_path = root.join(DEFAULT_WORLD);
    let mut licenses_path = root.join("tools/libc-world/licenses.toml");
    let mut releases_path = None;
    let mut write_world = false;
    let mut source = None;
    let mut subset = None;
    let mut all = false;
    let mut dry_run = false;
    let mut names = Vec::new();
    while let Some(flag) = parser.next() {
        match flag {
            "--packages" => packages = Some(resolve(&root, parser.value("--packages")?)),
            "--manifest" | "--world" => world_path = resolve(&root, parser.value(flag)?),
            "--licenses" => licenses_path = resolve(&root, parser.value("--licenses")?),
            "--releases" => releases_path = Some(resolve(&root, parser.value("--releases")?)),
            "--write-world" => write_world = true,
            "--source" => source = Some(resolve(&root, parser.value("--source")?)),
            "--subset" => subset = Some(parser.value("--subset")?.to_string()),
            "--all" => all = true,
            "--dry-run" => dry_run = true,
            value if value.starts_with('-') => bail!("unknown fetch flag `{value}`\n{USAGE}"),
            value => names.push(value.to_string()),
        }
    }
    let Some(packages) = packages else {
        bail!("fetch needs --packages DIR\n{USAGE}");
    };
    if let Some(releases_path) = releases_path {
        let releases = packages::releases(&releases_path)?;
        let selected: Vec<&packages::Release> = if names.is_empty() {
            releases.values().collect()
        } else {
            names
                .iter()
                .map(|name| {
                    releases.get(name).with_context(|| {
                        format!("no release `{name}` in {}", releases_path.display())
                    })
                })
                .collect::<Result<Vec<_>>>()?
        };
        let mut frozen = std::collections::BTreeMap::new();
        for release in selected {
            if dry_run {
                println!(
                    "would fetch\t{}\t{}\t{}",
                    release.name, release.version, release.url
                );
                continue;
            }
            let temporary = std::env::temp_dir().join(format!(
                "k600-fetch-{}-{}",
                std::process::id(),
                release.name
            ));
            fs::create_dir_all(&temporary)?;
            let installed = match &source {
                Some(directory) => packages::install_release(&packages, release, directory),
                None => {
                    let status = std::process::Command::new("curl")
                        .args([
                            "--fail",
                            "--silent",
                            "--show-error",
                            "--location",
                            "--output",
                        ])
                        .arg(temporary.join(&release.tarball))
                        .arg(&release.url)
                        .status()
                        .with_context(|| format!("cannot run curl for `{}`", release.name))?;
                    if status.success() {
                        packages::install_release(&packages, release, &temporary)
                    } else {
                        Err(anyhow::anyhow!(
                            "download failed for `{}` from {}",
                            release.name,
                            release.url
                        ))
                    }
                }
            };
            let _ = fs::remove_dir_all(&temporary);
            let digest = installed?;
            frozen.insert(
                release.name.clone(),
                libc_world::freeze::Frozen {
                    version: release.version.clone(),
                    url: release.url.clone(),
                    sha256: digest,
                    tarball: release.tarball.clone(),
                },
            );
            println!("fetched\t{}\t{}", release.name, release.version);
        }
        if write_world && !dry_run {
            let text = fs::read_to_string(&world_path)
                .with_context(|| format!("cannot read {}", world_path.display()))?;
            let output = libc_world::freeze::apply(&text, &frozen)?;
            fs::write(&world_path, output)
                .with_context(|| format!("cannot write {}", world_path.display()))?;
            println!(
                "libc-world fetch: wrote the freeze to {}",
                world_path.display()
            );
        }
        println!(
            "libc-world fetch: {} release(s) {}",
            frozen.len(),
            if dry_run { "planned" } else { "installed" }
        );
        return Ok(0);
    }
    let world = World::load(&world_path)?;
    world.validate()?;
    let selection: Vec<&Package> = if all || (names.is_empty() && subset.is_none()) {
        let mut frozen: Vec<&Package> = world
            .packages()
            .iter()
            .filter(|package| fetch_all_eligible(package))
            .collect();
        frozen.sort_by_key(|package| package.n);
        frozen
    } else {
        world.select(&names, None, subset.as_deref())?
    };
    let licences = packages::licenses(&licenses_path)?;
    let mut fetched = 0usize;
    for package in selection {
        if package.optional || !IMPLEMENTED_BUILDERS.contains(&package.build.as_str()) {
            continue;
        }
        if package.version == libc_world::world::PLACEHOLDER {
            bail!(
                "package `{}` is not frozen in {}",
                package.name,
                world_path.display()
            );
        }
        let license = licences.get(&package.name).with_context(|| {
            format!(
                "no licence recorded for `{}` in {}",
                package.name,
                licenses_path.display()
            )
        })?;
        if dry_run {
            println!(
                "would fetch\t{}\t{}\t{}",
                package.name, package.version, package.url
            );
            continue;
        }
        match &source {
            Some(directory) => {
                packages::install_from_source(&packages, package, directory, license)?;
            }
            None => {
                let temporary = std::env::temp_dir().join(format!(
                    "k600-fetch-{}-{}",
                    std::process::id(),
                    package.n
                ));
                fs::create_dir_all(&temporary)?;
                let status = std::process::Command::new("curl")
                    .args([
                        "--fail",
                        "--silent",
                        "--show-error",
                        "--location",
                        "--output",
                    ])
                    .arg(temporary.join(&package.tarball))
                    .arg(&package.url)
                    .status()
                    .with_context(|| format!("cannot run curl for `{}`", package.name))?;
                if !status.success() {
                    let _ = fs::remove_dir_all(&temporary);
                    bail!(
                        "download failed for `{}` from {}",
                        package.name,
                        package.url
                    );
                }
                let installed =
                    packages::install_from_source(&packages, package, &temporary, license);
                let _ = fs::remove_dir_all(&temporary);
                installed?;
            }
        }
        println!("fetched\t{}\t{}", package.name, package.version);
        fetched += 1;
    }
    println!(
        "libc-world fetch: {fetched} package(s) {}",
        if dry_run { "planned" } else { "installed" }
    );
    Ok(0)
}

fn command_gate(args: &[String]) -> Result<u8> {
    let root = std::env::current_dir()?;
    let mut parser = ValueParser::new(args);
    let mut results = root.join(DEFAULT_RESULTS);
    let mut arch = "x86_64".to_string();
    let mut phase = 1u8;
    let mut min_built = 100u32;
    let mut world_path = root.join(DEFAULT_WORLD);
    while let Some(flag) = parser.next() {
        match flag {
            "--results" => results = resolve(&root, parser.value("--results")?),
            "--arch" => arch = parser.value("--arch")?.to_string(),
            "--phase" => phase = parser.value("--phase")?.parse().context("--phase")?,
            "--min-built" => {
                min_built = parser
                    .value("--min-built")?
                    .parse()
                    .context("--min-built")?
            }
            "--world" => world_path = resolve(&root, parser.value("--world")?),
            other => bail!("unknown gate flag `{other}`\n{USAGE}"),
        }
    }
    if phase != 1 && phase != 2 {
        bail!("--phase must be 1 or 2");
    }
    // A results directory is either the arch directory itself (fixtures) or the root.
    let directory = if results.join(&arch).is_dir()
        && fs::read_dir(results.join(&arch))
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.ok())
            .any(|entry| {
                entry
                    .path()
                    .extension()
                    .is_some_and(|extension| extension == "json")
            }) {
        results.join(&arch)
    } else {
        results
    };
    let world = World::load(&world_path)?;
    let all = report::read_results(&directory)?;
    let report = gate::evaluate(&all, &world, phase, min_built);
    for line in &report.lines {
        println!("{line}");
    }
    Ok(if report.met { 0 } else { 1 })
}

fn discover_resources(root: &Path) -> PathBuf {
    let base = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut directory = Some(base.as_path());
    while let Some(current) = directory {
        let candidate = current.join("ravenbsd-resources");
        if candidate.is_dir() {
            return candidate;
        }
        directory = current.parent();
    }
    root.parent().unwrap_or(root).join("ravenbsd-resources")
}

/// Host tools resolved once per run.
struct Tools {
    clang: String,
    ld_lld: Option<String>,
    ar: String,
    ranlib: String,
    nm: String,
    strip: String,
    tar: String,
    patch: String,
    make: String,
    host_cc: String,
    host_cxx: String,
    pkg_config: String,
    cmake: Option<String>,
    meson: Option<String>,
    ninja: Option<String>,
    path: String,
}

impl Tools {
    fn discover() -> Self {
        let path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string());
        let find = |name: &str| find_tool(&path, name);
        let ar = find("llvm-ar").unwrap_or_else(|| "ar".to_string());
        Self {
            clang: find("clang").unwrap_or_else(|| "clang".to_string()),
            ld_lld: find("ld.lld"),
            ar: ar.clone(),
            ranlib: find("llvm-ranlib").unwrap_or(ar),
            nm: find("llvm-nm").unwrap_or_else(|| "nm".to_string()),
            strip: find("llvm-strip").unwrap_or_else(|| "strip".to_string()),
            tar: find("tar").unwrap_or_else(|| "tar".to_string()),
            patch: find("patch").unwrap_or_else(|| "patch".to_string()),
            make: find("make").unwrap_or_else(|| "make".to_string()),
            host_cc: find("cc").unwrap_or_else(|| "cc".to_string()),
            host_cxx: find("c++")
                .or_else(|| find("g++"))
                .unwrap_or_else(|| "c++".to_string()),
            pkg_config: find("pkg-config").unwrap_or_else(|| "pkg-config".to_string()),
            cmake: find("cmake"),
            meson: find("meson"),
            ninja: find("ninja"),
            path,
        }
    }

    /// The first required tool that is absent.
    fn missing(&self, needs_cmake: bool) -> Option<String> {
        if self.ld_lld.is_none() {
            return Some("ld.lld".to_string());
        }
        for (name, path) in [
            ("clang", find_tool(&self.path, &self.clang)),
            ("llvm-ar", find_tool(&self.path, &self.ar)),
            ("tar", find_tool(&self.path, &self.tar)),
            ("patch", find_tool(&self.path, &self.patch)),
            ("make", find_tool(&self.path, &self.make)),
        ] {
            if path.is_none() {
                return Some(name.to_string());
            }
        }
        if needs_cmake {
            if self.cmake.is_none() {
                return Some("cmake".to_string());
            }
            if self.ninja.is_none() {
                return Some("ninja".to_string());
            }
        }
        None
    }

    fn dumpmachine(&self) -> Result<String> {
        let output = std::process::Command::new(&self.clang)
            .arg("-dumpmachine")
            .output()
            .with_context(|| format!("cannot run `{} -dumpmachine`", self.clang))?;
        if !output.status.success() {
            bail!("`{} -dumpmachine` failed", self.clang);
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }
}

fn find_tool(path: &str, name: &str) -> Option<String> {
    if name.contains('/') && Path::new(name).is_file() {
        return Some(name.to_string());
    }
    for directory in path.split(':') {
        if directory.is_empty() {
            continue;
        }
        let candidate = Path::new(directory).join(name);
        if candidate.is_file() {
            return Some(candidate.display().to_string());
        }
    }
    None
}

fn cmake_system_name(alias: HostAlias) -> &'static str {
    match alias {
        HostAlias::Linux => "Linux",
        HostAlias::Freebsd => "FreeBSD",
        HostAlias::Raven => "Generic",
    }
}

fn run_build(
    selection: &[&Package],
    options: &BuildOptions,
    tools: &Tools,
    build_triple: &str,
) -> Result<()> {
    let arch_dir = options.out.join(&options.arch);
    let wrapper = arch_dir.join("bin/raven-cc");
    wrapper::write_wrapper(&wrapper, &options.arch, &options.sysroot, options.link)?;
    let cxx_wrapper = arch_dir.join("bin/raven-c++");
    wrapper::write_cxx_wrapper(&cxx_wrapper, &options.sysroot)?;
    let toolchain = arch_dir.join("toolchain.cmake");
    wrapper::write_toolchain_cmake(
        &toolchain,
        &options.arch,
        cmake_system_name(options.host_alias),
        &wrapper,
        &options.sysroot,
        &[],
        options.link,
    )?;
    // A row may record a static rescue in `world.toml`. Its wrapper lives in a
    // separate directory so the C++ driver finds the matching C driver.
    let static_dir = arch_dir.join("bin-static");
    let static_wrapper = static_dir.join("raven-cc");
    let static_sysroot = arch_dir.join("sysroot-static");
    wrapper::write_wrapper(
        &static_wrapper,
        &options.arch,
        &static_sysroot,
        LinkMode::Static,
    )?;
    let static_cxx_wrapper = static_dir.join("raven-c++");
    wrapper::write_cxx_wrapper(&static_cxx_wrapper, &static_sysroot)?;
    let static_toolchain = arch_dir.join("toolchain-static.cmake");
    wrapper::write_toolchain_cmake(
        &static_toolchain,
        &options.arch,
        cmake_system_name(options.host_alias),
        &static_wrapper,
        &static_sysroot,
        &[],
        LinkMode::Static,
    )?;
    let index = SymbolIndex::load(&options.symbols)?;
    let ctx = BuildContext {
        root: std::env::current_dir()?,
        arch: options.arch.clone(),
        triple: triple(&options.arch).unwrap_or_default(),
        build_triple: build_triple.to_string(),
        wrapper: wrapper.clone(),
        cxx_wrapper,
        ar: tools.ar.clone(),
        ranlib: tools.ranlib.clone(),
        make: tools.make.clone(),
        host_cc: tools.host_cc.clone(),
        sysroot: options.sysroot.clone(),
        toolchain_cmake: toolchain,
        static_toolchain_cmake: static_toolchain,
        static_sysroot,
        host_alias: options.host_alias,
        meson: {
            let venv = options.out.join("host-meson-venv/bin/meson");
            let staged = options.out.join("host-meson/bin/meson");
            if venv.is_file() {
                venv.display().to_string()
            } else if staged.is_file() {
                staged.display().to_string()
            } else {
                tools.meson.clone().unwrap_or_else(|| "meson".to_string())
            }
        },
        link: options.link,
    };
    let selected_names: BTreeSet<&str> = selection
        .iter()
        .map(|package| package.name.as_str())
        .collect();
    let mut results: BTreeMap<String, PackageResult> = BTreeMap::new();
    let mut pending: Vec<&Package> = selection.to_vec();
    while !pending.is_empty() {
        let ready: Vec<usize> = pending
            .iter()
            .enumerate()
            .filter(|(_, package)| {
                package
                    .needs
                    .iter()
                    .filter(|need| selected_names.contains(need.as_str()))
                    .all(|need| results.contains_key(need))
            })
            .map(|(index, _)| index)
            .collect();
        if ready.is_empty() {
            bail!("needs cycle among the selected packages");
        }
        let count = ready.len().min(options.jobs.max(1));
        let chosen: Vec<&Package> = ready[..count].iter().map(|index| pending[*index]).collect();
        let results_ref = &results;
        let ctx_ref = &ctx;
        let index_ref = &index;
        let selected_ref = &selected_names;
        let mut built = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for package in &chosen {
                let dep_dests =
                    dependency_dests(package, &options.out.join(&options.arch), &results);
                let dep_prefixes =
                    dependency_prefixes(package, &options.out.join(&options.arch), &results);
                handles.push(scope.spawn(move || {
                    let blocked = package.needs.iter().find(|need| {
                        selected_ref.contains(need.as_str())
                            && !results_ref
                                .get(*need)
                                .is_some_and(|result| result.is_built())
                    });
                    if let Some(need) = blocked {
                        return PackageResult::new(
                            package.n,
                            &package.name,
                            &package.version,
                            &format!("blocked-by:{need}"),
                        );
                    }
                    match build_one(
                        package,
                        options,
                        tools,
                        ctx_ref,
                        index_ref,
                        &dep_dests,
                        &dep_prefixes,
                    ) {
                        Ok(result) => result,
                        Err(error) => {
                            let mut result = PackageResult::new(
                                package.n,
                                &package.name,
                                &package.version,
                                "failed",
                            );
                            result.failure = Some(libc_world::model::Failure {
                                class: "other".to_string(),
                                detail: format!("{error:#}"),
                            });
                            result
                        }
                    }
                }));
            }
            handles
                .into_iter()
                .map(|handle| handle.join())
                .collect::<Vec<_>>()
        });
        let chosen_names: BTreeSet<String> =
            chosen.iter().map(|package| package.name.clone()).collect();
        drop(chosen);
        pending.retain(|package| !chosen_names.contains(&package.name));
        for joined in built.drain(..) {
            let result = joined.map_err(|_| anyhow::anyhow!("a build worker panicked"))?;
            report::write_result(&options.results, &options.arch, &result)?;
            results.insert(result.name.clone(), result);
        }
    }
    let mut sorted: Vec<&PackageResult> = results.values().collect();
    sorted.sort_by_key(|result| result.n);
    for result in &sorted {
        println!("{}\t{}", result.name, result.status);
    }
    let built = sorted.iter().filter(|result| result.is_built()).count();
    println!(
        "libc-world: {} package(s), {} built, {} not built",
        sorted.len(),
        built,
        sorted.len() - built
    );
    Ok(())
}

fn build_one(
    package: &Package,
    options: &BuildOptions,
    tools: &Tools,
    ctx: &BuildContext,
    index: &SymbolIndex,
    deps: &[PathBuf],
    dep_prefixes: &[(String, PathBuf)],
) -> Result<PackageResult> {
    let mut result = PackageResult::new(package.n, &package.name, &package.version, "placeholder");
    // The row may pin the configure host (a package with a real BSD path); report the host that
    // configure actually received, not only the CLI default.
    let effective_host = package
        .host_alias
        .as_deref()
        .and_then(HostAlias::parse)
        .unwrap_or(options.host_alias);
    result.host_alias = effective_host.as_str().to_string();
    // The Raven Rust target is static-only; a `ca` row links the static sysroot libc even
    // when the CLI asks for the C default link mode. A row may also record its own rescue.
    let row_link = if package.build == "ca" {
        LinkMode::Static
    } else {
        package
            .link
            .as_deref()
            .and_then(LinkMode::parse)
            .unwrap_or(options.link)
    };
    result.link = row_link.as_str().to_string();
    if package.version == "PLACEHOLDER" {
        result.failure = Some(libc_world::model::Failure {
            class: "placeholder".to_string(),
            detail: "version not frozen (H-12)".to_string(),
        });
        return Ok(result);
    }
    let package_dir = options.out.join(&options.arch).join(&package.name);
    let src = package_dir.join("src");
    let build = package_dir.join("build");
    let dest = package_dir.join("dest");
    let log = package_dir.join("log");
    if package_dir.exists() {
        fs::remove_dir_all(&package_dir)?;
    }
    fs::create_dir_all(&src)?;
    fs::create_dir_all(&dest)?;
    fs::create_dir_all(&log)?;

    let tarball_path = match &options.packages {
        Some(directory) => {
            packages::resolve(directory, package)
                .with_context(|| format!("package input for `{}`", package.name))?
                .archive
        }
        None => options.tarballs.join(&package.tarball),
    };
    if !tarball_path.is_file() {
        result.status = "tarball-missing".to_string();
        result.failure = Some(libc_world::model::Failure {
            class: "tarball-missing".to_string(),
            detail: "owner has not supplied it (H-11)".to_string(),
        });
        return Ok(result);
    }
    let digest = tarball::file_sha256(&tarball_path)?;
    if !package.sha256.eq_ignore_ascii_case(&digest) {
        result.status = "tarball-bad-sha".to_string();
        result.failure = Some(libc_world::model::Failure {
            class: "tarball-bad-sha".to_string(),
            detail: format!("expected {}, got {digest}", package.sha256),
        });
        return Ok(result);
    }
    let entries = tarball::list(&tools.tar, &tarball_path)?;
    if let Err(problem) = tarball::check(&entries) {
        result.status = problem.status().to_string();
        result.failure = Some(libc_world::model::Failure {
            class: problem.status().to_string(),
            detail: problem.reason().to_string(),
        });
        return Ok(result);
    }
    tarball::extract(
        &tools.tar,
        &tarball_path,
        &src,
        tarball::has_single_root(&entries),
    )?;
    if let Some(name) = &package.source_archive {
        let nested = tarball::nested_archive(&src, name)
            .with_context(|| format!("nested source archive for `{}`", package.name))?;
        let nested_entries = tarball::list(&tools.tar, &nested)?;
        if let Err(problem) = tarball::check(&nested_entries) {
            result.status = problem.status().to_string();
            result.failure = Some(libc_world::model::Failure {
                class: problem.status().to_string(),
                detail: problem.reason().to_string(),
            });
            return Ok(result);
        }
        tarball::extract(
            &tools.tar,
            &nested,
            &src,
            tarball::has_single_root(&nested_entries),
        )?;
    }
    if let Some(overlay) = &package.overlay {
        let overlay_path = match &options.packages {
            Some(directory) => packages::resolve_extra(&directory.join(&package.name), overlay)
                .with_context(|| format!("package overlay for `{}`", package.name))?,
            None => options.tarballs.join(overlay),
        };
        let overlay_entries = tarball::list(&tools.tar, &overlay_path)?;
        tarball::extract(
            &tools.tar,
            &overlay_path,
            &src,
            tarball::has_single_root(&overlay_entries),
        )?;
    }

    let patch_dir = std::path::absolute(Path::new("tools/libc-world/patches"))?.join(&package.name);
    let applied = patches::apply_all(&tools.patch, &patch_dir, &src)?;
    let counts = patches::account(&applied);
    result.libc_patches = counts.libc;
    result.platform_patches = counts.platform;
    result.toolchain_patches = counts.toolchain;
    for patch in &applied {
        result.patches.push(libc_world::model::PatchRecord {
            file: patch.file.clone(),
            class: patch.header.class.as_str().to_string(),
            reason: patch.header.reason.clone(),
            reclassified_as_libc: patch.reclassified_as_libc,
        });
        if patch.reclassified_as_libc {
            eprintln!("reclassified-as-libc: {}", patch.file);
        }
    }
    result.configure_flags_disabled_because_libc = package
        .flag_notes
        .iter()
        .filter(|(_, note)| note.starts_with("libc:"))
        .map(|(flag, _)| flag.clone())
        .collect();
    package.verify_not_required(&src)?;

    let mut local_ctx = ctx.clone();
    local_ctx.link = row_link;
    if row_link == LinkMode::Static && options.link != LinkMode::Static {
        // The static rescue uses the matching C/C++ driver pair and toolchain file.
        let arch_dir = ctx
            .wrapper
            .parent()
            .and_then(|bin| bin.parent())
            .unwrap_or_else(|| Path::new("."));
        let static_dir = arch_dir.join("bin-static");
        local_ctx.wrapper = static_dir.join("raven-cc");
        local_ctx.cxx_wrapper = static_dir.join("raven-c++");
        local_ctx.toolchain_cmake = ctx.static_toolchain_cmake.clone();
        local_ctx.sysroot = ctx.static_sysroot.clone();
    }
    if package.build == "cm" && (!deps.is_empty() || effective_host != options.host_alias) {
        let toolchain = package_dir.join("toolchain.cmake");
        wrapper::write_toolchain_cmake(
            &toolchain,
            &options.arch,
            cmake_system_name(effective_host),
            &local_ctx.wrapper,
            &local_ctx.sysroot,
            deps,
            row_link,
        )?;
        local_ctx.toolchain_cmake = toolchain;
    }
    let ctx = &local_ctx;
    let steps = match builders::plan(
        &package.build,
        package,
        ctx,
        &src,
        &build,
        &dest,
        dep_prefixes,
    ) {
        Ok(steps) => steps,
        Err(error) => {
            result.status = "skipped".to_string();
            result.failure = Some(libc_world::model::Failure {
                class: "skipped".to_string(),
                detail: error.to_string(),
            });
            return Ok(result);
        }
    };
    if package.build == "kc" && !package.config_lines.is_empty() {
        builders::apply_config_lines(&src, &package.config_lines)?;
    }
    let env = step_environment(package, options, tools, ctx, &log, &dest, deps);
    let mut logs = Vec::new();
    let mut timed_out = false;
    for planned in &steps {
        if planned.name == "oldconfig" {
            builders::apply_config_lines(&src, &package.config_lines)?;
        }
        if planned.name == "configure" && package.build == "ac" {
            // GNU config.sub has no ravenbsd OS entry in any released copy; answer the
            // canonical host triple from the harness instead of patching 100 sources.
            for path in libc_world::config_sub::prepare(&src, &ctx.triple)
                .with_context(|| format!("config.sub preparation for `{}`", package.name))?
            {
                eprintln!("config-sub: {} {}", package.name, path.display());
            }
        }
        let output = execute_step(planned, &env, options.timeout_secs, &log)?;
        logs.push(StepLog {
            name: planned.name.clone(),
            exit: output.exit,
            text: output.text.clone(),
        });
        result.steps.push(Step {
            name: planned.name.clone(),
            exit: output.exit,
        });
        if output.timed_out {
            timed_out = true;
            break;
        }
        if !matches!(output.exit, Some(0)) {
            break;
        }
    }
    if !timed_out && logs.iter().all(|log| matches!(log.exit, Some(0))) {
        strip_libtool_archives(&dest)?;
    }
    let extraction = extract::scan(
        &tools.nm,
        &scan_roots(package, &src, &build, &dest),
        &options.arch,
        &ctx.sysroot,
        &log,
    )?;
    result.undefined_symbols = u32::try_from(extraction.undefined.len()).unwrap_or(u32::MAX);
    result.headers_used = u32::try_from(extraction.headers.len()).unwrap_or(u32::MAX);
    result.libs = extraction.libs.iter().cloned().collect();
    libc_world::census_out::write_undef(
        &options.results,
        &options.arch,
        &package.name,
        &extraction.undefined,
    )?;
    report::write_headers(
        &options.results,
        &options.arch,
        &package.name,
        &extraction.headers,
    )?;
    result.size_bytes = directory_size(&dest)?;

    let replacements = vec![
        (src.clone(), "<src>"),
        (options.sysroot.clone(), "<sysroot>"),
        (options.out.clone(), "<out>"),
    ];
    let justified: BTreeSet<String> = package
        .flag_notes
        .iter()
        .filter(|(_, note)| note.starts_with("platform:"))
        .map(|(flag, _)| flag.clone())
        .collect();
    let not_required_refs: Vec<&libc_world::world::NotRequired> =
        package.not_required.iter().collect();
    // Sub-configures kept in `src` (binutils/gcc) are not part of the make
    // transcript. Add their `config.log` text so the any-context-yes rule sees
    // a probe that one sub-configure found; a later no must not hide it.
    let mut classify_logs = logs.clone();
    for path in config_logs(&src) {
        if let Ok(text) = std::fs::read_to_string(&path) {
            let yes = config_yes_lines(&text);
            if !yes.is_empty() {
                classify_logs.push(StepLog {
                    name: "config-log".to_string(),
                    exit: Some(0),
                    text: yes,
                });
            }
        }
    }
    let classified = classify::classify_full(
        &classify_logs,
        index,
        &replacements,
        &justified,
        &not_required_refs,
    );
    if timed_out {
        result.status = "timeout".to_string();
        result.failure = Some(libc_world::model::Failure {
            class: "timeout".to_string(),
            detail: "step exceeded --timeout-secs".to_string(),
        });
    } else if logs.iter().any(|log| !matches!(log.exit, Some(0))) {
        result.status = "failed".to_string();
        if let Some(classified) = classified {
            result.findings = classified.findings;
            result.failure = Some(libc_world::model::Failure {
                class: classified.class,
                detail: classified.detail,
            });
            result.implicit_decls = classified.implicit_decls.into_iter().collect();
            result.missing_headers = classified.missing_headers.into_iter().collect();
            result.missing_libs = classified.missing_libs.into_iter().collect();
            result.libc_probe_failed = classified.libc_probe_failed.into_iter().collect();
            result.libc_probe_not_required =
                classified.libc_probe_not_required.into_iter().collect();
        } else {
            result.failure = Some(libc_world::model::Failure {
                class: "other".to_string(),
                detail: "step failed without a classifier match".to_string(),
            });
        }
    } else if classify::no_op_build(&logs) {
        result.status = "failed".to_string();
        result.failure = Some(libc_world::model::Failure {
            class: "noop-build".to_string(),
            detail: "the make/install step reported nothing to be done; no target build occurred"
                .to_string(),
        });
    } else {
        result.status = "built".to_string();
        if let Some(classified) = classified {
            result.findings = classified.findings;
            result.libc_probe_failed = classified.libc_probe_failed.into_iter().collect();
            result.libc_probe_not_required =
                classified.libc_probe_not_required.into_iter().collect();
            result.implicit_decls = classified.implicit_decls.into_iter().collect();
            result.missing_headers = classified.missing_headers.into_iter().collect();
            result.missing_libs = classified.missing_libs.into_iter().collect();
        }
    }
    if !options.keep {
        let _ = fs::remove_dir_all(&src);
        let _ = fs::remove_dir_all(&build);
    }
    Ok(result)
}

/// Turn a `config.log` into the `checking for NAME... yes` lines the
/// any-context rule understands. The log spells the two halves as separate
/// lines (`checking for NAME` then `configure:...: result: yes`).
fn config_yes_lines(text: &str) -> String {
    let mut out = String::new();
    let mut checking: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(position) = line.find("checking for ") {
            let rest = &line[position + "checking for ".len()..];
            if !rest.contains("... ") {
                checking = Some(rest.trim().to_string());
                continue;
            }
        }
        if line.contains("result: yes") {
            if let Some(name) = checking.take() {
                out.push_str("checking for ");
                out.push_str(&name);
                out.push_str("... yes\n");
            }
        } else if line.contains("result: no") {
            checking = None;
        }
    }
    out
}

/// Every `config.log` below a package source tree (bounded depth 4).
fn config_logs(root: &Path) -> Vec<std::path::PathBuf> {
    fn walk(directory: &Path, depth: u8, out: &mut Vec<std::path::PathBuf>) {
        if depth == 0 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, depth.saturating_sub(1), out);
            } else if path.file_name().and_then(|name| name.to_str()) == Some("config.log") {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, 4, &mut out);
    out
}

/// Built dependency trees to stage: those built in this invocation and those whose `dest`
/// tree already exists from an earlier invocation.
fn dependency_dests(
    package: &Package,
    arch_dir: &Path,
    results: &std::collections::BTreeMap<String, PackageResult>,
) -> Vec<PathBuf> {
    package
        .needs
        .iter()
        .filter_map(|need| {
            let dest = arch_dir.join(need).join("dest");
            if results.contains_key(need.as_str()) || dest.is_dir() {
                Some(dest)
            } else {
                None
            }
        })
        .collect()
}

/// Staged dependency prefixes for `{dep:NAME}` configure placeholders, keyed by package name.
fn dependency_prefixes(
    package: &Package,
    arch_dir: &Path,
    results: &std::collections::BTreeMap<String, PackageResult>,
) -> Vec<(String, PathBuf)> {
    package
        .needs
        .iter()
        .filter_map(|need| {
            let dest = arch_dir.join(need).join("dest");
            if results.contains_key(need.as_str()) || dest.is_dir() {
                Some((need.clone(), dest.join("usr")))
            } else {
                None
            }
        })
        .collect()
}

/// A row is in the `fetch --all` selection when its builder is implemented, the row is
/// non-optional and its freeze is real. A fully placeholder row stays outside the frozen
/// selection, exactly as `check` and `build` treat it.
fn fetch_all_eligible(package: &Package) -> bool {
    !package.optional
        && IMPLEMENTED_BUILDERS.contains(&package.build.as_str())
        && package.version != libc_world::world::PLACEHOLDER
}

/// A `pkg-config` wrapper that adds `--static` only for a static build, so both
/// shell invocations and build scripts that exec the variable as a program get the
/// `Libs.private` entries there. A bare `pkg-config --static` value breaks
/// crates that exec the variable as a program. The dynamic wave must not ask
/// pkg-config for static link lines; it uses the shared `.pc` metadata.
fn pkg_config_wrapper(log: &Path, real: &str, link: LinkMode) -> String {
    if link == LinkMode::Dynamic {
        return real.to_string();
    }
    let Some(directory) = log.parent() else {
        return format!("{real} --static");
    };
    let path = directory.join("pkg-config-static");
    let script = format!("#!/bin/sh\nexec {real} --static \"$@\"\n");
    if fs::write(&path, script).is_err() {
        return format!("{real} --static");
    }
    use std::os::unix::fs::PermissionsExt;
    if fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).is_err() {
        return format!("{real} --static");
    }
    path.display().to_string()
}

/// Native build interpreters staged under `<out>/host-python/<version>/bin`.
///
/// A cross build of a package whose configure demands a same-version native
/// interpreter (CPython 3.13) finds it here without hardcoding a version.
fn host_python_bins(out: &Path) -> Vec<String> {
    let root = out.join("host-python");
    let mut bins = Vec::new();
    if let Ok(entries) = fs::read_dir(&root) {
        for entry in entries.filter_map(Result::ok) {
            let bin = entry.path().join("bin");
            if bin.is_dir() {
                bins.push(bin.display().to_string());
            }
        }
    }
    bins.sort();
    bins
}

/// The step `PATH`: the staged native interpreters first, then the build host tools.
///
/// A `py` row installs pure Python with the build host interpreter, so it takes the host
/// tools alone. The staged interpreter exists for configure probes that demand a
/// same-version CPython; it need not carry the stdlib extension modules (`_bz2`) or
/// setuptools that an upstream `setup.py install` requires.
fn step_path(build: &str, out: &Path, tool_path: &str) -> String {
    let mut parts = Vec::new();
    if build != "py" {
        parts = host_python_bins(out);
    }
    parts.push(tool_path.to_string());
    parts.join(":")
}

fn step_environment(
    package: &Package,
    options: &BuildOptions,
    tools: &Tools,
    ctx: &BuildContext,
    log: &Path,
    dest: &Path,
    deps: &[PathBuf],
) -> Vec<(String, String)> {
    let mut includes: Vec<String> = Vec::new();
    if let Some(packages) = &options.packages {
        let package_headers = packages.join(&package.name).join("include");
        if package_headers.is_dir() {
            // A package may ship its own build-time header set (for example the Linux UAPI
            // headers a Linux-only tool includes); it is external package input, not a libc
            // contract.
            includes.push(format!("-isystem {}", package_headers.display()));
        }
    }
    includes.extend(
        deps.iter()
            .map(|dep| format!("-I{}/usr/include", dep.display())),
    );
    let library_paths: Vec<String> = deps
        .iter()
        .flat_map(|dep| {
            [
                format!("-L{}/usr/lib", dep.display()),
                format!("-L{}/usr/lib64", dep.display()),
            ]
        })
        .collect();
    let pkg_paths: Vec<String> = deps
        .iter()
        .flat_map(|dep| {
            [
                format!("{}/usr/lib/pkgconfig", dep.display()),
                format!("{}/usr/lib64/pkgconfig", dep.display()),
            ]
        })
        .collect();
    let prefixes: Vec<String> = deps
        .iter()
        .map(|dep| format!("{}/usr", dep.display()))
        .collect();
    let includes_cmake: Vec<String> = deps
        .iter()
        .map(|dep| format!("{}/usr/include", dep.display()))
        .collect();
    let libraries_cmake: Vec<String> = deps
        .iter()
        .flat_map(|dep| {
            [
                format!("{}/usr/lib", dep.display()),
                format!("{}/usr/lib64", dep.display()),
            ]
        })
        .collect();
    let mut env = vec![
        (
            "PATH".to_string(),
            step_path(&package.build, &options.out, &tools.path),
        ),
        ("CC".to_string(), ctx.wrapper.display().to_string()),
        ("CXX".to_string(), ctx.cxx_wrapper.display().to_string()),
        (
            "CC_FOR_TARGET".to_string(),
            ctx.wrapper.display().to_string(),
        ),
        (
            "CXX_FOR_TARGET".to_string(),
            ctx.cxx_wrapper.display().to_string(),
        ),
        ("CC_FOR_BUILD".to_string(), tools.host_cc.clone()),
        ("CXX_FOR_BUILD".to_string(), tools.host_cxx.clone()),
        ("HOST_CC".to_string(), tools.host_cc.clone()),
        ("NM".to_string(), tools.nm.clone()),
        ("STRIP".to_string(), tools.strip.clone()),
        ("RAVEN_WORLD_LOG".to_string(), log.display().to_string()),
        (
            "CFLAGS".to_string(),
            [includes.join(" "), package.cflags.join(" ")]
                .join(" ")
                .trim()
                .to_string(),
        ),
        (
            "CPPFLAGS".to_string(),
            [includes.join(" "), package.cflags.join(" ")]
                .join(" ")
                .trim()
                .to_string(),
        ),
        (
            "CXXFLAGS".to_string(),
            [includes.join(" "), package.cflags.join(" ")]
                .join(" ")
                .trim()
                .to_string(),
        ),
        ("LDFLAGS".to_string(), library_paths.join(" ")),
        ("PKG_CONFIG_PATH".to_string(), pkg_paths.join(":")),
        // The gate links static archives, so pkg-config must report the
        // Libs.private entries (for example libxml2's -lz -llzma) as well.
        (
            "PKG_CONFIG".to_string(),
            pkg_config_wrapper(log, &tools.pkg_config, ctx.link),
        ),
        ("CMAKE_PREFIX_PATH".to_string(), prefixes.join(":")),
        ("CMAKE_INCLUDE_PATH".to_string(), includes_cmake.join(":")),
        ("CMAKE_LIBRARY_PATH".to_string(), libraries_cmake.join(":")),
        // Staged dependency .pc files carry absolute target prefixes. Setting
        // PKG_CONFIG_SYSROOT_DIR would prepend the sysroot to those absolute
        // paths and break them. Sysroot .pc files use /usr prefixes, which the
        // compiler already maps through --sysroot; the variable stays unset.
        (
            "PKG_CONFIG_LIBDIR".to_string(),
            ctx.sysroot.join("usr/lib/pkgconfig").display().to_string(),
        ),
        (
            "HOME".to_string(),
            options
                .out
                .join(&options.arch)
                .join(&package.name)
                .join("home")
                .display()
                .to_string(),
        ),
        ("TZ".to_string(), "UTC".to_string()),
        ("LC_ALL".to_string(), "C".to_string()),
        ("MAKEINFO".to_string(), "true".to_string()),
        // The target cannot execute locale probes; these are gnulib's documented
        // "no usable locale" answers, not a libc capability claim.
        ("gt_cv_locale_fr".to_string(), "none".to_string()),
        ("gt_cv_locale_fr_utf8".to_string(), "none".to_string()),
        ("gt_cv_locale_ja".to_string(), "none".to_string()),
        ("gt_cv_locale_zh_CN".to_string(), "none".to_string()),
        ("gt_cv_locale_tr_utf8".to_string(), "none".to_string()),
        ("gt_cv_locale_en_utf8".to_string(), "none".to_string()),
        ("DESTDIR".to_string(), dest.display().to_string()),
    ];
    if let Some(openssl) = deps.iter().find(|dep| {
        dep.parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "openssl")
    }) {
        env.push((
            "OPENSSL_ROOT_DIR".to_string(),
            openssl.join("usr").display().to_string(),
        ));
    }
    // Make-based source trees such as lua spell `AR` with the archive operation (`ar rcu`);
    // overriding it with a bare path drops the operation. Leave their defaults, which use the
    // host `ar` (the archive container is architecture-neutral). Autoconf/CMake get the LLVM
    // tools explicitly.
    if package.build != "mk" {
        env.push(("AR".to_string(), tools.ar.clone()));
        env.push(("RANLIB".to_string(), tools.ranlib.clone()));
    }
    target_tool_overrides(&mut env, |key| std::env::var(key).ok());
    env
}

/// A package may supply a GCC build compiler that runs on the build machine (the
/// Canadian-cross build compiler); its target-tool variables override the
/// default wrappers for every step of that package.
fn target_tool_overrides(env: &mut Vec<(String, String)>, lookup: impl Fn(&str) -> Option<String>) {
    for key in [
        "CC_FOR_TARGET",
        "CXX_FOR_TARGET",
        "GCC_FOR_TARGET",
        "GFORTRAN_FOR_TARGET",
        "F77_FOR_TARGET",
        "FC_FOR_TARGET",
        "OBJC_FOR_TARGET",
    ] {
        if let Some(value) = lookup(key) {
            env.push((key.to_string(), value));
        }
    }
}

fn execute_step(
    planned: &PlannedStep,
    env: &[(String, String)],
    timeout_secs: u64,
    log: &Path,
) -> Result<run::RunOutput> {
    let mut spec = RunSpec::new(
        planned.program.clone(),
        planned.args.clone(),
        planned.cwd.clone(),
        log.join(format!("{}.log", planned.name)),
        timeout_secs,
    );
    spec.env = env.to_vec();
    for (key, value) in &planned.env {
        spec = spec.with_env(key.clone(), value.clone());
    }
    run::run(&spec)
}

/// Roots for the symbol scan. A CMake monorepo build stages only its install
/// tree; walking the whole LLVM source tree for objects is pointless and slow.
fn scan_roots(package: &Package, src: &Path, build: &Path, dest: &Path) -> Vec<PathBuf> {
    if package.cmake_source.is_some() {
        vec![dest.to_path_buf()]
    } else {
        vec![src.to_path_buf(), build.to_path_buf(), dest.to_path_buf()]
    }
}

fn directory_size(directory: &Path) -> Result<u64> {
    let mut total = 0u64;
    if !directory.is_dir() {
        return Ok(0);
    }
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        if metadata.is_dir() {
            total += directory_size(&entry.path())?;
        } else if metadata.is_file() {
            total += metadata.len();
        }
    }
    Ok(total)
}

/// Remove libtool `.la` archives from a staged install.
///
/// A package installs with `--prefix=/usr` and `DESTDIR=<dest>`, so a staged
/// `.la` still names `/usr/lib` as its libdir. A dependent libtool then resolves
/// that to a missing host file instead of the staged archive. The build link mode
/// is static, which needs only the `.a`, so the archive records are dropped.
fn strip_libtool_archives(dest: &Path) -> Result<()> {
    for directory in [dest.join("usr/lib"), dest.join("usr/lib64")] {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("cannot read {}", directory.display()));
            }
        };
        for entry in entries {
            let path = entry?.path();
            if path.is_file() && path.extension().is_some_and(|extension| extension == "la") {
                fs::remove_file(&path)
                    .with_context(|| format!("cannot remove {}", path.display()))?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "main_ut.rs"]
mod tests;
