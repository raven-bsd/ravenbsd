// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Incremental updates of prepared bootstrap/UFS pairs.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use fatfs::{FileSystem, FsOptions};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::build::{self, Arch, Component};
use crate::gpt::{GptLayout, Partition, SECTOR_SIZE};
use crate::profiles::Profile;
use crate::repo::Workspace;

fn dependency_closure(
    dependencies: &BTreeMap<String, BTreeSet<String>>,
    mut changed: BTreeSet<String>,
) -> BTreeSet<String> {
    loop {
        let before = changed.len();
        for (package, deps) in dependencies {
            if !deps.is_disjoint(&changed) {
                changed.insert(package.clone());
            }
        }
        if changed.len() == before {
            return changed;
        }
    }
}

fn patch_initfs(
    original: &[u8],
    replacements: &BTreeMap<String, Vec<u8>>,
    modes: &BTreeMap<String, u32>,
    additions: &BTreeMap<String, (Vec<u8>, u32)>,
) -> Result<Vec<u8>> {
    let parsed = raven_initfs::Initfs::parse(original)?;
    for path in replacements.keys() {
        ensure!(
            parsed.get(path).is_some(),
            "initfs has no {path}; full build required"
        );
    }
    for path in modes.keys() {
        ensure!(
            parsed.get(path).is_some(),
            "initfs has no {path}; full build required"
        );
    }
    for path in additions.keys() {
        ensure!(
            parsed.get(path).is_none(),
            "initfs already has {path}; full build required"
        );
    }
    let mut builder = raven_initfs::InitfsBuilder::new().with_image_epoch(parsed.image_epoch());
    for entry in parsed.entries() {
        let path = std::str::from_utf8(entry.path)?;
        builder.add_file_bytes_with_mtime(
            entry.path,
            replacements.get(path).map_or(entry.data, Vec::as_slice),
            modes.get(path).copied().unwrap_or(entry.mode),
            entry.mtime,
        )?;
    }
    for (path, (data, mode)) in additions {
        builder.add_file_bytes(path.as_bytes(), data, *mode)?;
    }
    Ok(builder.build())
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git").current_dir(root).args(args).output()?;
    ensure!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim_end().to_string())
}

fn git_bytes(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new("git").current_dir(root).args(args).output()?;
    ensure!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}

struct TempTree(PathBuf);

impl TempTree {
    fn new(tag: &str) -> Result<Self> {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let path = std::env::temp_dir().join(format!(
            "raven-image-update-{tag}-{}-{stamp}",
            std::process::id()
        ));
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn materialize_previous_profiles(
    root: &Path,
    previous: &str,
    root_spec_rel: &str,
    profile_files: &BTreeSet<String>,
    boot_profile_files: &BTreeSet<String>,
) -> Result<TempTree> {
    let tree = TempTree::new("profiles")?;
    let mut paths = profile_files.clone();
    paths.extend(boot_profile_files.iter().cloned());
    paths.insert(root_spec_rel.to_string());
    for path in paths {
        let data = match git_bytes(root, &["show", &format!("{previous}:{path}")]) {
            Ok(data) => data,
            Err(_) if path != root_spec_rel => continue,
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("{path}: profile/config file is absent from previous commit")
                });
            }
        };
        let destination = tree.0.join(&path);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(destination, data)?;
    }
    Ok(tree)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PlannedFile {
    src: String,
    mode: u32,
    uid: u32,
    gid: u32,
    generated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PlannedDirectory {
    mode: u32,
    uid: u32,
    gid: u32,
}

fn plan_root_files(
    profile: &Profile,
    spec: &crate::rootfs::RootSpec,
) -> BTreeMap<String, PlannedFile> {
    let mut files = BTreeMap::new();
    for file in &profile.initfs.files {
        files.insert(
            file.path.clone(),
            PlannedFile {
                src: file.src.clone(),
                mode: file.mode,
                uid: file.uid,
                gid: file.gid,
                generated: file.generated,
            },
        );
    }
    for file in &spec.files {
        files.insert(
            file.path.clone(),
            PlannedFile {
                src: file.src.clone(),
                mode: file.mode,
                uid: file.uid,
                gid: file.gid,
                generated: file.generated,
            },
        );
    }
    files
}

fn plan_boot_files(profile: &Profile) -> BTreeMap<String, PlannedFile> {
    profile
        .initfs
        .files
        .iter()
        .map(|file| {
            (
                file.path.clone(),
                PlannedFile {
                    src: file.src.clone(),
                    mode: file.mode,
                    uid: file.uid,
                    gid: file.gid,
                    generated: file.generated,
                },
            )
        })
        .collect()
}

fn plan_root_directories(spec: &crate::rootfs::RootSpec) -> BTreeMap<String, PlannedDirectory> {
    spec.directories
        .iter()
        .map(|directory| {
            (
                directory.path.clone(),
                PlannedDirectory {
                    mode: directory.mode,
                    uid: directory.uid,
                    gid: directory.gid,
                },
            )
        })
        .collect()
}

fn profile_layout_matches(old: &Profile, new: &Profile) -> bool {
    if old.initfs.programs.len() != new.initfs.programs.len() {
        return false;
    }
    let old_layout: BTreeMap<_, _> = old
        .initfs
        .programs
        .iter()
        .map(|program| {
            (
                program.path.as_str(),
                (program.package.as_str(), program.mode & 0o7777),
            )
        })
        .collect();
    let new_layout: BTreeMap<_, _> = new
        .initfs
        .programs
        .iter()
        .map(|program| {
            (
                program.path.as_str(),
                (program.package.as_str(), program.mode & 0o7777),
            )
        })
        .collect();
    old_layout == new_layout
        && old.initfs.release == new.initfs.release
        && old.initfs.dynamic == new.initfs.dynamic
        && old.image == new.image
        && old.boot == new.boot
}

fn changed_program_features(old: &Profile, new: &Profile, changed: &mut BTreeSet<String>) {
    for program in &new.initfs.programs {
        if let Some(previous) = old
            .initfs
            .programs
            .iter()
            .find(|candidate| candidate.path == program.path)
            && previous.features != program.features
        {
            changed.insert(program.package.clone());
        }
    }
}

fn root_spec_layout_matches(old: &crate::rootfs::RootSpec, new: &crate::rootfs::RootSpec) -> bool {
    old.size == new.size && old.programs == new.programs && old.trees == new.trees
}

fn catalog_source_paths(
    profile: &Profile,
    boot: &Profile,
    spec: &crate::rootfs::RootSpec,
) -> BTreeSet<String> {
    let mut sources = BTreeSet::new();
    for file in profile.initfs.files.iter().chain(boot.initfs.files.iter()) {
        if !file.generated {
            sources.insert(file.src.clone());
        }
    }
    for file in &spec.files {
        if !file.generated {
            sources.insert(file.src.clone());
        }
    }
    sources
}

#[derive(Deserialize)]
struct Lockfile {
    package: Vec<LockPackage>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
struct LockPackage {
    name: String,
    version: String,
    #[serde(default)]
    checksum: Option<String>,
    #[serde(default)]
    dependencies: Vec<String>,
}

/// Classify a Cargo.lock change by the workspace packages whose resolved lock entries changed.
///
/// A workspace-only dependency edge change (for example a new path dependency) changes only the
/// consumer's entry; external package version/checksum changes stay conservative and return all
/// workspace package names. Parse errors also fall back to all packages.
fn lockfile_changed_packages(
    old: &str,
    new: &str,
    workspace_packages: &BTreeSet<String>,
) -> BTreeSet<String> {
    let all = || workspace_packages.clone();
    let (Ok(old), Ok(new)) = (
        toml::from_str::<Lockfile>(old),
        toml::from_str::<Lockfile>(new),
    ) else {
        return all();
    };
    let map = |lock: Lockfile| {
        let mut entries: BTreeMap<(String, String), LockPackage> = BTreeMap::new();
        for package in lock.package {
            entries.insert((package.name.clone(), package.version.clone()), package);
        }
        entries
    };
    let old = map(old);
    let new = map(new);
    for key in old.keys().chain(new.keys()) {
        if workspace_packages.contains(&key.0) {
            continue;
        }
        if old.get(key) != new.get(key) {
            return all();
        }
    }
    let mut changed = BTreeSet::new();
    for package in workspace_packages {
        let old_entries: Vec<_> = old
            .iter()
            .filter(|((name, _), _)| name == package)
            .map(|(_, entry)| entry)
            .collect();
        let new_entries: Vec<_> = new
            .iter()
            .filter(|((name, _), _)| name == package)
            .map(|(_, entry)| entry)
            .collect();
        if old_entries != new_entries {
            changed.insert(package.clone());
        }
    }
    changed
}

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<MetadataPackage>,
}

#[derive(Deserialize)]
struct MetadataPackage {
    name: String,
    dependencies: Vec<Dependency>,
}

#[derive(Deserialize)]
struct Dependency {
    name: String,
    kind: Option<String>,
}

fn dependency_map(root: &Path) -> Result<BTreeMap<String, BTreeSet<String>>> {
    let output = Command::new("cargo")
        .current_dir(root)
        .args([
            "metadata",
            "--offline",
            "--no-deps",
            "--format-version",
            "1",
        ])
        .output()?;
    ensure!(
        output.status.success(),
        "cargo metadata: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: Metadata = serde_json::from_slice(&output.stdout)?;
    Ok(metadata
        .packages
        .into_iter()
        .map(|package| {
            (
                package.name,
                package
                    .dependencies
                    .into_iter()
                    .filter(|dep| dep.kind.as_deref() != Some("dev"))
                    .map(|dep| dep.name)
                    .collect(),
            )
        })
        .collect())
}

fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn file_digest(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn regular_file(path: &Path) -> Result<()> {
    ensure!(
        fs::symlink_metadata(path)?.file_type().is_file(),
        "{} is not a regular image/metadata file",
        path.display()
    );
    Ok(())
}

fn private_image_copy(source: &Path, destination: &Path) -> Result<()> {
    fs::copy(source, destination)?;
    // Published images are read-only. Only the newly copied private candidate is writable.
    fs::set_permissions(destination, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

fn verify_gpt(path: &Path, layout: &GptLayout) -> Result<()> {
    let mut file = File::open(path)?;
    let bytes = file.metadata()?.len();
    for (offset, expected) in [
        (0, layout.protective_mbr().to_vec()),
        (512, layout.primary_header().to_vec()),
        (1024, layout.entry_array().to_vec()),
        (
            bytes.checked_sub(33 * 512).context("short GPT disk")?,
            layout.entry_array().to_vec(),
        ),
        (
            bytes.checked_sub(512).context("short GPT disk")?,
            layout.backup_header().to_vec(),
        ),
    ] {
        file.seek(SeekFrom::Start(offset))?;
        let mut actual = vec![0; expected.len()];
        file.read_exact(&mut actual)?;
        ensure!(
            actual == expected,
            "{}: incompatible GPT; full build required",
            path.display()
        );
    }
    Ok(())
}

fn root_image(path: &Path) -> Result<ufs_inject::Image> {
    let len = fs::metadata(path)?.len();
    ensure!(
        len > 67 * 512 && len.is_multiple_of(512),
        "invalid root disk length"
    );
    let total = len / 512;
    let layout = GptLayout::new(
        total,
        vec![Partition::new(
            crate::rootfs::TYPE_FREEBSD_UFS,
            0,
            34,
            total - 34,
            "ufs-root",
        )],
    )?;
    verify_gpt(path, &layout)?;
    Ok(ufs_inject::Image::new(path, 34 * 512, (total - 67) * 512))
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
struct Record {
    kind: String,
    mode: u16,
    uid: u32,
    gid: u32,
    mtime_sec: i64,
    mtime_nsec: u32,
    sha256: String,
}

fn initfs_inventory(bytes: &[u8]) -> Result<BTreeMap<String, Record>> {
    let parsed = raven_initfs::Initfs::parse(bytes)?;
    parsed
        .entries()
        .map(|entry| {
            Ok((
                std::str::from_utf8(entry.path)?.into(),
                Record {
                    kind: "file".into(),
                    mode: u16::try_from(entry.mode)?,
                    uid: 0,
                    gid: 0,
                    mtime_sec: i64::try_from(entry.mtime)?,
                    mtime_nsec: 0,
                    sha256: digest(entry.data),
                },
            ))
        })
        .collect()
}

fn inventory(
    image: &ufs_inject::Image,
    path: &str,
    records: &mut BTreeMap<String, Record>,
) -> Result<()> {
    let attr = ufs_inject::lstat(image, path).map_err(anyhow::Error::msg)?;
    let kind = ufs_inject::type_name(attr.kind);
    let data = match kind {
        "file" => ufs_inject::cat(image, path).map_err(anyhow::Error::msg)?,
        "symlink" => ufs_inject::read_link(image, path).map_err(anyhow::Error::msg)?,
        _ => Vec::new(),
    };
    records.insert(
        path.into(),
        Record {
            kind: kind.into(),
            mode: attr.mode,
            uid: attr.uid,
            gid: attr.gid,
            mtime_sec: attr.mtime.sec,
            mtime_nsec: attr.mtime.nsec,
            sha256: digest(&data),
        },
    );
    if kind == "directory" {
        for name in ufs_inject::list(image, path).map_err(anyhow::Error::msg)? {
            inventory(
                image,
                &format!("{}/{name}", path.trim_end_matches('/')),
                records,
            )?;
        }
    }
    Ok(())
}

fn fat_inventory<T: Read + Write + Seek>(
    dir: fatfs::Dir<'_, T>,
    prefix: &str,
    records: &mut BTreeMap<String, (String, String)>,
) -> Result<()> {
    for entry in dir.iter() {
        let entry = entry?;
        let name = entry.file_name();
        if name == "." || name == ".." {
            continue;
        }
        let path = format!("{prefix}/{name}");
        let metadata = format!(
            "{:?} {:?} {:?} {:?}",
            entry.attributes(),
            entry.created(),
            entry.accessed(),
            entry.modified()
        );
        if entry.is_dir() {
            records.insert(path.clone(), (metadata, String::new()));
            fat_inventory(entry.to_dir(), &path, records)?;
        } else {
            let mut data = Vec::new();
            entry.to_file().read_to_end(&mut data)?;
            records.insert(path, (metadata, digest(&data)));
        }
    }
    Ok(())
}

#[derive(Clone, Debug, serde::Serialize)]
struct BootFileChange {
    path: String,
    before_sha256: String,
    after_sha256: String,
}

struct BootUpdate {
    initfs_before: BTreeMap<String, Record>,
    initfs_after: BTreeMap<String, Record>,
    changed_files: Vec<BootFileChange>,
}

type FatTimes = BTreeMap<String, (fatfs::DateTime, fatfs::Date, fatfs::DateTime)>;

fn fat_timestamps<T: Read + Write + Seek>(
    dir: fatfs::Dir<'_, T>,
    prefix: &str,
    times: &mut FatTimes,
) -> Result<()> {
    for entry in dir.iter() {
        let entry = entry?;
        let name = entry.file_name();
        if name == "." || name == ".." {
            continue;
        }
        let path = format!("{prefix}/{name}");
        if entry.is_dir() {
            fat_timestamps(entry.to_dir(), &path, times)?;
        } else {
            times.insert(path, (entry.created(), entry.accessed(), entry.modified()));
        }
    }
    Ok(())
}

fn patch_bootstrap(
    path: &Path,
    initfs_replacements: &BTreeMap<String, Vec<u8>>,
    initfs_modes: &BTreeMap<String, u32>,
    initfs_additions: &BTreeMap<String, (Vec<u8>, u32)>,
    boot_files: &BTreeMap<String, Vec<u8>>,
) -> Result<BootUpdate> {
    verify_gpt(path, &crate::image::preflight_gpt()?)?;
    let offset = crate::image::ESP_START_LBA * SECTOR_SIZE;
    let size = crate::image::ESP_SECTORS * SECTOR_SIZE;
    let mut disk = OpenOptions::new().read(true).write(true).open(path)?;
    disk.seek(SeekFrom::Start(offset))?;
    let mut bytes = vec![0; usize::try_from(size)?];
    disk.read_exact(&mut bytes)?;
    let mut cursor = Cursor::new(bytes);
    let update = {
        let fat = FileSystem::new(&mut cursor, FsOptions::new())?;
        let mut before = BTreeMap::new();
        fat_inventory(fat.root_dir(), "", &mut before)?;
        let mut times = BTreeMap::new();
        fat_timestamps(fat.root_dir(), "", &mut times)?;
        ensure!(
            before.contains_key("/EFI/BOOT/BOOTX64.EFI"),
            "image-update currently supports x86_64 UEFI pairs only"
        );
        let original = {
            let mut initfs = fat.root_dir().open_file("raven/initfs.img")?;
            let mut bytes = Vec::new();
            initfs.read_to_end(&mut bytes)?;
            bytes
        };
        let updated = if initfs_replacements.is_empty()
            && initfs_modes.is_empty()
            && initfs_additions.is_empty()
        {
            original.clone()
        } else {
            patch_initfs(
                &original,
                initfs_replacements,
                initfs_modes,
                initfs_additions,
            )?
        };
        let initfs_before = initfs_inventory(&original)?;
        let initfs_after = initfs_inventory(&updated)?;
        let mut replacements = boot_files.clone();
        if updated != original {
            replacements.insert("/raven/initfs.img".into(), updated);
        }
        let mut changed_files = Vec::new();
        for (path, data) in &replacements {
            let relative = path
                .strip_prefix('/')
                .with_context(|| format!("{path}: boot paths must be absolute"))?;
            let before_hash = before
                .get(path)
                .map(|(_, hash)| hash.clone())
                .with_context(|| format!("{path}: boot artifact absent from base"))?;
            let after_hash = digest(data);
            if before_hash == after_hash {
                continue;
            }
            let mut file = fat.root_dir().open_file(relative)?;
            file.seek(SeekFrom::Start(0))?;
            file.truncate()?;
            file.write_all(data)?;
            file.flush()?;
            file.seek(SeekFrom::Start(0))?;
            let mut readback = Vec::new();
            file.read_to_end(&mut readback)?;
            ensure!(readback == *data, "{path}: FAT readback mismatch");
            let (created, accessed, modified) = times
                .get(path)
                .with_context(|| format!("{path}: missing FAT timestamps"))?;
            #[allow(deprecated)] // fatfs exposes timestamp restoration only through setters.
            {
                file.set_created(*created);
                file.set_accessed(*accessed);
                file.set_modified(*modified);
            }
            file.flush()?;
            changed_files.push(BootFileChange {
                path: path.clone(),
                before_sha256: before_hash,
                after_sha256: after_hash,
            });
        }
        let mut after = BTreeMap::new();
        fat_inventory(fat.root_dir(), "", &mut after)?;
        ensure!(before.keys().eq(after.keys()), "boot namespace changed");
        for (path, (before_meta, before_hash)) in &before {
            let (after_meta, after_hash) = &after[path];
            ensure!(before_meta == after_meta, "{path}: boot metadata changed");
            if let Some(data) = replacements.get(path) {
                ensure!(
                    after_hash == &digest(data),
                    "{path}: replacement readback mismatch"
                );
            } else {
                ensure!(
                    after_hash == before_hash,
                    "{path}: untouched boot file changed"
                );
            }
        }
        fat.unmount()?;
        BootUpdate {
            initfs_before,
            initfs_after,
            changed_files,
        }
    };
    disk.seek(SeekFrom::Start(offset))?;
    disk.write_all(&cursor.into_inner())?;
    disk.sync_all()?;
    Ok(update)
}

fn collect_includes(
    file: &Path,
    references: &mut BTreeSet<PathBuf>,
    visited: &mut BTreeSet<PathBuf>,
) -> Result<()> {
    let canonical = fs::canonicalize(file)?;
    if !visited.insert(canonical.clone()) {
        return Ok(());
    }
    if canonical.extension().and_then(|value| value.to_str()) != Some("rs") {
        return Ok(());
    }
    let text = fs::read_to_string(&canonical)?;
    for marker in [
        "#[path = \"",
        "include_str!(\"",
        "include_bytes!(\"",
        "include!(\"",
    ] {
        let mut rest = text.as_str();
        while let Some(start) = rest.find(marker) {
            rest = &rest[start + marker.len()..];
            let Some(end) = rest.find('"') else {
                break;
            };
            let path = canonical
                .parent()
                .context("source file has no parent")?
                .join(&rest[..end]);
            rest = &rest[end + 1..];
            if path.is_file() {
                let path = fs::canonicalize(path)?;
                references.insert(path.clone());
                collect_includes(&path, references, visited)?;
            }
        }
    }
    Ok(())
}

fn package_references(root: &Path, directory: &Path) -> Result<BTreeSet<PathBuf>> {
    let mut files = Vec::new();
    fn walk(directory: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                walk(&entry.path(), files)?;
            } else if file_type.is_file() {
                files.push(entry.path());
            }
        }
        Ok(())
    }
    let package_root = root.join(directory);
    if package_root.is_dir() {
        walk(&package_root, &mut files)?;
    }
    let mut references = BTreeSet::new();
    let mut visited = BTreeSet::new();
    for file in files {
        if file.extension().and_then(|value| value.to_str()) != Some("rs") {
            continue;
        }
        collect_includes(&file, &mut references, &mut visited)?;
    }
    Ok(references)
}

fn source_value<'a>(source: &'a str, key: &str) -> Result<&'a str> {
    let prefix = format!("{key}=");
    let mut matches = source.lines().filter_map(|line| line.strip_prefix(&prefix));
    let value = matches
        .next()
        .with_context(|| format!("SOURCE lacks {key}"))?;
    ensure!(
        matches.next().is_none() && !value.is_empty(),
        "invalid SOURCE {key}"
    );
    Ok(value)
}

fn base_component_commit(
    source: &str,
    update: Option<&serde_json::Value>,
    base_commit: &str,
    previous: &str,
    component: &str,
) -> Result<String> {
    let direct = source
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{component}_commit=")));
    let recorded = update
        .and_then(|value| value.get(format!("{component}_commit")))
        .and_then(serde_json::Value::as_str);
    let changed = update
        .and_then(|value| value.get(component))
        .and_then(serde_json::Value::as_str)
        == Some("updated");
    let commit = match direct.or(recorded) {
        Some(value) => value.to_string(),
        None if update.is_some() => {
            if changed {
                previous.to_string()
            } else {
                base_commit.to_string()
            }
        }
        None if previous == base_commit => base_commit.to_string(),
        None => bail!("base lacks {component} provenance; refusing to guess its build commit"),
    };
    ensure!(
        commit.len() == 40 && commit.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "invalid base {component} commit"
    );
    Ok(commit)
}

/// Update only affected workspace programs in a new private prepared pair.
pub(crate) fn run_cli(args: &[String]) -> Result<()> {
    let mut base = None;
    let mut output = None;
    let mut plan = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--base" => {
                base = Some(PathBuf::from(
                    args.next().context("--base needs a directory")?,
                ))
            }
            "--output" => {
                output = Some(PathBuf::from(
                    args.next().context("--output needs a new directory")?,
                ))
            }
            "--plan" => plan = true,
            other => bail!("unknown image-update option {other}"),
        }
    }
    let base = base
        .context("image-update requires --base")?
        .canonicalize()?;
    let output = output.context("image-update requires --output")?;
    ensure!(
        !output.exists(),
        "output already exists; bases and failed candidates are never overwritten"
    );
    let root = crate::repo::find_root(&std::env::current_dir()?)?;
    let source_path = base.join("SOURCE");
    regular_file(&source_path)?;
    let source = fs::read_to_string(source_path)?;
    let profile_name = source_value(&source, "profile")?;
    ensure!(
        source_value(&source, "uefi_entry")? == "direct",
        "unsupported base; full build required"
    );
    let base_commit = source_value(&source, "commit")?;
    let previous = if source
        .lines()
        .any(|line| line.starts_with("update_commit="))
    {
        source_value(&source, "update_commit")?
    } else {
        base_commit
    };
    ensure!(
        previous.len() == 40 && previous.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid base commit"
    );
    let base_update: Option<serde_json::Value> = match fs::read_to_string(base.join("UPDATE.json"))
    {
        Ok(text) => Some(serde_json::from_str(&text).context("invalid base UPDATE.json")?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let base_kernel_commit = base_component_commit(
        &source,
        base_update.as_ref(),
        base_commit,
        previous,
        "kernel",
    )?;
    let base_loader_commit = base_component_commit(
        &source,
        base_update.as_ref(),
        base_commit,
        previous,
        "loader",
    )?;
    git(
        &root,
        &["cat-file", "-e", &format!("{previous}^{{commit}}")],
    )?;
    let head = git(&root, &["rev-parse", "HEAD"])?;
    let changed = git(&root, &["diff", "--name-only", previous, "--"])?;
    let workspace = Workspace::load(&root)?;
    let boot_profile_name = format!("{profile_name}-boot");
    let profile = Profile::load(&root, profile_name)?;
    let boot = Profile::load(&root, &boot_profile_name)?;
    let root_spec_path = crate::rootfs::spec_path(&root, profile_name)
        .with_context(|| format!("profile {profile_name} has no persistent root spec"))?;
    let root_spec_rel = root_spec_path
        .strip_prefix(&root)
        .context("rootfs spec is outside the repository")?
        .to_str()
        .context("rootfs spec path is not UTF-8")?
        .to_string();
    let new_spec = crate::rootfs::load_spec(&root_spec_path)?;
    let profile_defs = Profile::definition_files(&root, profile_name)?;
    let boot_profile_defs = Profile::definition_files(&root, &boot_profile_name)?;
    let mut active_config = profile_defs.clone();
    active_config.extend(boot_profile_defs.iter().cloned());
    active_config.insert(root_spec_rel.clone());
    let active_sources = catalog_source_paths(&profile, &boot, &new_spec);
    let mut changed_packages = BTreeSet::new();
    let mut changed_files = BTreeSet::new();
    let mut active_config_changed = BTreeSet::new();
    let mut active_source_changed = BTreeSet::new();
    let mut inactive_profile_changed = BTreeSet::new();
    let mut brush_changed = false;
    for path in changed.lines() {
        if path == "Cargo.lock" {
            let old_lock = git_bytes(&root, &["show", &format!("{previous}:Cargo.lock")])?;
            let new_lock = fs::read(root.join("Cargo.lock"))?;
            let workspace_names: BTreeSet<String> = workspace
                .packages
                .iter()
                .map(|package| package.name.clone())
                .collect();
            changed_packages.extend(lockfile_changed_packages(
                std::str::from_utf8(&old_lock).unwrap_or(""),
                std::str::from_utf8(&new_lock).unwrap_or(""),
                &workspace_names,
            ));
        } else if let Some(package) = workspace
            .packages
            .iter()
            .filter(|p| path.starts_with(&format!("{}/", p.rel_dir)))
            .max_by_key(|p| p.rel_dir.len())
        {
            changed_packages.insert(package.name.clone());
            if let Ok(canonical) = fs::canonicalize(root.join(path)) {
                changed_files.insert(canonical);
            }
        } else if path == "PROVENANCE.toml" {
        } else if path.starts_with("userland/brush/") {
            brush_changed = true;
        } else if active_config.contains(path) {
            active_config_changed.insert(path.to_string());
        } else if active_sources.contains(path) {
            active_source_changed.insert(path.to_string());
        } else if path.starts_with("profiles/") {
            if !root.join(path).is_file() {
                bail!("{path}: profile file removal requires full build");
            }
            inactive_profile_changed.insert(path.to_string());
        } else {
            bail!("{path}: not a supported image-source change; full build required");
        }
    }
    if !changed_files.is_empty() {
        for package in &workspace.packages {
            if package_references(&root, Path::new(&package.rel_dir))?
                .iter()
                .any(|path| changed_files.contains(path))
            {
                changed_packages.insert(package.name.clone());
            }
        }
    }
    let libc_runtime_changed = changed.lines().any(|path| path.starts_with("libc/"))
        || (changed.lines().any(|path| path == "Cargo.lock")
            && changed_packages.contains("raven-libc"));
    let affected = dependency_closure(&dependency_map(&root)?, changed_packages);
    let component_changed = |component: Component| {
        workspace
            .packages
            .iter()
            .any(|p| affected.contains(&p.name) && p.component == Some(component))
    };
    let kernel_changed = component_changed(Component::Kernel);
    let loader_changed = component_changed(Component::Loader);
    let kernel_commit = if kernel_changed {
        head.clone()
    } else {
        base_kernel_commit
    };
    let loader_commit = if loader_changed {
        head.clone()
    } else {
        base_loader_commit
    };
    let (old_profile, old_boot, old_spec) = if active_config_changed.is_empty() {
        (profile.clone(), boot.clone(), new_spec.clone())
    } else {
        let previous_tree = materialize_previous_profiles(
            &root,
            previous,
            &root_spec_rel,
            &profile_defs,
            &boot_profile_defs,
        )?;
        (
            Profile::load_relaxed(&previous_tree.0, profile_name)?,
            Profile::load_relaxed(&previous_tree.0, &boot_profile_name)?,
            crate::rootfs::load_spec(&previous_tree.0.join(&root_spec_rel))?,
        )
    };
    ensure!(
        profile_layout_matches(&old_profile, &profile) && profile_layout_matches(&old_boot, &boot),
        "profile program/layout change requires full build"
    );
    ensure!(
        root_spec_layout_matches(&old_spec, &new_spec),
        "rootfs layout change requires full build"
    );
    let old_root_files = plan_root_files(&old_profile, &old_spec);
    let new_root_files = plan_root_files(&profile, &new_spec);
    let old_boot_files = plan_boot_files(&old_boot);
    let new_boot_files = plan_boot_files(&boot);
    let old_root_dirs = plan_root_directories(&old_spec);
    let new_root_dirs = plan_root_directories(&new_spec);
    let mut feature_changed_packages = BTreeSet::new();
    changed_program_features(&old_profile, &profile, &mut feature_changed_packages);
    changed_program_features(&old_boot, &boot, &mut feature_changed_packages);
    for path in old_root_files.keys() {
        ensure!(
            new_root_files.contains_key(path),
            "{path}: root file removal requires full build"
        );
    }
    for path in old_boot_files.keys() {
        ensure!(
            new_boot_files.contains_key(path),
            "{path}: boot file removal requires full build"
        );
    }
    for path in old_root_dirs.keys() {
        ensure!(
            new_root_dirs.contains_key(path),
            "{path}: directory metadata removal requires full build"
        );
    }
    let mut root_file_updates: BTreeMap<String, (PlannedFile, bool, bool)> = BTreeMap::new();
    let mut root_file_additions: BTreeMap<String, PlannedFile> = BTreeMap::new();
    for (path, new) in &new_root_files {
        let Some(old) = old_root_files.get(path) else {
            root_file_additions.insert(path.clone(), new.clone());
            continue;
        };
        let content_candidate = old.src != new.src
            || active_source_changed.contains(&new.src)
            || active_source_changed.contains(&old.src)
            || (brush_changed && new.src == "build/brush");
        let metadata_changed =
            (old.mode & 0o7777) != (new.mode & 0o7777) || old.uid != new.uid || old.gid != new.gid;
        if content_candidate || metadata_changed {
            root_file_updates.insert(
                path.clone(),
                (new.clone(), content_candidate, metadata_changed),
            );
        }
    }
    let mut root_dir_updates: BTreeMap<String, PlannedDirectory> = BTreeMap::new();
    let mut root_dir_additions: BTreeMap<String, PlannedDirectory> = BTreeMap::new();
    for (path, new) in &new_root_dirs {
        match old_root_dirs.get(path) {
            None => {
                root_dir_additions.insert(path.clone(), *new);
            }
            Some(old) if old != new => {
                root_dir_updates.insert(path.clone(), *new);
            }
            Some(_) => {}
        }
    }
    let mut boot_file_updates: BTreeMap<String, (PlannedFile, bool)> = BTreeMap::new();
    for (path, new) in &new_boot_files {
        match old_boot_files.get(path) {
            None => {
                boot_file_updates.insert(path.clone(), (new.clone(), true));
            }
            Some(old) => {
                let content_candidate = old.src != new.src
                    || active_source_changed.contains(&new.src)
                    || active_source_changed.contains(&old.src)
                    || (brush_changed && new.src == "build/brush");
                let mode_changed = (old.mode & 0o7777) != (new.mode & 0o7777);
                if content_candidate || mode_changed {
                    boot_file_updates.insert(path.clone(), (new.clone(), false));
                }
            }
        }
    }
    let configured_changes = !active_config_changed.is_empty()
        || !active_source_changed.is_empty()
        || !root_file_additions.is_empty()
        || !root_dir_additions.is_empty()
        || !root_file_updates.is_empty()
        || !root_dir_updates.is_empty()
        || brush_changed;
    let expected_root_size = crate::rootfs::incremental_root_size(&root, profile_name)?;
    let mut selected = profile.clone();
    selected
        .initfs
        .programs
        .retain(|p| affected.contains(&p.package) || feature_changed_packages.contains(&p.package));
    let mut selected_boot = boot.clone();
    selected_boot
        .initfs
        .programs
        .retain(|p| affected.contains(&p.package) || feature_changed_packages.contains(&p.package));
    let packages: BTreeSet<_> = selected
        .initfs
        .programs
        .iter()
        .chain(&selected_boot.initfs.programs)
        .map(|p| p.package.as_str())
        .collect();
    println!(
        "base={previous}\nhead={head}\nkernel={}\nloader={}\nprograms={}",
        if kernel_changed {
            "changed"
        } else {
            "unchanged"
        },
        if loader_changed {
            "changed"
        } else {
            "unchanged"
        },
        packages.into_iter().collect::<Vec<_>>().join(",")
    );
    if !feature_changed_packages.is_empty() {
        println!(
            "features={}",
            feature_changed_packages
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(",")
        );
    }
    if libc_runtime_changed {
        println!("dynamic_runtime=changed");
    }
    if brush_changed {
        println!("brush=changed");
    }
    if plan {
        return Ok(());
    }
    ensure!(
        !crate::repo::head_info(&root)?.dirty,
        "image-update requires a clean commit; dirty candidates cannot be qualified"
    );
    ensure!(
        !selected.initfs.programs.is_empty()
            || !selected_boot.initfs.programs.is_empty()
            || kernel_changed
            || loader_changed
            || libc_runtime_changed
            || brush_changed
            || configured_changes,
        "no installed artifacts affected"
    );
    let started = Instant::now();
    let mut hashes = BTreeMap::new();
    for name in ["bootstrap.img", "root.img"] {
        let path = base.join(name);
        regular_file(&path)?;
        hashes.insert(name, file_digest(&path)?);
    }
    let sums = fs::read_to_string(base.join("SHA256SUMS"))?;
    for (name, hash) in &hashes {
        ensure!(
            sums.lines().any(|line| line == format!("{hash}  {name}")),
            "base SHA256SUMS mismatch for {name}"
        );
    }
    let base_root = root_image(&base.join("root.img"))?;
    ensure!(
        base_root.size == expected_root_size,
        "root partition size differs from profile; full build required"
    );
    ensure!(
        ufs_inject::fsck(&base_root)
            .map_err(anyhow::Error::msg)?
            .clean_after,
        "base UFS is not clean"
    );
    let mut before = BTreeMap::new();
    inventory(&base_root, "/", &mut before)?;
    fs::DirBuilder::new().mode(0o700).create(&output)?;
    for name in ["bootstrap.img", "root.img"] {
        private_image_copy(&base.join(name), &output.join(name))?;
    }
    let arch = Arch::X86_64;
    ensure!(
        profile.image.release && boot.initfs.release,
        "image-update requires release profiles; full build required"
    );
    crate::addons::ensure_tls_ca_bundle(&root, &profile)?;
    crate::addons::ensure_tls_ca_bundle(&root, &boot)?;
    let mut boot_files = BTreeMap::new();
    if kernel_changed {
        let code = build::run(&workspace, Component::Kernel, arch, true, &[], false)?;
        ensure!(code == 0, "kernel build failed with exit code {code}");
        let kernel = build::profile_artifact_path(&root, arch, Component::Kernel, true);
        build::verify_artifact_profile(&kernel, true)?;
        build::verify_release_kernel(&root, &kernel, profile_name)?;
        boot_files.insert("/raven/kernel.elf".into(), fs::read(kernel)?);
    }
    if loader_changed {
        let code = build::run(&workspace, Component::Loader, arch, true, &[], false)?;
        ensure!(code == 0, "loader build failed with exit code {code}");
        let loader = build::profile_artifact_path(&root, arch, Component::Loader, true);
        build::verify_artifact_profile(&loader, true)?;
        boot_files.insert("/EFI/BOOT/BOOTX64.EFI".into(), fs::read(loader)?);
    }
    let mut runtime_sources: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut runtime_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    if libc_runtime_changed {
        let out = root.join("build").join(arch.as_str());
        let args = vec![
            "--arch".to_string(),
            arch.as_str().to_string(),
            "--out".to_string(),
            out.display().to_string(),
        ];
        if !crate::initfs::libc_stamp_current(&root, arch)
            || !crate::libc_link::dso_stamp_current(&root, arch.as_str())
        {
            ensure!(
                crate::libc_pack::run(&root, &args)? == 0,
                "libc-pack failed for incremental dynamic runtime"
            );
            ensure!(
                crate::libc_link::run(&root, &args)? == 0,
                "libc-link failed for incremental dynamic runtime"
            );
        }
        for (path, name) in [
            ("/usr/lib/libc.so.1", "libc.so.1"),
            ("/usr/libexec/ld-elf.so.1", "ld-elf.so.1"),
        ] {
            let host = out.join(name);
            ensure!(
                host.is_file(),
                "incremental dynamic runtime {name} was not staged"
            );
            let bytes = fs::read(&host)?;
            runtime_sources.insert(path.to_string(), host);
            runtime_files.insert(path.to_string(), bytes);
        }
    }
    if brush_changed {
        ensure!(
            crate::brush::build_for_arch(&root, arch)? == 0,
            "brush build failed for incremental update"
        );
    }
    // Existing build policy, including /init's static linkage; never run initfs/root mkfs or
    // full prerequisite builders here. The dynamic runtime is patched only when libc changes.
    crate::initfs::build_profile_programs(&workspace, arch, &selected, true)?;
    crate::initfs::build_profile_programs(&workspace, arch, &selected_boot, true)?;
    let build_seconds = started.elapsed().as_secs_f64();
    let candidate = root_image(&output.join("root.img"))?;
    let mut changed_paths = BTreeSet::new();
    let mut root_file_changes = BTreeSet::new();
    let mut root_metadata_changes = BTreeSet::new();
    let mut expected_root = BTreeMap::new();
    for program in &selected.initfs.programs {
        let old = before
            .get(&program.path)
            .context("installed program absent from base")?;
        ensure!(
            old.kind == "file" && old.mode == u16::try_from(program.mode)?,
            "{}: base mode/type differs from profile; full build required",
            program.path
        );
        let host = build::artifact_path(&root, arch, Component::User, &program.package);
        let bytes = fs::read(&host)?;
        if profile.initfs.dynamic {
            crate::initfs::require_dynamic_application(arch, &program.path, &bytes)?;
        }
        if digest(&bytes) == old.sha256 {
            continue;
        }
        let report = ufs_inject::put(
            &candidate,
            &host,
            &program.path,
            &ufs_inject::PutOptions {
                mode: Some(old.mode),
                uid: Some(old.uid),
                gid: Some(old.gid),
                mtime: Some(ufs_inject::Timespec {
                    sec: old.mtime_sec,
                    nsec: old.mtime_nsec,
                }),
                parents: false,
            },
        )
        .map_err(anyhow::Error::msg)?;
        ensure!(
            report.replaced && report.report.clean_after,
            "replacement/check failed"
        );
        ensure!(
            ufs_inject::cat(&candidate, &program.path).map_err(anyhow::Error::msg)? == bytes,
            "UFS readback mismatch"
        );
        changed_paths.insert(program.path.clone());
        let mut expected = old.clone();
        expected.sha256 = digest(&bytes);
        expected_root.insert(program.path.clone(), expected);
    }
    let mut runtime_changes = BTreeSet::new();
    for (path, bytes) in &runtime_files {
        let old = before
            .get(path)
            .with_context(|| format!("{path}: dynamic runtime absent from base"))?;
        ensure!(
            old.kind == "file",
            "{path}: dynamic runtime entry is not a file"
        );
        if digest(bytes) == old.sha256 {
            continue;
        }
        let source = runtime_sources
            .get(path)
            .with_context(|| format!("{path}: dynamic runtime source missing"))?;
        let report = ufs_inject::put(
            &candidate,
            source,
            path,
            &ufs_inject::PutOptions {
                mode: Some(old.mode),
                uid: Some(old.uid),
                gid: Some(old.gid),
                mtime: Some(ufs_inject::Timespec {
                    sec: old.mtime_sec,
                    nsec: old.mtime_nsec,
                }),
                parents: false,
            },
        )
        .map_err(anyhow::Error::msg)?;
        ensure!(
            report.replaced && report.report.clean_after,
            "{path}: dynamic runtime replacement/check failed"
        );
        ensure!(
            ufs_inject::cat(&candidate, path).map_err(anyhow::Error::msg)? == *bytes,
            "{path}: dynamic runtime UFS readback mismatch"
        );
        let mut expected = old.clone();
        expected.sha256 = digest(bytes);
        expected_root.insert(path.clone(), expected);
        runtime_changes.insert(path.clone());
    }
    let mut metadata_updates: Vec<(String, ufs_inject::SetAttrOptions)> = Vec::new();
    for (path, (new, content_candidate, metadata_changed)) in &root_file_updates {
        let old = before
            .get(path)
            .with_context(|| format!("{path}: root file absent from base"))?;
        ensure!(
            old.kind == "file",
            "{path}: root file entry collides with a non-file; full build required"
        );
        let new_mode = u16::try_from(new.mode & 0o7777)?;
        let mut expected = old.clone();
        if *content_candidate {
            let source = crate::initfs::source_path(&root, arch, &new.src);
            let bytes = fs::read(&source).with_context(|| {
                format!("{path}: cannot read rootfs source {}", source.display())
            })?;
            if digest(&bytes) != old.sha256 {
                let report = ufs_inject::put(
                    &candidate,
                    &source,
                    path,
                    &ufs_inject::PutOptions {
                        mode: Some(old.mode),
                        uid: Some(old.uid),
                        gid: Some(old.gid),
                        mtime: Some(ufs_inject::Timespec {
                            sec: old.mtime_sec,
                            nsec: old.mtime_nsec,
                        }),
                        parents: false,
                    },
                )
                .map_err(anyhow::Error::msg)?;
                ensure!(
                    report.replaced && report.report.clean_after,
                    "{path}: replacement/check failed"
                );
                ensure!(
                    ufs_inject::cat(&candidate, path).map_err(anyhow::Error::msg)? == bytes,
                    "{path}: UFS readback mismatch"
                );
                root_file_changes.insert(path.clone());
                expected.sha256 = digest(&bytes);
            }
        }
        if *metadata_changed {
            let mut options = ufs_inject::SetAttrOptions {
                mode: None,
                uid: None,
                gid: None,
                mtime: None,
            };
            if new_mode != old.mode {
                options.mode = Some(new_mode);
                expected.mode = new_mode;
            }
            if new.uid != old.uid {
                options.uid = Some(new.uid);
                expected.uid = new.uid;
            }
            if new.gid != old.gid {
                options.gid = Some(new.gid);
                expected.gid = new.gid;
            }
            if options.mode.is_some() || options.uid.is_some() || options.gid.is_some() {
                metadata_updates.push((path.clone(), options));
                root_metadata_changes.insert(path.clone());
            }
        }
        if expected != *old {
            expected_root.insert(path.clone(), expected);
        }
    }
    for (path, directory) in &root_dir_updates {
        let old = before
            .get(path)
            .with_context(|| format!("{path}: directory absent from base"))?;
        ensure!(
            old.kind == "directory",
            "{path}: directory entry collides with a non-directory; full build required"
        );
        let new_mode = u16::try_from(directory.mode & 0o7777)?;
        let mut options = ufs_inject::SetAttrOptions {
            mode: None,
            uid: None,
            gid: None,
            mtime: None,
        };
        let mut expected = old.clone();
        if new_mode != old.mode {
            options.mode = Some(new_mode);
            expected.mode = new_mode;
        }
        if directory.uid != old.uid {
            options.uid = Some(directory.uid);
            expected.uid = directory.uid;
        }
        if directory.gid != old.gid {
            options.gid = Some(directory.gid);
            expected.gid = directory.gid;
        }
        if options.mode.is_some() || options.uid.is_some() || options.gid.is_some() {
            metadata_updates.push((path.clone(), options));
            root_metadata_changes.insert(path.clone());
            expected_root.insert(path.clone(), expected);
        }
    }
    if !metadata_updates.is_empty() {
        ufs_inject::setattr_many(&candidate, &metadata_updates).map_err(anyhow::Error::msg)?;
    }
    let mut added_directories = BTreeSet::new();
    let mut added_directory_metadata: BTreeMap<String, (u16, u32, u32)> = BTreeMap::new();
    let mut touched_parents = BTreeSet::new();
    let mut directory_additions: Vec<_> = root_dir_additions.iter().collect();
    directory_additions.sort_by_key(|(path, _)| path.matches('/').count());
    for (path, directory) in directory_additions {
        ensure!(
            !before.contains_key(path),
            "{path}: added directory already exists in base; full build required"
        );
        let parent = path
            .rsplit_once('/')
            .map(|(parent, _)| if parent.is_empty() { "/" } else { parent })
            .context("added directory path is malformed")?;
        let parent_exists = before
            .get(parent)
            .is_some_and(|record| record.kind == "directory")
            || root_dir_additions.contains_key(parent);
        ensure!(
            parent_exists,
            "{path}: parent directory `{parent}` is not present or declared; full build required"
        );
        let mode = u16::try_from(directory.mode & 0o7777)?;
        ufs_inject::mkdir(
            &candidate,
            path,
            &ufs_inject::MkdirOptions {
                mode: Some(mode),
                uid: Some(directory.uid),
                gid: Some(directory.gid),
                mtime: None,
                parents: false,
            },
        )
        .map_err(anyhow::Error::msg)?;
        if before
            .get(parent)
            .is_some_and(|record| record.kind == "directory")
        {
            touched_parents.insert(parent.to_string());
        }
        added_directories.insert(path.clone());
        added_directory_metadata.insert(path.clone(), (mode, directory.uid, directory.gid));
    }
    let mut added_files: BTreeSet<String> = BTreeSet::new();
    let mut added_file_metadata: BTreeMap<String, (u16, u32, u32, String)> = BTreeMap::new();
    for (path, file) in &root_file_additions {
        ensure!(
            !before.contains_key(path),
            "{path}: added file already exists in base; full build required"
        );
        let parent = path
            .rsplit_once('/')
            .map(|(parent, _)| if parent.is_empty() { "/" } else { parent })
            .context("added file path is malformed")?;
        let parent_exists = before
            .get(parent)
            .is_some_and(|record| record.kind == "directory")
            || added_directories.contains(parent);
        ensure!(
            parent_exists,
            "{path}: parent directory `{parent}` is not present or declared; full build required"
        );
        let source = crate::initfs::source_path(&root, arch, &file.src);
        let bytes = fs::read(&source).with_context(|| {
            format!(
                "{path}: cannot read added rootfs source {}",
                source.display()
            )
        })?;
        ensure!(
            !bytes.starts_with(b"\x7fELF"),
            "{path}: adding an executable file requires full build"
        );
        let mode = u16::try_from(file.mode & 0o7777)?;
        let report = ufs_inject::put(
            &candidate,
            &source,
            path,
            &ufs_inject::PutOptions {
                mode: Some(mode),
                uid: Some(file.uid),
                gid: Some(file.gid),
                mtime: None,
                parents: false,
            },
        )
        .map_err(anyhow::Error::msg)?;
        ensure!(
            !report.replaced && report.report.clean_after,
            "{path}: added root file creation/check failed"
        );
        ensure!(
            ufs_inject::cat(&candidate, path).map_err(anyhow::Error::msg)? == bytes,
            "{path}: added root file UFS readback mismatch"
        );
        if before
            .get(parent)
            .is_some_and(|record| record.kind == "directory")
        {
            touched_parents.insert(parent.to_string());
        }
        added_files.insert(path.clone());
        added_file_metadata.insert(path.clone(), (mode, file.uid, file.gid, digest(&bytes)));
    }
    let parent_mtime_updates: Vec<(String, ufs_inject::SetAttrOptions)> = touched_parents
        .into_iter()
        .filter_map(|path| {
            let record = before.get(&path)?;
            Some((
                path,
                ufs_inject::SetAttrOptions {
                    mode: None,
                    uid: None,
                    gid: None,
                    mtime: Some(ufs_inject::Timespec {
                        sec: record.mtime_sec,
                        nsec: record.mtime_nsec,
                    }),
                },
            ))
        })
        .collect();
    if !parent_mtime_updates.is_empty() {
        ufs_inject::setattr_many(&candidate, &parent_mtime_updates).map_err(anyhow::Error::msg)?;
    }
    let mut replacements = BTreeMap::new();
    let mut initfs_modes = BTreeMap::new();
    let mut initfs_additions = BTreeMap::new();
    for (path, bytes) in &runtime_files {
        replacements.insert(path.clone(), bytes.clone());
    }
    for program in &selected_boot.initfs.programs {
        let data = fs::read(build::artifact_path(
            &root,
            arch,
            Component::User,
            &program.package,
        ))?;
        if boot.initfs.dynamic {
            crate::initfs::require_dynamic_application(arch, &program.path, &data)?;
        }
        replacements.insert(program.path.clone(), data);
    }
    for (path, (new, addition)) in &boot_file_updates {
        let source = crate::initfs::source_path(&root, arch, &new.src);
        let bytes = fs::read(&source)
            .with_context(|| format!("{path}: cannot read boot source {}", source.display()))?;
        let new_mode = new.mode & 0o7777;
        if *addition {
            initfs_additions.insert(path.clone(), (bytes, new_mode));
        } else {
            replacements.insert(path.clone(), bytes);
            if let Some(old) = old_boot_files.get(path)
                && (old.mode & 0o7777) != new_mode
            {
                initfs_modes.insert(path.clone(), new_mode);
            }
        }
    }
    let boot_update = patch_bootstrap(
        &output.join("bootstrap.img"),
        &replacements,
        &initfs_modes,
        &initfs_additions,
        &boot_files,
    )?;
    let boot_changed: Vec<_> = boot_update
        .initfs_after
        .iter()
        .filter(|(path, new)| boot_update.initfs_before.get(*path) != Some(*new))
        .map(|(path, _)| path)
        .collect();
    let mut after = BTreeMap::new();
    inventory(&candidate, "/", &mut after)?;
    let expected_keys: BTreeSet<String> = before
        .keys()
        .cloned()
        .chain(added_files.iter().cloned())
        .chain(added_directories.iter().cloned())
        .collect();
    ensure!(
        after.keys().eq(expected_keys.iter()),
        "root namespace changed"
    );
    for (path, old) in &before {
        let new = &after[path];
        if let Some(expected) = expected_root.get(path) {
            ensure!(
                *new == *expected,
                "{path}: replacement or metadata changed unexpectedly"
            );
        } else {
            ensure!(old == new, "{path}: untouched file or metadata changed");
        }
    }
    for (path, (mode, uid, gid, sha256)) in &added_file_metadata {
        let new = after
            .get(path)
            .with_context(|| format!("{path}: added root file missing after update"))?;
        ensure!(
            new.kind == "file"
                && new.mode == *mode
                && new.uid == *uid
                && new.gid == *gid
                && new.sha256 == *sha256,
            "{path}: added root file metadata/content mismatch"
        );
    }
    for (path, (mode, uid, gid)) in &added_directory_metadata {
        let new = after
            .get(path)
            .with_context(|| format!("{path}: added root directory missing after update"))?;
        ensure!(
            new.kind == "directory" && new.mode == *mode && new.uid == *uid && new.gid == *gid,
            "{path}: added root directory metadata mismatch"
        );
    }
    ensure!(
        ufs_inject::fsck(&candidate)
            .map_err(anyhow::Error::msg)?
            .clean_after,
        "candidate UFS is not clean"
    );
    for (name, hash) in &hashes {
        ensure!(
            &file_digest(&base.join(name))? == hash,
            "BASE MODIFIED: {name}"
        );
    }
    ensure!(
        git(&root, &["rev-parse", "HEAD"])? == head && !crate::repo::head_info(&root)?.dirty,
        "source changed during update; candidate is not publishable"
    );
    fs::write(
        output.join("root-before.json"),
        serde_json::to_vec_pretty(&before)?,
    )?;
    fs::write(output.join("BASE-SOURCE"), &source)?;
    if base.join("UPDATE.json").is_file() {
        fs::copy(base.join("UPDATE.json"), output.join("BASE-UPDATE.json"))?;
    }
    fs::write(
        output.join("root-after.json"),
        serde_json::to_vec_pretty(&after)?,
    )?;
    fs::write(
        output.join("boot-before.json"),
        serde_json::to_vec_pretty(&boot_update.initfs_before)?,
    )?;
    fs::write(
        output.join("boot-after.json"),
        serde_json::to_vec_pretty(&boot_update.initfs_after)?,
    )?;
    fs::write(
        output.join("UPDATE.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "base_commit": base_commit, "previous_update": previous, "update_commit": head,
            "base_hashes": hashes, "root_programs": changed_paths,
            "root_files": root_file_changes,
            "root_file_additions": added_files,
            "root_directory_additions": added_directories,
            "root_metadata": root_metadata_changes,
            "dynamic_runtime": runtime_changes,
            "feature_changed_programs": feature_changed_packages,
            "brush": if brush_changed { "updated" } else { "unchanged" },
            "unapplied_profile_files": inactive_profile_changed,
            "bootstrap_programs": boot_changed,
            "boot_files": boot_update.changed_files,
            "build_and_copy_seconds": build_seconds, "total_seconds": started.elapsed().as_secs_f64(),
            "kernel": if kernel_changed { "updated" } else { "unchanged" },
            "loader": if loader_changed { "updated" } else { "unchanged" },
            "kernel_commit": kernel_commit,
            "loader_commit": loader_commit,
            "mkfs": false, "qualified": false,
        }))?,
    )?;
    let inherited_source = source
        .lines()
        .filter(|line| {
            !line.starts_with("update_commit=")
                && !line.starts_with("kernel_commit=")
                && !line.starts_with("loader_commit=")
        })
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(
        output.join("SOURCE"),
        format!(
            "{inherited_source}\nupdate_commit={head}\nkernel_commit={kernel_commit}\nloader_commit={loader_commit}\n"
        ),
    )?;
    let mut sums = String::new();
    for name in ["bootstrap.img", "root.img"] {
        sums.push_str(&format!("{}  {name}\n", file_digest(&output.join(name))?));
    }
    fs::write(output.join("SHA256SUMS"), sums)?;
    println!(
        "candidate={} elapsed={:.3}s (not guest-qualified)",
        output.display(),
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

#[cfg(test)]
#[path = "image_update_ut.rs"]
mod tests;
