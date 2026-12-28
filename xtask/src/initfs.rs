// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Initial filesystem packing and profile-driven user builds.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use raven_elf::{Elf, Machine};
use raven_initfs::InitfsBuilder;

use crate::build::{self, Arch, Component};
use crate::profiles::{Profile, Program};
use crate::repo::Workspace;
use crate::uutils;

/// The reproducible initfs epoch.
///
/// `SOURCE_DATE_EPOCH` wins when the caller sets it for an A/B reproducible build; otherwise the
/// commit timestamp is used. The host clock is never consulted. The last fallback is the
/// documented default epoch, so an entry never falls back to 1970.
pub(crate) fn image_epoch(root: &Path) -> u64 {
    if let Some(epoch) = crate::image::source_date_epoch()
        && let Ok(value) = u64::try_from(epoch)
    {
        return value;
    }
    crate::repo::head_info(root)
        .ok()
        .and_then(|head| u64::try_from(head.epoch).ok())
        .unwrap_or(raven_initfs::DEFAULT_EPOCH)
}

/// Whether a profile program is built static rather than PIE.
///
/// Only the kernel's first `/init` must remain static: `start_init` rejects
/// `PT_INTERP`. Services spawned by init can resolve their interpreter and libc
/// from the same verified initfs, before the file service or UFS pivot exists.
fn program_is_static(program: &Program) -> bool {
    program.path == "/init"
}

/// Use the same linkage policy for the bootstrap initfs and persistent root.
pub(crate) fn build_profile_programs(
    workspace: &Workspace,
    arch: Arch,
    profile: &Profile,
    release: bool,
) -> Result<()> {
    let mut groups: std::collections::BTreeMap<
        (bool, Vec<String>),
        std::collections::BTreeSet<String>,
    > = std::collections::BTreeMap::new();
    for program in &profile.initfs.programs {
        let dynamic = profile.initfs.dynamic && !program_is_static(program);
        let mut features = program.features.clone();
        features.sort();
        features.dedup();
        if features.iter().any(|feature| feature == "tls") && !dynamic {
            bail!(
                "profile `{}` program `{}` requests TLS in a static userland; TLS requires dynamic linkage",
                profile.name,
                program.path
            );
        }
        groups
            .entry((dynamic, features))
            .or_default()
            .insert(program.package.clone());
    }
    for ((dynamic, features), packages) in groups {
        let selected: Vec<(String, Vec<String>)> = packages
            .into_iter()
            .map(|package| (package, features.clone()))
            .collect();
        let code = build::run_with_features(
            workspace,
            Component::User,
            arch,
            release,
            &selected,
            dynamic,
        )?;
        if code != 0 {
            bail!("user program build failed (dynamic={dynamic}) with exit code {code}");
        }
    }
    Ok(())
}

/// Build `build/<arch>/initfs.img` from the profile's programs.
pub(crate) fn run(root: &Path, arch: Arch, profile: &str) -> Result<u8> {
    let path = build(root, arch, profile)?;
    println!("{}", path.display());
    Ok(0)
}

/// Build the initfs and return its path.
pub(crate) fn build(root: &Path, arch: Arch, profile_name: &str) -> Result<PathBuf> {
    let profile = Profile::load(root, profile_name)?;
    prepare(root, arch, &profile)?;
    pack(root, arch, &profile, image_epoch(root))
}

fn prepare(root: &Path, arch: Arch, profile: &Profile) -> Result<()> {
    ensure_prerequisites(root, arch, profile)?;
    let workspace = Workspace::load(root)?;
    let release = release_user_programs(
        profile.initfs.release,
        std::env::var("RAVEN_USER_RELEASE").ok().as_deref(),
    );
    build_profile_programs(&workspace, arch, profile, release)
}

/// Prepare the full SD payload once, including generated UFS-only add-ons.
/// The bootstrap selects from those same build products and may supply its
/// own regular configuration files for recovery.
pub(crate) fn build_sd_bootstrap(
    root: &Path,
    arch: Arch,
    payload: &Profile,
    name: &str,
) -> Result<PathBuf> {
    use crate::distribution::incremental;
    let boot = Profile::load(root, name)?;
    if boot.initfs.dynamic != payload.initfs.dynamic
        || boot.initfs.release != payload.initfs.release
        || !boot
            .initfs
            .programs
            .iter()
            .all(|p| payload.initfs.programs.contains(p))
        || !boot
            .initfs
            .files
            .iter()
            .filter(|f| f.generated)
            .all(|f| payload.initfs.files.contains(f))
    {
        bail!("{name}: bootstrap build products must match the SD payload");
    }
    prepare(root, arch, payload)?;
    if !incremental::worker(root) {
        return pack(root, arch, &boot, image_epoch(root));
    }
    let epoch = std::env::var("RAVEN_BOOT_EPOCH")?.parse()?;
    let stamp = incremental::bootstrap(root, arch, &boot, epoch)?;
    if stamp.current() {
        println!("==> Reusing verified bootstrap initfs");
        let output = &stamp.outputs[0];
        verify_dynamic_payload(
            &fs::read(output)?,
            root,
            arch,
            stages_dynamic_runtime(&boot),
        )?;
        return Ok(output.clone());
    }
    let path = pack(root, arch, &boot, epoch)?;
    stamp.record()?;
    Ok(path)
}

fn pack(root: &Path, arch: Arch, profile: &Profile, epoch: u64) -> Result<PathBuf> {
    let mut builder = InitfsBuilder::new().with_image_epoch(epoch);
    for program in &profile.initfs.programs {
        let path = build::artifact_path(root, arch, Component::User, &program.package);
        let data = fs::read(&path).with_context(|| {
            format!(
                "cannot read built user program {} (package `{}` missing from the user build?)",
                path.display(),
                program.package
            )
        })?;
        if profile.initfs.dynamic {
            require_dynamic_application(arch, &program.path, &data)?;
        }
        pack_program(&mut builder, program, &data)?;
    }
    for (path, source) in dynamic_stage_files(arch, profile.initfs.dynamic) {
        let data = fs::read(root.join(&source)).with_context(|| {
            format!(
                "cannot read dynamic runtime {source} for initfs path {path}; libc-link must stage it"
            )
        })?;
        builder.add_file(path, &data, 0o755)?;
    }
    for file in &profile.initfs.files {
        let source = source_path(root, arch, &file.src);
        let data = fs::read(&source).with_context(|| {
            format!(
                "cannot read profile file {} for initfs path {} (resolved {})",
                file.src,
                file.path,
                source.display()
            )
        })?;
        verify_staged_elf(arch, &source, &data)
            .with_context(|| format!("initfs path {}", file.path))?;
        if profile.initfs.dynamic {
            require_dynamic_application(arch, &file.path, &data)?;
        }
        builder.add_file(&file.path, &data, file.mode)?;
    }
    let image = builder.build();
    verify_dynamic_payload(&image, root, arch, stages_dynamic_runtime(profile))?;
    let output = root.join("build").join(arch.as_str()).join("initfs.img");
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    fs::write(&output, image).with_context(|| format!("cannot write {}", output.display()))?;
    Ok(output)
}

/// Add one profile program to the image with its declared file mode.
fn pack_program(builder: &mut InitfsBuilder, program: &Program, data: &[u8]) -> Result<()> {
    builder
        .add_file(&program.path, data, program.mode)
        .with_context(|| format!("cannot pack program {} ({})", program.path, program.package))?;
    Ok(())
}

/// Reject static applications in a dynamic image, including generated files.
/// The first init and the self-bootstrapping loader are the executable
/// exceptions; DSOs under /lib are not applications.
pub(crate) fn require_dynamic_application(arch: Arch, path: &str, data: &[u8]) -> Result<()> {
    if path == "/init"
        || path == "/usr/libexec/ld-elf.so.1"
        || path.starts_with("/usr/lib/")
        || !data.starts_with(b"\x7fELF")
    {
        return Ok(());
    }
    let machine = match arch {
        Arch::X86_64 => Machine::X86_64,
        Arch::Aarch64 => Machine::Aarch64,
        Arch::Riscv64 => Machine::Riscv64,
    };
    let elf = Elf::parse(data, machine, 0..0x0000_7FFF_FFFF_F000)
        .map_err(|error| anyhow!("{path}: invalid userspace ELF: {error:?}"))?;
    if elf.interp() != Some("/usr/libexec/ld-elf.so.1") {
        bail!("{path}: static executable in dynamic image (missing required PT_INTERP)");
    }
    Ok(())
}

/// Resolve the user-program profile from the profile's `[initfs] release` switch and
/// `RAVEN_USER_RELEASE`.
///
/// `RAVEN_USER_RELEASE=1` forces the release profile and `=0` forces debug; any other value (or
/// absence) leaves the profile's decision. This keeps the environment override used by
/// `release-gate` and the K63 matrix while `cargo xtask image --profile release` is self-contained.
fn release_user_programs(profile_release: bool, value: Option<&str>) -> bool {
    match value {
        Some("1") => true,
        Some("0") => false,
        _ => profile_release,
    }
}

/// One prerequisite plan for a resolved profile.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PrerequisitePlan {
    /// Missing libc archive/crt files, as repo-relative paths.
    pub(crate) libc: Vec<String>,
    /// Whether brush is staged and its arch-correct binary is missing.
    pub(crate) brush: bool,
    /// Missing uutils staging names.
    pub(crate) uutils: Vec<String>,
}

/// The libc outputs every userland C/std build needs.
const LIBC_OUTPUTS: [&str; 4] = ["libc.a", "crt1.o", "crti.o", "crtn.o"];
const DYNAMIC_OUTPUTS: [&str; 2] = ["libc.so.1", "ld-elf.so.1"];

/// The dynamic loader and libc an initfs stages for the PIE userland.
///
/// Returns `(destination, source)` pairs. Empty when the profile is static or the arch has no
/// dynamic user mode yet, so an aarch64 shell image never picks up x86_64 loader files.
pub(crate) fn dynamic_stage_files(arch: Arch, dynamic: bool) -> Vec<(&'static str, String)> {
    if !dynamic || !build::dynamic_supported(arch) {
        return Vec::new();
    }
    vec![
        (
            "/usr/lib/libc.so.1",
            format!("build/{}/libc.so.1", arch.as_str()),
        ),
        (
            "/usr/libexec/ld-elf.so.1",
            format!("build/{}/ld-elf.so.1", arch.as_str()),
        ),
    ]
}

/// Whether the profile packs the dynamic loader pair into its initfs.
///
/// A profile can stage the pair explicitly without enabling the dynamic `/bin` userland: the
/// release profile keeps `/bin` static for early boot but stages the dynamic add-on pair
/// (`85-ssh.toml`) for the ssh/openrsync programs. The pair still has to be relinked from the
/// current sources after the release purge, so a staged loader is a dynamic-runtime profile.
pub(crate) fn stages_dynamic_runtime(profile: &Profile) -> bool {
    profile.initfs.dynamic
        || profile
            .initfs
            .files
            .iter()
            .any(|file| file.path == "/usr/libexec/ld-elf.so.1")
}

fn libc_outputs(arch: Arch, dynamic: bool) -> Vec<String> {
    let mut names: Vec<&str> = LIBC_OUTPUTS.to_vec();
    if dynamic {
        names.extend(DYNAMIC_OUTPUTS);
    }
    names
        .into_iter()
        .map(|name| format!("build/{}/{}", arch.as_str(), name))
        .collect()
}

fn libc_missing(arch: Arch, dynamic: bool, exists: impl Fn(&str) -> bool) -> Vec<String> {
    libc_outputs(arch, dynamic)
        .into_iter()
        .filter(|path| !exists(path))
        .collect()
}

/// True when the libc stamp's source hash matches the current libc tree.
///
/// `libc-pack --verify` uses the same stamp for the archive and sysroot hashes; the image
/// path only needs the source gate, because a matching source hash means the pack was made
/// from this tree.
pub(crate) fn libc_stamp_current(root: &Path, arch: Arch) -> bool {
    let stamp = root
        .join("build")
        .join(arch.as_str())
        .join(crate::libc_pack::STAMP_FILE);
    let Ok(text) = fs::read_to_string(stamp) else {
        return false;
    };
    let Some(sources) = crate::libc_pack::stamp_field(&text, "sources") else {
        return false;
    };
    let Ok(sources) = u64::from_str_radix(sources, 16) else {
        return false;
    };
    crate::libc_pack::source_hash(root).is_ok_and(|hash| hash == sources)
}

fn brush_path(arch: Arch) -> String {
    crate::brush::staged_for(arch)
}

fn is_brush_source(source: &str, arch: Arch) -> bool {
    source == "build/brush" || source == brush_path(arch)
}

fn brush_requested(profile: &Profile, arch: Arch) -> bool {
    profile
        .initfs
        .files
        .iter()
        .any(|file| is_brush_source(&file.src, arch))
}

fn brush_missing(profile: &Profile, arch: Arch, exists: impl Fn(&str) -> bool) -> bool {
    brush_requested(profile, arch) && !exists(&brush_path(arch))
}

fn uutils_requested(profile: &Profile, arch: Arch) -> bool {
    profile
        .initfs
        .files
        .iter()
        .any(|file| uutils_source_name(arch, &file.src).is_some())
}

/// Decide which clean-tree prerequisites the profile needs.
///
/// The libc pack is only a prerequisite when the profile stages a libc consumer (brush or
/// uutils); a base image with neither does not pay for it.
pub(crate) fn prerequisite_plan(
    profile: &Profile,
    arch: Arch,
    exists: impl Fn(&str) -> bool,
) -> PrerequisitePlan {
    let dynamic = stages_dynamic_runtime(profile) && build::dynamic_supported(arch);
    let needs_libc = brush_requested(profile, arch) || uutils_requested(profile, arch) || dynamic;
    PrerequisitePlan {
        libc: if needs_libc {
            libc_missing(arch, dynamic, &exists)
        } else {
            Vec::new()
        },
        brush: brush_missing(profile, arch, &exists),
        uutils: uutils_missing(profile, arch, &exists),
    }
}

/// Staged paths that a release image must not inherit from an older build.
///
/// `build/<arch>/brush`/`uutils` are copied into the image and the dynamic
/// `libc.so.1`/`ld-elf.so.1` pair is linked from the current sources, so those outputs are
/// discarded first: a release image must be reproducible from the current checkout.
///
/// The cargo target caches (`build/cargo/brush-*`, `build/cargo/uutils-*`) are deliberately
/// kept. Cargo fingerprints the feature set and RUSTFLAGS, and the staged tree is rebuilt from
/// the cache, so keeping the cache cannot pack a stale binary; it only avoids paying the full
/// cold compile of both slices on every release image (K548 image wall).
pub(crate) fn release_userspace_paths(root: &Path, arch: Arch) -> Vec<PathBuf> {
    vec![
        root.join(brush_path(arch)),
        root.join("build").join(arch.as_str()).join("uutils"),
        root.join("build").join(arch.as_str()).join("libc.so.1"),
        root.join("build").join(arch.as_str()).join("ld-elf.so.1"),
        crate::libc_link::loader_manifest_path(root, arch.as_str()),
    ]
}

fn purge_release_userspace(root: &Path, arch: Arch) -> Result<()> {
    for path in release_userspace_paths(root, arch) {
        // The private distribution worker verified libc and the loader before
        // staging. Refresh Cargo-managed programs through Cargo as usual.
        if crate::distribution::incremental::worker(root)
            && path != root.join(brush_path(arch))
            && !path.ends_with("uutils")
        {
            continue;
        }
        if path.is_dir() {
            fs::remove_dir_all(&path)
                .with_context(|| format!("cannot remove {}", path.display()))?;
        } else if path.exists() {
            fs::remove_file(&path).with_context(|| format!("cannot remove {}", path.display()))?;
        }
    }
    Ok(())
}

/// Ensure the libc pack, brush and uutils prerequisites exist before packing an initfs.
///
/// Each step runs at most once per call and only when its outputs are missing. libc is checked
/// first because brush and uutils link against its archive and crt objects. A release profile
/// discards the staged brush/uutils outputs and the dynamic loader first, then rebuilds them
/// from the cargo target cache; cargo's own fingerprint (features/RUSTFLAGS/sources) decides what
/// recompiles, so a stale binary cannot be packed but the cold compile is not paid every image.
pub(crate) fn ensure_prerequisites(root: &Path, arch: Arch, profile: &Profile) -> Result<()> {
    let release = release_user_programs(
        profile.initfs.release,
        std::env::var("RAVEN_USER_RELEASE").ok().as_deref(),
    );
    if release {
        purge_release_userspace(root, arch)?;
    }
    let plan = prerequisite_plan(profile, arch, |source| root.join(source).is_file());
    let dynamic = stages_dynamic_runtime(profile) && build::dynamic_supported(arch);
    let needs_libc = brush_requested(profile, arch) || uutils_requested(profile, arch) || dynamic;
    let manifest_stale = dynamic && !crate::libc_link::loader_manifest_matches(root, arch.as_str());
    let sources_stale = needs_libc && !libc_stamp_current(root, arch);
    let dso_stale = dynamic && !crate::libc_link::dso_stamp_current(root, arch.as_str());
    if !plan.libc.is_empty() || manifest_stale || sources_stale || dso_stale {
        ensure_libc(root, arch, dynamic)?;
    }
    if profile
        .initfs
        .files
        .iter()
        .any(|f| f.path == "/usr/libexec/pwm-audio")
    {
        build_pwm_audio(root, arch)?;
    }
    let transfer = profile
        .initfs
        .files
        .iter()
        .any(|f| f.path == "/usr/bin/openrsync");
    if std::env::var_os("RAVEN_WORLD_TARBALLS").is_some() || transfer {
        crate::addons::ensure_current(root, arch, profile)?;
        if transfer
            && (!crate::distribution::incremental::worker(root)
                || !root
                    .join("build/filetransfer")
                    .join(arch.as_str())
                    .join("openrsync")
                    .is_file())
        {
            crate::addons::openrsync(root, arch)?;
        }
    }
    if plan.brush {
        ensure_brush(root, arch, profile)?;
    }
    if profile
        .initfs
        .files
        .iter()
        .any(|file| file.src == "build/{arch}/rtop")
    {
        crate::addons::build_rtop(root, arch)?;
    }
    if profile
        .initfs
        .files
        .iter()
        .any(|file| file.src == "build/{arch}/raven")
    {
        crate::addons::build_setup_tui(root, arch, release)?;
    }
    if profile
        .initfs
        .files
        .iter()
        .any(|file| file.src.starts_with("build/{arch}/modules/"))
    {
        crate::addons::build_setup_modules(root, arch, release)?;
    }
    if !plan.uutils.is_empty() {
        ensure_uutils(root, arch, profile)?;
    }
    ensure_rump_host(root, arch, profile)?;
    crate::addons::ensure_tls_ca_bundle(root, profile)?;
    ensure_fixtures(root, arch, profile)?;
    crate::release_fixtures::build(root, arch, profile)?;
    if profile.initfs.dynamic
        && profile
            .initfs
            .files
            .iter()
            .any(|file| file.src.starts_with("build/fixtures/modern-admin/"))
    {
        build::build_dynamic_admin(root, arch)?;
    }
    Ok(())
}

/// Export the pinned BSP workspace with its original sibling layout. Cargo
/// resolves Raven dependencies against this build's checkout, not the host master.
fn stage_pwm_bsp(root: &Path, bsp: &Path, revision: &str) -> Result<PathBuf> {
    let parent = root.join("build/pwm-workspace");
    fs::create_dir_all(&parent)?;
    let archive = parent.join("bsp.tar");
    let status = std::process::Command::new("git")
        .current_dir(bsp)
        .args(["archive", "--format=tar", revision])
        .stdout(fs::File::create(&archive)?)
        .status()?;
    if !status.success() {
        bail!("missing pinned PWM BSP {revision} in {}", bsp.display());
    }
    let stage = parent.join("ravenbsd-rpi");
    if stage.try_exists()? {
        fs::remove_dir_all(&stage)?;
    }
    fs::create_dir(&stage)?;
    let status = std::process::Command::new("tar")
        .arg("-xf")
        .arg(&archive)
        .arg("-C")
        .arg(&stage)
        .status()?;
    fs::remove_file(archive)?;
    if !status.success() {
        bail!("cannot unpack PWM BSP {revision}");
    }
    let os = parent.join("ravenbsd");
    if !os.is_symlink() {
        std::os::unix::fs::symlink("../..", &os)?;
    }
    if os.canonicalize()? != root.canonicalize()? {
        bail!("PWM workspace points to a different OS checkout");
    }
    Ok(stage)
}

fn build_pwm_audio(root: &Path, arch: Arch) -> Result<()> {
    if arch != Arch::Aarch64 {
        bail!("PWM1 requires aarch64");
    }
    let bsp = std::env::var_os("RAVEN_RPI_BSP")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("../ravenbsd-rpi"));
    let target = build::target_for(Component::User, arch)?;
    let out = root.join("build/cargo/pi4-pwm");
    const REV: &str = "d743a6ded00c3825998f24128a9aa9b4e2a23a4e";
    let stage = stage_pwm_bsp(root, &bsp, REV)?;
    let status = std::process::Command::new("cargo")
        .current_dir(&stage)
        .args([
            "build",
            "--release",
            "-p",
            "pi4-pwm-audio",
            "--target",
            target,
            "--target-dir",
        ])
        .arg(&out)
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        // Recompile bare-metal libcore bitcode with the user PIE's relocation model.
        .env(
            "CARGO_PROFILE_RELEASE_LTO",
            build::release_lto_for(Component::User, arch),
        )
        .env("CARGO_PROFILE_RELEASE_STRIP", "symbols")
        .env(
            "RUSTFLAGS",
            build::rustflags_string(Component::User, arch, root, None, true),
        )
        .status();
    fs::remove_file(stage.with_file_name("ravenbsd"))?;
    let status = status.with_context(|| format!("build PWM1 driver in {}", bsp.display()))?;
    if !status.success() {
        bail!("Pi 4 PWM1 BSP build failed: {status}");
    }
    let binary = out.join(target).join("release/pi4-pwm-audio");
    build::verify_aarch64_pie(&binary)?;
    require_dynamic_application(arch, "/usr/libexec/pwm-audio", &fs::read(&binary)?)?;
    fs::copy(binary, root.join("build/aarch64/pwm-audio"))?;
    Ok(())
}

fn ensure_rump_host(root: &Path, arch: Arch, profile: &Profile) -> Result<()> {
    let want_genet = profile.initfs.files.iter().any(|file| {
        file.src
            .starts_with("build/rump-host-aarch64-genet-dynamic/")
    });
    let want_bwfm = profile.initfs.files.iter().any(|file| {
        file.src
            .starts_with("build/rump-host-aarch64-bwfm-dynamic/")
    });
    if !want_genet && !want_bwfm {
        return Ok(());
    }
    if arch != Arch::Aarch64 {
        bail!("the hosted Pi 4 rump profile requires aarch64");
    }
    ensure_libc(root, arch, true)?;
    for (enabled, driver) in [(want_genet, "genet"), (want_bwfm, "bwfm")] {
        if !enabled {
            continue;
        }
        let mut command = std::process::Command::new("sh");
        if crate::distribution::incremental::worker(root) {
            if root
                .join(format!(
                    "build/rump-host-aarch64-{driver}-dynamic/bin/rump-host"
                ))
                .is_file()
            {
                continue;
            }
            command.env(
                "RAVEN_RUMP_HOST_REV",
                crate::distribution::incremental::driver_revision(root, driver)?,
            );
        }
        let status = command
            .arg("addons/drivers/rump/build.sh")
            .env("RAVEN_QT_ARCH", arch.as_str())
            .env("RAVEN_RUMP_DRIVER", driver)
            .env("RAVEN_RUMP_DYNAMIC", "1")
            .current_dir(root)
            .status()
            .with_context(|| format!("cannot build hosted {driver}"))?;
        if !status.success() {
            bail!("hosted {driver} build failed ({status})");
        }
        if driver == "bwfm" {
            let bin = root.join("build/rump-host-aarch64-bwfm-dynamic/bin/rump-host");
            build::verify_aarch64_pie(&bin)?;
        }
    }
    Ok(())
}

/// Build the fixture files a profile stages from `build/fixtures/<name>/`.
///
/// The Pi 4 DTB is decoded by `tests/fixtures/pi4-release/build.sh`; a clean checkout has no
/// `build/` tree. Run each fixture's build script once when a staged file is missing, then let
/// the normal copy path verify the result.
fn ensure_fixtures(root: &Path, arch: Arch, profile: &Profile) -> Result<()> {
    let missing = missing_fixtures(profile, |source| root.join(source).is_file());
    for name in missing {
        let script = root.join("tests/fixtures").join(&name).join("build.sh");
        if !script.is_file() {
            bail!(
                "profile stages build/fixtures/{name}/ but {} is missing",
                script.display()
            );
        }
        println!("==> fixtures: building {name} ({})", script.display());
        let status = std::process::Command::new("sh")
            .arg(&script)
            .env("RAVEN_QT_ARCH", arch.as_str())
            .current_dir(root)
            .status()
            .with_context(|| format!("cannot run {}", script.display()))?;
        if !status.success() {
            bail!("fixture build {} failed ({status})", script.display());
        }
    }
    Ok(())
}

/// Fixture directory names whose staged files are missing, in profile order.
fn missing_fixtures<F>(profile: &Profile, exists: F) -> Vec<String>
where
    F: Fn(&str) -> bool,
{
    let mut missing = Vec::new();
    for file in &profile.initfs.files {
        let Some(rest) = file.src.strip_prefix("build/fixtures/") else {
            continue;
        };
        let Some(name) = rest.split('/').next() else {
            continue;
        };
        if name.is_empty() || exists(&file.src) || missing.iter().any(|entry| entry == name) {
            continue;
        }
        missing.push(name.to_string());
    }
    missing
}

/// Run the libc pack when the arch archive or a crt object is missing, or relink the dynamic
/// loader when its manifest is missing or does not describe the file on disk.
pub(crate) fn ensure_libc(root: &Path, arch: Arch, dynamic: bool) -> Result<()> {
    let manifest_stale = dynamic && !crate::libc_link::loader_manifest_matches(root, arch.as_str());
    let sources_stale = !libc_stamp_current(root, arch);
    let dso_stale = dynamic && !crate::libc_link::dso_stamp_current(root, arch.as_str());
    let missing = libc_missing(arch, dynamic, |source| root.join(source).is_file());
    if missing.is_empty() && !manifest_stale && !sources_stale && !dso_stale {
        return Ok(());
    }
    if missing.is_empty() {
        if sources_stale {
            println!(
                "==> libc {}: packing changed sources (the sysroot stamp is stale)",
                arch.as_str()
            );
            let code =
                crate::libc_pack::run(root, &["--arch".to_string(), arch.as_str().to_string()])?;
            if code != 0 {
                bail!("libc-pack failed with exit code {code}");
            }
        } else {
            println!(
                "==> libc {}: relinking the dynamic loader (missing or stale manifest)",
                arch.as_str()
            );
        }
    } else {
        println!(
            "==> libc {}: packing missing prerequisites ({})",
            arch.as_str(),
            missing.join(", ")
        );
        let code = crate::libc_pack::run(root, &["--arch".to_string(), arch.as_str().to_string()])?;
        if code != 0 {
            bail!("libc-pack failed with exit code {code}");
        }
    }
    let dynamic_missing = missing
        .iter()
        .any(|source| DYNAMIC_OUTPUTS.iter().any(|name| source.ends_with(name)));
    if dynamic && (dynamic_missing || manifest_stale || sources_stale || dso_stale) {
        let code = crate::libc_link::run(root, &["--arch".to_string(), arch.as_str().to_string()])?;
        if code != 0 {
            bail!("libc-link failed with exit code {code}");
        }
    }
    let missing = libc_missing(arch, dynamic, |source| root.join(source).is_file());
    if !missing.is_empty() {
        bail!("libc-pack did not produce: {}", missing.join(", "));
    }
    if dynamic {
        verify_loader(root, arch)?;
    }
    Ok(())
}

/// Assert the loader on disk satisfies the K7 contract and its manifest.
fn verify_loader(root: &Path, arch: Arch) -> Result<()> {
    let loader = root.join("build").join(arch.as_str()).join("ld-elf.so.1");
    if let Err(error) = crate::libc_link::check_elf(&loader, "loader") {
        bail!("loader contract: {error}");
    }
    if !crate::libc_link::loader_manifest_matches(root, arch.as_str()) {
        bail!(
            "loader manifest is missing or does not match {}",
            loader.display()
        );
    }
    Ok(())
}

/// Assert the packed initfs carries the freshly built loader and its manifest contract.
///
/// The image builder calls this before writing the image, so a stale `build/<arch>/ld-elf.so.1`
/// can neither be silently packed nor leave an image behind. `dynamic` profiles without a
/// supported dynamic target are skipped.
pub(crate) fn verify_dynamic_payload(
    image: &[u8],
    root: &Path,
    arch: Arch,
    dynamic: bool,
) -> Result<()> {
    if !dynamic || !build::dynamic_supported(arch) {
        return Ok(());
    }
    let initfs = raven_initfs::Initfs::parse(image)
        .map_err(|error| anyhow!("cannot parse the packed initfs: {error:?}"))?;
    let loader = root.join("build").join(arch.as_str()).join("ld-elf.so.1");
    let loader_bytes = fs::read(&loader)
        .with_context(|| format!("cannot read the dynamic loader {}", loader.display()))?;
    let entry = initfs
        .get("/usr/libexec/ld-elf.so.1")
        .ok_or_else(|| anyhow!("initfs does not contain /usr/libexec/ld-elf.so.1"))?;
    if entry.data != loader_bytes.as_slice() {
        bail!(
            "the packed loader does not match the freshly built {}",
            loader.display()
        );
    }
    let manifest = crate::libc_link::read_loader_manifest(root, arch.as_str())
        .ok_or_else(|| anyhow!("loader manifest missing for {}", loader.display()))?;
    let expected_base = format!("0x{:x}", crate::libc_link::LOADER_IMAGE_BASE);
    if manifest.image_base != expected_base {
        bail!(
            "loader manifest image_base is {}, expected {expected_base}",
            manifest.image_base
        );
    }
    if manifest.interpreter != crate::libc_link::LOADER_INTERPRETER {
        bail!(
            "loader manifest interpreter is {}, expected {}",
            manifest.interpreter,
            crate::libc_link::LOADER_INTERPRETER
        );
    }
    if manifest.crc32 != format!("{:08x}", raven_initfs::crc32(&loader_bytes)) {
        bail!("loader manifest crc32 does not match {}", loader.display());
    }
    Ok(())
}

/// Build brush for the resolved arch when a profile stages it and the staged binary is missing.
pub(crate) fn ensure_brush(root: &Path, arch: Arch, profile: &Profile) -> Result<()> {
    if !brush_missing(profile, arch, |source| root.join(source).is_file()) {
        return Ok(());
    }
    let path = brush_path(arch);
    println!(
        "==> brush {}: building missing staging binary ({path})",
        arch.as_str()
    );
    let code = crate::brush::build_for_arch(root, arch)?;
    if code != 0 {
        bail!("brush build failed with exit code {code}");
    }
    if brush_missing(profile, arch, |source| root.join(source).is_file()) {
        bail!("brush build did not produce {path}");
    }
    Ok(())
}

/// The ELF machine the target expects for a staged executable.
fn expected_machine(arch: Arch) -> Machine {
    match arch {
        Arch::X86_64 => Machine::X86_64,
        Arch::Aarch64 => Machine::Aarch64,
        Arch::Riscv64 => Machine::Riscv64,
    }
}

/// Mirror of `raven-abi`'s user mapping end; only the ELF header is inspected here.
const USER_END: u64 = 0x0000_7FFF_FFFF_F000;

/// Reject a staged executable whose ELF machine does not match the image architecture.
///
/// The target loader refuses a foreign-arch ELF at spawn (`bad ELF: BadMachine`). Staging must
/// fail at build time instead of embedding a binary the image cannot run. Non-ELF files
/// (configuration, firmware, device trees) are passed through unchanged.
pub(crate) fn verify_staged_elf(arch: Arch, source: &Path, data: &[u8]) -> Result<()> {
    if data.len() < 4 || !data.starts_with(b"\x7fELF") {
        return Ok(());
    }
    match Elf::parse(data, expected_machine(arch), 0..USER_END) {
        Err(raven_elf::ElfError::BadMachine) => bail!(
            "staged ELF {} is not a {} executable: the target loader rejects a foreign e_machine (bad ELF: BadMachine)",
            source.display(),
            arch.as_str()
        ),
        _ => Ok(()),
    }
}

/// Resolve a profile source; `{arch}` expands to the target and the legacy mutable
/// `build/brush` maps to the arch-correct path.
pub(crate) fn source_path(root: &Path, arch: Arch, source: &str) -> PathBuf {
    if source == "build/brush" {
        root.join(brush_path(arch))
    } else {
        root.join(source.replace("{arch}", arch.as_str()))
    }
}

/// Build the uutils slice once when the resolved profile stages a missing uutils binary.
///
/// The profile's `generated = true` entries are not validated by `Profile::load`, so
/// `make image`/`cargo xtask image` can reach the file copy with a clean `build/<arch>/uutils`.
/// The slice build is the same one `cargo xtask build uutils` runs; it is skipped when every
/// referenced staging file already exists so normal image builds stay fast.
pub(crate) fn ensure_uutils(root: &Path, arch: Arch, profile: &Profile) -> Result<()> {
    let exists = |source: &str| source_path(root, arch, source).is_file();
    let missing = uutils_missing(profile, arch, exists);
    if missing.is_empty() {
        return Ok(());
    }
    println!(
        "==> uutils {}: building missing staging slice ({})",
        arch.as_str(),
        missing.join(", ")
    );
    let code = uutils::run(root, &["--arch".to_string(), arch.as_str().to_string()])?;
    if code != 0 {
        bail!("uutils staging build failed with exit code {code}");
    }
    let exists = |source: &str| source_path(root, arch, source).is_file();
    let missing = uutils_missing(profile, arch, exists);
    if !missing.is_empty() {
        bail!(
            "uutils build did not produce the staged files: {}",
            missing.join(", ")
        );
    }
    Ok(())
}

/// The uutils name in a profile source such as `build/x86_64/uutils/ls`.
fn uutils_source_name(arch: Arch, source: &str) -> Option<&str> {
    let concrete = format!("build/{}/uutils/", arch.as_str());
    let name = source
        .strip_prefix(&concrete)
        .or_else(|| source.strip_prefix("build/{arch}/uutils/"))?;
    if name.is_empty() || name.contains('/') {
        None
    } else {
        Some(name)
    }
}

/// Names whose staged file is missing, deduplicated in profile order.
fn uutils_missing(profile: &Profile, arch: Arch, exists: impl Fn(&str) -> bool) -> Vec<String> {
    let mut missing = Vec::new();
    for file in &profile.initfs.files {
        let Some(name) = uutils_source_name(arch, &file.src) else {
            continue;
        };
        if exists(&file.src) || missing.iter().any(|seen| seen == name) {
            continue;
        }
        missing.push(name.to_string());
    }
    missing
}

#[cfg(test)]
#[path = "initfs_ut.rs"]
mod tests;
