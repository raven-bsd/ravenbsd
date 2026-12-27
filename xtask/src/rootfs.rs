// SPDX-License-Identifier: BSD-2-Clause AND BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// Journal sizing ported from NetBSD sys/ufs/ffs/ffs_wapbl.c wapbl_log_position
// and sys/ufs/ufs/ufs_wapbl.h, revision 36eddebcc36cb0775aa2962005b9c05419a6ff01.
//
// Copyright (c) 2008, 2009 The NetBSD Foundation, Inc.
// All rights reserved.
//
// This code is derived from software contributed to The NetBSD Foundation
// by Wasabi Systems, Inc.
//
// Redistribution and use in source and binary forms, with or without
// modification, are permitted provided that the following conditions
// are met:
// 1. Redistributions of source code must retain the above copyright
//    notice, this list of conditions and the following disclaimer.
// 2. Redistributions in binary form must reproduce the above copyright
//    notice, this list of conditions and the following disclaimer in the
//    documentation and/or other materials provided with the distribution.
//
// THIS SOFTWARE IS PROVIDED BY THE NETBSD FOUNDATION, INC. AND CONTRIBUTORS
// ``AS IS'' AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED
// TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR
// PURPOSE ARE DISCLAIMED.  IN NO EVENT SHALL THE FOUNDATION OR CONTRIBUTORS
// BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR
// CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF
// SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
// INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN
// CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE)
// ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE
// POSSIBILITY OF SUCH DAMAGE.

//! Build the UFS root filesystem used by the `hw` image.
//!
//! A rootfs profile is a TOML file `rootfs/<profile>.toml`. Its `[[program]]` entries name
//! workspace packages and their `/sbin` or `/bin` install path; `[[file]]` entries copy repository
//! files. `cargo xtask image --profile hw` stages that tree, formats a UFS2 image and wraps it in the
//! one-partition GPT disk `blockd` expects. Until the virtio-blk driver lands, the disk is embedded
//! in the initfs as `/etc/blockd.img` and served by the RAM block device.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::fs::{FileTypeExt, PermissionsExt, symlink};
use std::path::{Component as PathComponent, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use raven_elf::{Elf as RavenElf, Machine};
use serde::Deserialize;
use ufs_inject::SetAttrOptions;
use ufs_mkfs::{MkfsOptions, format_journaled_image};

use crate::build::{self, Arch, Component};
use crate::gpt::{GptLayout, Partition, SECTOR_SIZE};
use crate::profiles::Profile;
use crate::repo::Workspace;

/// FreeBSD UFS type GUID `516E7CB6-6ECF-11D6-8FF8-00022D09712B`.
pub(crate) const TYPE_FREEBSD_UFS: [u8; 16] = [
    0xb6, 0x7c, 0x6e, 0x51, 0xcf, 0x6e, 0xd6, 0x11, 0x8f, 0xf8, 0x00, 0x02, 0x2d, 0x09, 0x71, 0x2b,
];
const FIRST_USABLE_LBA: u64 = 34;
const BACKUP_SECTORS: u64 = 33;

// NetBSD UFS_WAPBL_JOURNAL_SCALE / MIN_JOURNAL_SIZE / MAX_JOURNAL_SIZE.
const ROOT_JOURNAL_SCALE: u64 = 1024;
const MIN_ROOT_JOURNAL: u64 = 1024 * 1024;
const MAX_ROOT_JOURNAL: u64 = 64 * 1024 * 1024;
const ROOT_BLOCK_SIZE: u64 = 4096;
const MIN_ROOT_FILESYSTEM: u64 = 1024 * 1024;

/// Reserve a donor-sized log inside the total output partition, not in addition
/// to it. Using the partition size (before reservation) conservatively sizes the
/// log, then rounds up to filesystem blocks so the remaining FS stays aligned.
/// No supported writable release root silently falls back to journal=none.
fn root_journal_size(size: u64) -> Result<u64> {
    ensure!(
        size.is_multiple_of(ROOT_BLOCK_SIZE),
        "rootfs size is not block-aligned"
    );
    let desired = (size / ROOT_JOURNAL_SCALE).clamp(MIN_ROOT_JOURNAL, MAX_ROOT_JOURNAL);
    let journal = desired.div_ceil(ROOT_BLOCK_SIZE) * ROOT_BLOCK_SIZE;
    ensure!(
        size.saturating_sub(journal) >= MIN_ROOT_FILESYSTEM,
        "rootfs needs at least 1 MiB of filesystem space plus its required WAPBL journal"
    );
    Ok(journal)
}

/// One rootfs program: a workspace package and its absolute target path.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RootProgram {
    pub(crate) package: String,
    pub(crate) path: String,
}

/// One repository file copied into the rootfs staging tree.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RootFile {
    pub(crate) src: String,
    pub(crate) path: String,
    #[serde(default = "default_mode")]
    pub(crate) mode: u32,
    /// Installed owner uid.
    #[serde(default)]
    pub(crate) uid: u32,
    /// Installed owner gid.
    #[serde(default)]
    pub(crate) gid: u32,
    /// The source is a generated build artifact under `build/`.
    #[serde(default)]
    pub(crate) generated: bool,
}

/// One explicit directory metadata entry in the rootfs.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RootDirectory {
    pub(crate) path: String,
    #[serde(default = "default_dir_mode")]
    pub(crate) mode: u32,
    #[serde(default)]
    pub(crate) uid: u32,
    #[serde(default)]
    pub(crate) gid: u32,
}

/// One repository directory staged recursively into the rootfs.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RootTree {
    pub(crate) src: String,
    pub(crate) path: String,
    /// The source is a generated build artifact tree under `build/`.
    #[serde(default)]
    pub(crate) generated: bool,
}

const fn default_mode() -> u32 {
    0o644
}

const fn default_dir_mode() -> u32 {
    0o755
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RootSpec {
    pub(crate) size: u64,
    #[serde(default)]
    pub(crate) programs: Vec<RootProgram>,
    #[serde(default)]
    pub(crate) files: Vec<RootFile>,
    #[serde(default)]
    pub(crate) directories: Vec<RootDirectory>,
    #[serde(default)]
    pub(crate) trees: Vec<RootTree>,
}

/// Create a deterministic UFS2 root image from a staging directory.
pub fn build_ufs_root(staging_dir: &Path, size: u64, out: &Path) -> Result<()> {
    build_ufs_root_with_metadata(
        staging_dir,
        size,
        out,
        &BTreeMap::new(),
        crate::image::source_date_epoch().unwrap_or(0),
    )
}

fn build_ufs_root_with_metadata(
    staging_dir: &Path,
    size: u64,
    out: &Path,
    metadata: &BTreeMap<String, SetAttrOptions>,
    timestamp: i64,
) -> Result<()> {
    let journal_size = root_journal_size(size)?;
    let options = MkfsOptions {
        size,
        version: 2,
        block_size: 4096,
        fragment_size: 512,
        bytes_per_inode: 4096,
        minfree: 5,
        label: "ravenbsd-root",
        timestamp,
    };
    // The staging tree is created under the caller's umask (the demo launcher uses 077).
    // Directories without an explicit rootfs spec entry must still be traversable by ordinary
    // users in the image, so normalize them to 0755 instead of leaking a host-local 0700 mode.
    normalize_staging_directories(staging_dir, metadata)?;
    format_journaled_image(out, &options, Some(staging_dir), journal_size)
        .map_err(|error| anyhow::anyhow!("build UFS root {}: {error}", out.display()))?;
    if !metadata.is_empty() {
        let changes: Vec<(String, SetAttrOptions)> = metadata
            .iter()
            .map(|(path, options)| (path.clone(), *options))
            .collect();
        let image = ufs_inject::Image::new(out.to_path_buf(), 0, 0);
        ufs_inject::setattr_many(&image, &changes).map_err(anyhow::Error::msg)?;
    }
    Ok(())
}

/// Wrap a raw UFS image in a deterministic one-partition GPT disk.
///
/// The layout matches the K54 RAM-block fixture: payload at LBA 34, a backup entry array and
/// header at the end, and the FreeBSD UFS partition type GUID.
pub fn build_root_disk(ufs_image: &Path, out: &Path) -> Result<()> {
    let payload =
        fs::read(ufs_image).with_context(|| format!("cannot read {}", ufs_image.display()))?;
    ensure!(
        !payload.is_empty() && payload.len().is_multiple_of(SECTOR_SIZE as usize),
        "{} is not a whole number of 512-byte sectors",
        ufs_image.display()
    );
    let payload_sectors = payload.len() as u64 / SECTOR_SIZE;
    let total = FIRST_USABLE_LBA + payload_sectors + BACKUP_SECTORS;
    let layout = GptLayout::new(
        total,
        vec![Partition::new(
            TYPE_FREEBSD_UFS,
            0,
            FIRST_USABLE_LBA,
            FIRST_USABLE_LBA + payload_sectors - 1,
            "ufs-root",
        )],
    )?;
    let bytes = total
        .checked_mul(SECTOR_SIZE)
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| anyhow::anyhow!("root disk is too large"))?;
    let mut disk = vec![0u8; bytes];
    write_at(&mut disk, 0, &layout.protective_mbr())?;
    write_at(&mut disk, SECTOR_SIZE, &layout.primary_header())?;
    write_at(&mut disk, 2 * SECTOR_SIZE, &layout.entry_array())?;
    let backup_entries = total - 1 - 32;
    write_at(
        &mut disk,
        backup_entries * SECTOR_SIZE,
        &layout.entry_array(),
    )?;
    write_at(
        &mut disk,
        (total - 1) * SECTOR_SIZE,
        &layout.backup_header(),
    )?;
    write_at(&mut disk, FIRST_USABLE_LBA * SECTOR_SIZE, &payload)?;
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    fs::write(out, disk).with_context(|| format!("cannot write {}", out.display()))?;
    Ok(())
}

/// Insert one file into an existing initfs image.
pub fn inject_initfs_file(image: &[u8], path: &str, data: &[u8], mode: u32) -> Result<Vec<u8>> {
    let parsed = raven_initfs::Initfs::parse(image)
        .map_err(|error| anyhow::anyhow!("cannot parse initfs: {error:?}"))?;
    ensure!(parsed.get(path).is_none(), "initfs already contains {path}");
    let mut builder = raven_initfs::InitfsBuilder::new();
    for entry in parsed.entries() {
        builder.add_file_bytes(entry.path, entry.data, entry.mode)?;
    }
    builder.add_file(path, data, mode)?;
    Ok(builder.build())
}

/// Stage a rootfs spec without building workspace packages.
///
/// This is the files-only part used by `build_for_profile` after the programs have been built and
/// is public so the host test can prove that removing a manifest removes it from the staged tree.
pub fn stage_rootfs_spec(source_root: &Path, spec_path: &Path, staging: &Path) -> Result<()> {
    let spec = load_spec(spec_path)?;
    if !spec.programs.is_empty() {
        bail!(
            "{}: program entries need the full rootfs build path",
            spec_path.display()
        );
    }
    if !spec.trees.is_empty() {
        bail!(
            "{}: tree entries need the full rootfs build path",
            spec_path.display()
        );
    }
    reset_directory(staging)?;
    stage_files(source_root, &spec.files, staging)?;
    stage_directories(spec_path, &spec.directories, staging)?;
    Ok(())
}

/// Resolve a rootfs spec: `rootfs/<profile>.toml`, or the profile-adjacent
/// `profiles/<profile>/rootfs.toml` used by the Pi 4 SD image.
pub(crate) fn spec_path(root: &Path, profile: &str) -> Option<PathBuf> {
    let conventional = root.join("rootfs").join(format!("{profile}.toml"));
    if conventional.is_file() {
        return Some(conventional);
    }
    let profile_adjacent = root.join("profiles").join(profile).join("rootfs.toml");
    profile_adjacent.is_file().then_some(profile_adjacent)
}

/// True when a rootfs spec exists for `profile`.
pub fn profile_exists(root: &Path, profile: &str) -> bool {
    spec_path(root, profile).is_some()
}

/// Validate the profile-only payload shape supported by incremental prepared-pair updates.
pub(crate) fn incremental_root_size(root: &Path, profile: &str) -> Result<u64> {
    let path = spec_path(root, profile).context("profile has no persistent root spec")?;
    let spec = load_spec(&path)?;
    ensure!(
        spec.programs.is_empty() && spec.trees.is_empty(),
        "root spec program/tree overlays require a full build"
    );
    Ok(spec.size)
}

/// Build the root image for `profile` when `rootfs/<profile>.toml` exists.
pub fn build_for_profile(
    root: &Path,
    arch: Arch,
    profile: &str,
    release: bool,
) -> Result<Option<PathBuf>> {
    let Some(spec_path) = spec_path(root, profile) else {
        return Ok(None);
    };
    let spec = load_spec(&spec_path)?;
    ensure!(
        spec.size >= 1024 * 1024 && spec.size.is_multiple_of(4096),
        "{}: rootfs size must be a 4 KiB multiple of at least 1 MiB",
        spec_path.display()
    );
    let mut seen = BTreeSet::new();
    for program in &spec.programs {
        if !seen.insert(program.path.clone()) {
            bail!(
                "{}: duplicate rootfs path `{}`",
                spec_path.display(),
                program.path
            );
        }
    }
    for file in &spec.files {
        if !seen.insert(file.path.clone()) {
            bail!(
                "{}: duplicate rootfs path `{}`",
                spec_path.display(),
                file.path
            );
        }
    }
    validate_directories(&spec_path, &seen, &spec.directories)?;
    validate_tree_paths(&spec_path, &seen, &spec.trees)?;
    let root_profile = Profile::load_relaxed(root, profile)?;
    crate::addons::ensure_tls_ca_bundle(root, &root_profile)?;
    let workspace = Workspace::load(root)?;
    let packages: Vec<String> = spec
        .programs
        .iter()
        .map(|program| program.package.clone())
        .collect();
    if !packages.is_empty() {
        let code = build::run(&workspace, Component::User, arch, release, &packages, false)?;
        if code != 0 {
            bail!("rootfs user program build failed with exit code {code}");
        }
    }

    let staging = root
        .join("build")
        .join(arch.as_str())
        .join("rootfs-staging");
    reset_directory(&staging)?;
    for program in &spec.programs {
        let source = build::artifact_path(root, arch, Component::User, &program.package);
        let destination = staging_path(spec_path.as_path(), &program.path, &staging)?;
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        fs::copy(&source, &destination).with_context(|| {
            format!(
                "cannot copy rootfs program {} -> {}",
                source.display(),
                destination.display()
            )
        })?;
        set_mode(&destination, 0o755)?;
    }
    let mut metadata = stage_files(root, &spec.files, &staging)?;
    metadata.extend(stage_directories(&spec_path, &spec.directories, &staging)?);
    stage_trees(root, arch, &spec_path, &spec.trees, &staging)?;

    let ufs = root.join("build").join(arch.as_str()).join("rootfs.ufs");
    build_ufs_root_with_metadata(
        &staging,
        spec.size,
        &ufs,
        &metadata,
        crate::image::source_date_epoch().unwrap_or(0),
    )?;
    let disk = root.join("build").join(arch.as_str()).join("blockd.img");
    build_root_disk(&ufs, &disk)?;
    Ok(Some(disk))
}

const RADIO_SOURCE: &str = raven_pi4::firmware::SOURCE_DIRECTORY;
const RADIO_PATH: &str = raven_pi4::firmware::UFS_DIRECTORY;

pub(crate) const RADIO_PROFILE: &str = "rpi4-0.1-release";

// The radio release shares its base spec with pi4-rootfs. Extend only the opt-in
// persistent root, keeping these files out of the FAT, kernel and initfs.
fn sd_root_spec(path: &Path, arch: Arch, profile: &str) -> Result<RootSpec> {
    let mut spec = load_spec(path)?;
    if profile == RADIO_PROFILE {
        ensure!(arch == Arch::Aarch64, "{profile} requires aarch64");
        spec.trees.push(RootTree {
            src: RADIO_SOURCE.into(),
            path: RADIO_PATH.into(),
            generated: false,
        });
    }
    Ok(spec)
}

// Pin the entire list, including licence and provenance. Recompute it from
// the actual tree in scan_tree's sorted order; never use manifest text as
// a filesystem path. A changed binary plus a regenerated list must fail.
fn verify_radio_firmware(dir: &Path) -> Result<()> {
    let entries = scan_tree(dir)?;
    let mut files = Vec::new();
    for entry in &entries {
        let name = entry
            .relative
            .to_str()
            .context("non-UTF8 Cypress package path")?;
        match entry.kind {
            TreeEntryKind::Directory if matches!(name, "wifi" | "bluetooth") => continue,
            TreeEntryKind::File { mode } if mode & 0o7111 == 0 => (),
            _ => bail!("invalid Cypress package entry: {name}"),
        }
        if name != "SHA256SUMS" {
            files.push(name);
        }
    }
    let list = fs::read(dir.join("SHA256SUMS")).context("missing Cypress firmware checksums")?;
    let package = raven_pi4::firmware::Package::verify(&list)
        .context("unapproved Cypress firmware manifest")?;
    ensure!(
        package.verify_files(files, |name| fs::read(dir.join(name)))?,
        "Cypress firmware package differs from SHA256SUMS"
    );
    Ok(())
}

/// Build the raw UFS image for the Pi 4 SD root from the resolved profile's initfs
/// userland plus the profile-adjacent rootfs spec.
///
/// The profile is the single source of truth for the programs, services and `/etc` files;
/// the spec only fixes the UFS size and adds root-only files such as `/root/.keep`.
pub(crate) fn build_sd_root(
    root: &Path,
    arch: Arch,
    profile_name: &str,
    release: bool,
) -> Result<PathBuf> {
    let Some(spec_path) = spec_path(root, profile_name) else {
        bail!("no rootfs spec for profile `{profile_name}`");
    };
    let spec = sd_root_spec(&spec_path, arch, profile_name)?;
    ensure!(
        spec.size >= 1024 * 1024 && spec.size.is_multiple_of(4096),
        "{}: rootfs size must be a 4 KiB multiple of at least 1 MiB",
        spec_path.display()
    );
    let profile = Profile::load(root, profile_name)?;
    // The distribution worker prepares the whole payload before packing its initfs.
    if !crate::distribution::incremental::worker(root) {
        let workspace = Workspace::load(root)?;
        crate::initfs::build_profile_programs(&workspace, arch, &profile, release)?;
        crate::addons::ensure_tls_ca_bundle(root, &profile)?;
    }

    let mut seen = BTreeSet::new();
    for program in &profile.initfs.programs {
        if !seen.insert(program.path.clone()) {
            bail!(
                "{}: duplicate rootfs path `{}`",
                spec_path.display(),
                program.path
            );
        }
    }
    for file in &profile.initfs.files {
        if !seen.insert(file.path.clone()) {
            bail!(
                "{}: duplicate rootfs path `{}`",
                spec_path.display(),
                file.path
            );
        }
    }
    let mut spec_seen = BTreeSet::new();
    for file in &spec.files {
        if !spec_seen.insert(file.path.clone()) {
            bail!(
                "{}: duplicate rootfs path `{}`",
                spec_path.display(),
                file.path
            );
        }
        // A spec file may overlay a profile file (for example the post-pivot
        // /etc/mounts); it is staged after the profile below.
    }
    let mut tree_paths = seen.clone();
    tree_paths.extend(spec_seen.iter().cloned());
    validate_directories(&spec_path, &tree_paths, &spec.directories)?;
    validate_tree_paths(&spec_path, &tree_paths, &spec.trees)?;

    let staging = root
        .join("build")
        .join(arch.as_str())
        .join("rootfs-staging");
    reset_directory(&staging)?;
    for program in &profile.initfs.programs {
        let source = build::artifact_path(root, arch, Component::User, &program.package);
        let destination = staging_path(&spec_path, &program.path, &staging)?;
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        fs::copy(&source, &destination).with_context(|| {
            format!(
                "cannot copy rootfs program {} -> {}",
                source.display(),
                destination.display()
            )
        })?;
        set_mode(&destination, program.mode)?;
    }
    let mut metadata = BTreeMap::new();
    for file in &profile.initfs.files {
        stage_root_file(
            root,
            arch,
            &staging,
            &spec_path,
            &file.src,
            &file.path,
            file.mode,
            file.generated,
        )?;
        if let Some((path, options)) = file_metadata(&file.path, file.mode, file.uid, file.gid) {
            metadata.insert(path, options);
        }
    }
    for file in &spec.files {
        stage_root_file(
            root,
            arch,
            &staging,
            &spec_path,
            &file.src,
            &file.path,
            file.mode,
            file.generated,
        )?;
        if let Some((path, options)) = file_metadata(&file.path, file.mode, file.uid, file.gid) {
            metadata.insert(path, options);
        }
    }
    metadata.extend(stage_directories(&spec_path, &spec.directories, &staging)?);
    stage_trees(root, arch, &spec_path, &spec.trees, &staging)?;

    // Populate the runtime before mkfs so it uses the same deterministic epoch
    // as all other files and cannot inherit an injected host mtime.
    if profile.initfs.dynamic && build::dynamic_supported(arch) {
        for (destination, source) in crate::initfs::dynamic_stage_files(arch, true) {
            stage_root_file(
                root,
                arch,
                &staging,
                &spec_path,
                &source,
                destination,
                0o755,
                true,
            )?;
        }
    }

    if let Some(directory) = std::env::var_os("RAVEN_DTRACE_CLI_DIR") {
        stage_dtrace_cli(root, arch, &staging, &spec_path, Path::new(&directory))?;
    }

    if profile.initfs.dynamic {
        for entry in scan_tree(&staging)? {
            if matches!(entry.kind, TreeEntryKind::File { .. }) {
                let path = format!("/{}", entry.relative.display());
                let data = fs::read(staging.join(&entry.relative))?;
                crate::initfs::require_dynamic_application(arch, &path, &data)?;
            }
        }
    }
    let ufs = root.join("build").join(arch.as_str()).join("rootfs.ufs");
    let timestamp =
        i64::try_from(crate::initfs::image_epoch(root)).context("invalid image epoch")?;
    build_ufs_root_with_metadata(&staging, spec.size, &ufs, &metadata, timestamp)?;
    Ok(ufs)
}

fn stage_dtrace_cli(
    root: &Path,
    arch: Arch,
    staging: &Path,
    spec: &Path,
    directory: &Path,
) -> Result<()> {
    ensure!(
        std::env::var_os("RAVEN_BOOT_MODULE_POLICY").is_some(),
        "RAVEN_DTRACE_CLI_DIR requires RAVEN_BOOT_MODULE_POLICY"
    );
    for (source, destination, mode) in [
        (directory.join("dtrace"), "/usr/bin/dtrace-c", 0o755),
        (
            directory.join("d/errno.d"),
            "/usr/lib/dtrace/errno.d",
            0o644,
        ),
        (
            directory.join("d/signal.d"),
            "/usr/lib/dtrace/signal.d",
            0o644,
        ),
        (
            root.join("NOTICE"),
            "/usr/share/licenses/dtrace/NOTICE",
            0o644,
        ),
        (
            root.join("PROVENANCE.toml"),
            "/usr/share/licenses/dtrace/PROVENANCE.toml",
            0o644,
        ),
        (
            root.join("addons/dtrace/freebsd/cddl/contrib/opensolaris/OPENSOLARIS.LICENSE"),
            "/usr/share/licenses/dtrace/OPENSOLARIS.LICENSE",
            0o644,
        ),
    ] {
        let destination_path = staging_path(spec, destination, staging)?;
        ensure!(
            !destination_path.exists(),
            "DTrace would replace the existing {destination}"
        );
        stage_root_file(
            root,
            arch,
            staging,
            spec,
            &source.to_string_lossy(),
            destination,
            mode,
            false,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn stage_root_file(
    source_root: &Path,
    arch: Arch,
    staging: &Path,
    spec_path: &Path,
    src: &str,
    path: &str,
    mode: u32,
    generated: bool,
) -> Result<()> {
    let source = crate::initfs::source_path(source_root, arch, src);
    if !source.is_file() && !generated {
        bail!("rootfs source `{src}` does not exist");
    }
    let destination = staging_path(spec_path, path, staging)?;
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    fs::copy(&source, &destination).with_context(|| {
        format!(
            "cannot copy rootfs file {} -> {}",
            src,
            destination.display()
        )
    })?;
    set_mode(&destination, mode)
}

/// One entry discovered while walking a source tree.
struct TreeEntry {
    relative: PathBuf,
    kind: TreeEntryKind,
}

enum TreeEntryKind {
    Directory,
    File { mode: u32 },
    Symlink { target: PathBuf },
}

/// Mirrors the user address end used by the loader and brush gates.
const USER_ADDRESS_END: u64 = 0x0000_7FFF_FFFF_F000;

fn machine_for(arch: Arch) -> Machine {
    match arch {
        Arch::X86_64 => Machine::X86_64,
        Arch::Aarch64 => Machine::Aarch64,
        Arch::Riscv64 => Machine::Riscv64,
    }
}

/// Validate the repository-relative source rule shared by `[[files]]` and `[[trees]]`.
fn repo_relative_source(src: &str) -> Result<&Path> {
    let source = Path::new(src);
    if src.is_empty()
        || source.is_absolute()
        || source
            .components()
            .any(|part| matches!(part, PathComponent::ParentDir))
    {
        bail!("rootfs source `{src}` is not repo-relative");
    }
    Ok(source)
}

/// Walk a source tree without following symlinks, in deterministic name order.
fn scan_tree(root: &Path) -> Result<Vec<TreeEntry>> {
    let mut entries = Vec::new();
    scan_tree_directory(root, Path::new(""), &mut entries)?;
    validate_tree_symlinks(&entries)?;
    Ok(entries)
}

fn scan_tree_directory(source: &Path, relative: &Path, entries: &mut Vec<TreeEntry>) -> Result<()> {
    let mut children = Vec::new();
    for entry in
        fs::read_dir(source).with_context(|| format!("cannot list {}", source.display()))?
    {
        children.push(entry.with_context(|| format!("cannot read {}", source.display()))?);
    }
    children.sort_by_key(|entry| entry.file_name());
    for entry in children {
        let child_relative = relative.join(entry.file_name());
        let path = entry.path();
        let file_type = entry
            .file_type()
            .with_context(|| format!("cannot stat {}", path.display()))?;
        if file_type.is_dir() {
            entries.push(TreeEntry {
                relative: child_relative.clone(),
                kind: TreeEntryKind::Directory,
            });
            scan_tree_directory(&path, &child_relative, entries)?;
        } else if file_type.is_file() {
            let metadata = entry
                .metadata()
                .with_context(|| format!("cannot stat {}", path.display()))?;
            entries.push(TreeEntry {
                relative: child_relative,
                kind: TreeEntryKind::File {
                    mode: metadata.permissions().mode() & 0o7777,
                },
            });
        } else if file_type.is_symlink() {
            let target = fs::read_link(&path)
                .with_context(|| format!("cannot read symlink {}", path.display()))?;
            if target.is_absolute() {
                bail!(
                    "rootfs tree symlink `{}` has an absolute target `{}`",
                    child_relative.display(),
                    target.display()
                );
            }
            entries.push(TreeEntry {
                relative: child_relative,
                kind: TreeEntryKind::Symlink { target },
            });
        } else {
            bail!(
                "rootfs tree entry `{}` is a {} node",
                child_relative.display(),
                special_node_kind(&file_type)
            );
        }
    }
    Ok(())
}

fn special_node_kind(file_type: &fs::FileType) -> &'static str {
    if file_type.is_fifo() {
        "fifo"
    } else if file_type.is_socket() {
        "socket"
    } else if file_type.is_char_device() {
        "character device"
    } else if file_type.is_block_device() {
        "block device"
    } else {
        "special file"
    }
}

/// Reject symlink chains that loop or resolve outside the staged tree.
fn validate_tree_symlinks(entries: &[TreeEntry]) -> Result<()> {
    let mut links = BTreeMap::new();
    for entry in entries {
        if let TreeEntryKind::Symlink { target } = &entry.kind {
            links.insert(entry.relative.clone(), target.clone());
        }
    }
    for (path, target) in &links {
        let base = path.parent().unwrap_or_else(|| Path::new(""));
        let start = base.join(target);
        resolve_tree_path(&start, &links).map_err(|error| {
            anyhow::anyhow!("rootfs tree symlink `{}`: {error}", path.display())
        })?;
    }
    Ok(())
}

/// Follow every symlink in a tree-relative path and reject escapes or revisit cycles.
///
/// `..` is applied to the already expanded path, so a target that reaches a
/// symlink and then climbs through it cannot hide a cycle.
fn resolve_tree_path(start: &Path, links: &BTreeMap<PathBuf, PathBuf>) -> Result<()> {
    let mut pending: VecDeque<OsString> = start
        .components()
        .map(|component| component.as_os_str().to_os_string())
        .collect();
    let mut current = PathBuf::new();
    let mut followed = BTreeSet::new();
    while let Some(part) = pending.pop_front() {
        if part == OsStr::new("..") {
            if !current.pop() {
                bail!("path escapes the tree root");
            }
            continue;
        }
        if part == OsStr::new(".") {
            continue;
        }
        current.push(&part);
        let Some(target) = links.get(&current) else {
            continue;
        };
        if !followed.insert(current.clone()) {
            bail!("loop detected at `{}`", current.display());
        }
        current.pop();
        let mut next: VecDeque<OsString> = target
            .components()
            .map(|component| component.as_os_str().to_os_string())
            .collect();
        next.extend(pending.drain(..));
        pending = next;
    }
    Ok(())
}

/// Check an ELF tree entry against the image target machine; non-ELF data passes.
fn verify_tree_elf(path: &Path, data: &[u8], arch: Arch) -> Result<()> {
    if !data.starts_with(b"\x7fELF") {
        return Ok(());
    }
    RavenElf::parse(data, machine_for(arch), 0..USER_ADDRESS_END)
        .map_err(|error| anyhow::anyhow!("rootfs tree ELF {}: {error}", path.display()))?;
    Ok(())
}

/// Stage every `[[trees]]` entry under its destination path.
fn stage_trees(
    source_root: &Path,
    arch: Arch,
    spec_path: &Path,
    trees: &[RootTree],
    staging: &Path,
) -> Result<()> {
    for tree in trees {
        let source = repo_relative_source(&tree.src)?;
        let source_path = source_root.join(source);
        let kind = if tree.generated {
            "generated rootfs tree source"
        } else {
            "rootfs tree source"
        };
        let metadata = fs::symlink_metadata(&source_path)
            .with_context(|| format!("cannot read {kind} `{}`", tree.src))?;
        if !metadata.is_dir() {
            bail!("{kind} `{}` is not a directory", tree.src);
        }
        let destination = staging_path(spec_path, &tree.path, staging)?;
        let radio = tree.src == RADIO_SOURCE;
        if radio {
            verify_radio_firmware(&source_path)?;
        }
        let entries = scan_tree(&source_path)?;
        for entry in &entries {
            if matches!(entry.kind, TreeEntryKind::File { .. }) {
                let path = source_path.join(&entry.relative);
                let data =
                    fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
                verify_tree_elf(&path, &data, arch)?;
            }
        }
        for entry in entries {
            let target = destination.join(&entry.relative);
            match entry.kind {
                TreeEntryKind::Directory => {
                    fs::create_dir_all(&target)
                        .with_context(|| format!("cannot create {}", target.display()))?;
                }
                TreeEntryKind::File { mode } => {
                    if let Some(parent) = target.parent() {
                        fs::create_dir_all(parent)
                            .with_context(|| format!("cannot create {}", parent.display()))?;
                    }
                    fs::copy(source_path.join(&entry.relative), &target).with_context(|| {
                        format!("cannot copy rootfs tree file {}", target.display())
                    })?;
                    set_mode(&target, if radio { 0o444 } else { mode })?;
                }
                TreeEntryKind::Symlink {
                    target: link_target,
                } => {
                    if let Some(parent) = target.parent() {
                        fs::create_dir_all(parent)
                            .with_context(|| format!("cannot create {}", parent.display()))?;
                    }
                    symlink(&link_target, &target).with_context(|| {
                        format!(
                            "cannot create rootfs tree symlink {} -> {}",
                            target.display(),
                            link_target.display()
                        )
                    })?;
                }
            }
        }
        if radio {
            verify_radio_firmware(&destination)?;
        }
    }
    Ok(())
}

/// Canonical component form of one rootfs destination path.
fn destination_key(spec_path: &Path, path: &str) -> Result<String> {
    let relative = relative_rootfs_path(spec_path, path)?;
    Ok(relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/"))
}

fn destination_overlaps(left: &str, right: &str) -> bool {
    left == right
        || left
            .strip_prefix(right)
            .is_some_and(|rest| rest.starts_with('/'))
        || right
            .strip_prefix(left)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Reject tree destinations that touch a file, program or another tree.
fn validate_tree_paths(
    spec_path: &Path,
    seen: &BTreeSet<String>,
    trees: &[RootTree],
) -> Result<()> {
    let mut destinations = Vec::new();
    for path in seen {
        destinations.push((destination_key(spec_path, path)?, path.clone()));
    }
    let mut roots: Vec<(String, String)> = Vec::new();
    for tree in trees {
        let key = destination_key(spec_path, &tree.path)?;
        if let Some((_, other)) = destinations
            .iter()
            .find(|(other_key, _)| destination_overlaps(&key, other_key))
        {
            bail!(
                "{}: rootfs tree `{}` collides with rootfs path `{}`",
                spec_path.display(),
                tree.path,
                other
            );
        }
        if let Some((_, other)) = roots
            .iter()
            .find(|(other_key, _)| destination_overlaps(&key, other_key))
        {
            bail!(
                "{}: rootfs tree `{}` collides with rootfs tree `{}`",
                spec_path.display(),
                tree.path,
                other
            );
        }
        roots.push((key, tree.path.clone()));
    }
    Ok(())
}

pub(crate) fn load_spec(path: &Path) -> Result<RootSpec> {
    let text =
        fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    let spec: RootSpec =
        toml::from_str(&text).with_context(|| format!("cannot parse {}", path.display()))?;
    for src in spec
        .files
        .iter()
        .map(|f| &f.src)
        .chain(spec.trees.iter().map(|t| &t.src))
    {
        crate::profiles::check_profile_source(src)?;
    }
    Ok(spec)
}

fn reset_directory(path: &Path) -> Result<()> {
    if path.exists() {
        fs::remove_dir_all(path).with_context(|| format!("cannot remove {}", path.display()))?;
    }
    fs::create_dir_all(path).with_context(|| format!("cannot create {}", path.display()))
}

/// Give every staged directory a deterministic mode before mkfs reads the host tree.
///
/// Explicit `[[directories]]` entries keep their declared mode; all implicit parents (for
/// example `/dev`, `/bin`, `/etc`) default to 0755 instead of inheriting the builder process
/// umask. This keeps the image reproducible under a restrictive umask and lets non-root login
/// shells traverse the root namespace.
fn normalize_staging_directories(
    staging: &Path,
    metadata: &BTreeMap<String, SetAttrOptions>,
) -> Result<()> {
    fn walk(
        directory: &Path,
        relative: &Path,
        metadata: &BTreeMap<String, SetAttrOptions>,
    ) -> Result<()> {
        let mut children = Vec::new();
        for entry in fs::read_dir(directory)
            .with_context(|| format!("cannot list {}", directory.display()))?
        {
            children.push(entry.with_context(|| format!("cannot read {}", directory.display()))?);
        }
        children.sort_by_key(|entry| entry.file_name());
        for entry in children {
            let file_type = entry
                .file_type()
                .with_context(|| format!("cannot stat {}", entry.path().display()))?;
            if !file_type.is_dir() {
                continue;
            }
            let child_relative = relative.join(entry.file_name());
            let path = entry.path();
            walk(&path, &child_relative, metadata)?;
            let key = format!("/{}", child_relative.to_string_lossy());
            let mode = metadata
                .get(&key)
                .and_then(|options| options.mode)
                .map(u32::from)
                .unwrap_or(0o755);
            set_mode(&path, mode)?;
        }
        Ok(())
    }

    walk(staging, Path::new(""), metadata)?;
    let root_mode = metadata
        .get("/")
        .and_then(|options| options.mode)
        .map(u32::from)
        .unwrap_or(0o755);
    set_mode(staging, root_mode)
}

fn file_metadata(path: &str, mode: u32, uid: u32, gid: u32) -> Option<(String, SetAttrOptions)> {
    if uid == 0 && gid == 0 {
        return None;
    }
    let mode = u16::try_from(mode & 0o7777).ok();
    Some((
        String::from(path),
        SetAttrOptions {
            mode,
            uid: Some(uid),
            gid: Some(gid),
            mtime: None,
        },
    ))
}

fn validate_directories(
    spec_path: &Path,
    existing: &BTreeSet<String>,
    directories: &[RootDirectory],
) -> Result<()> {
    let existing_keys: BTreeSet<String> = existing
        .iter()
        .filter_map(|path| destination_key(spec_path, path).ok())
        .collect();
    let mut keys = BTreeSet::new();
    for directory in directories {
        let key = destination_key(spec_path, &directory.path)?;
        if !keys.insert(key.clone()) {
            bail!(
                "{}: duplicate rootfs directory `{}`",
                spec_path.display(),
                directory.path
            );
        }
        if existing_keys.contains(&key) {
            bail!(
                "{}: rootfs directory `{}` collides with a file or program",
                spec_path.display(),
                directory.path
            );
        }
    }
    Ok(())
}

fn stage_directories(
    spec_path: &Path,
    directories: &[RootDirectory],
    staging: &Path,
) -> Result<BTreeMap<String, SetAttrOptions>> {
    let mut metadata = BTreeMap::new();
    for directory in directories {
        let destination = staging_path(spec_path, &directory.path, staging)?;
        fs::create_dir_all(&destination)
            .with_context(|| format!("cannot create {}", destination.display()))?;
        let mode = directory.mode & 0o7777;
        set_mode(&destination, mode)?;
        metadata.insert(
            directory.path.clone(),
            SetAttrOptions {
                mode: Some(
                    u16::try_from(mode).map_err(|_| anyhow::anyhow!("invalid directory mode"))?,
                ),
                uid: Some(directory.uid),
                gid: Some(directory.gid),
                mtime: None,
            },
        );
    }
    Ok(metadata)
}

fn stage_files(
    source_root: &Path,
    files: &[RootFile],
    staging: &Path,
) -> Result<BTreeMap<String, SetAttrOptions>> {
    let mut destinations = BTreeSet::new();
    let mut metadata = BTreeMap::new();
    for file in files {
        let source = repo_relative_source(&file.src)?;
        if !source_root.join(source).is_file() && !file.generated {
            bail!("rootfs source `{}` does not exist", file.src);
        }
        let destination = staging_path(Path::new("rootfs"), &file.path, staging)?;
        if !destinations.insert(file.path.clone()) {
            bail!("duplicate rootfs path `{}`", file.path);
        }
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        fs::copy(source_root.join(source), &destination).with_context(|| {
            format!(
                "cannot copy rootfs file {} -> {}",
                file.src,
                destination.display()
            )
        })?;
        set_mode(&destination, file.mode)?;
        if let Some((path, options)) = file_metadata(&file.path, file.mode, file.uid, file.gid) {
            metadata.insert(path, options);
        }
    }
    Ok(metadata)
}

fn relative_rootfs_path(spec_path: &Path, path: &str) -> Result<PathBuf> {
    if !path.starts_with('/') || path.contains('\0') {
        bail!(
            "{}: rootfs path `{path}` is not absolute",
            spec_path.display()
        );
    }
    validate_native_destination(path).map_err(|error| {
        anyhow::anyhow!("{}: rootfs path `{path}`: {error}", spec_path.display())
    })?;
    let relative = path.trim_start_matches('/');
    if relative.is_empty()
        || Path::new(relative)
            .components()
            .any(|part| !matches!(part, PathComponent::Normal(_)))
    {
        bail!("{}: invalid rootfs path `{path}`", spec_path.display());
    }
    Ok(PathBuf::from(relative))
}

/// Native paths prohibited from the migrated rootfs layout.
const PROHIBITED_NATIVE_PATHS: [&str; 10] = [
    "/bin",
    "/sbin",
    "/usr/sbin",
    "/lib",
    "/libexec",
    "/lib64",
    "/usr/lib64",
    "/usr/local",
    "/addons",
    "/etc/hostid",
];

/// Reject a prohibited native path or any descendant.
pub(crate) fn validate_native_destination(path: &str) -> Result<()> {
    for prohibited in PROHIBITED_NATIVE_PATHS {
        let descendant = path
            .strip_prefix(prohibited)
            .is_some_and(|rest| rest.starts_with('/'));
        if path == prohibited || descendant {
            bail!("prohibited native path `{path}` (matches `{prohibited}`)");
        }
    }
    Ok(())
}

fn staging_path(spec_path: &Path, path: &str, staging: &Path) -> Result<PathBuf> {
    Ok(staging.join(relative_rootfs_path(spec_path, path)?))
}

fn set_mode(path: &Path, mode: u32) -> Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .with_context(|| format!("cannot set mode on {}", path.display()))
}

fn write_at(disk: &mut [u8], offset: u64, bytes: &[u8]) -> Result<()> {
    let start = usize::try_from(offset).map_err(|_| anyhow::anyhow!("disk offset overflow"))?;
    let end = start
        .checked_add(bytes.len())
        .ok_or_else(|| anyhow::anyhow!("disk offset overflow"))?;
    disk.get_mut(start..end)
        .ok_or_else(|| anyhow::anyhow!("disk write outside the image"))?
        .copy_from_slice(bytes);
    Ok(())
}

#[cfg(test)]
#[path = "rootfs_ut.rs"]
mod tests;
