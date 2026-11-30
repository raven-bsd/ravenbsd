// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Per-package source layout under the workspace sibling `ravenbsd-packages/`.
//!
//! Each package is one directory named after the row: the pristine archive, a `SHA256SUMS`
//! file and a `package.toml` metadata record (name, version, upstream URL, licence, SHA-256 and
//! build key). The layout is read-only for `check`/`build`; only the separate `fetch` step
//! writes it. A missing directory, archive, metadata record or a hash mismatch is an error.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::tarball;
use crate::world::{PLACEHOLDER, Package};

/// Metadata file name inside one package directory.
pub const METADATA: &str = "package.toml";
/// Checksum file name inside one package directory.
pub const SUMS: &str = "SHA256SUMS";

/// The per-package source record.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Metadata {
    /// Package name (the directory name).
    pub name: String,
    /// Frozen upstream version.
    pub version: String,
    /// Official source URL.
    pub url: String,
    /// SPDX licence identifier.
    pub license: String,
    /// SHA-256 of the archive.
    pub sha256: String,
    /// Build key (`ac`, `mk`, `cf`, `cm`, `kc`).
    pub build: String,
}

/// A resolved, verified package source.
#[derive(Clone, Debug)]
pub struct Source {
    /// The package directory.
    pub directory: PathBuf,
    /// The verified archive.
    pub archive: PathBuf,
    /// The metadata record.
    pub metadata: Metadata,
}

/// Resolve one package under `packages/<name>/` and verify metadata, archive and checksum.
///
/// # Errors
/// Missing directory, archive, metadata or `SHA256SUMS`; a malformed record; a name, version or
/// SHA-256 that differs from the world row; a checksum that differs from `SHA256SUMS`.
pub fn resolve(packages: &Path, package: &Package) -> Result<Source> {
    let directory = packages.join(&package.name);
    if !directory.is_dir() {
        bail!("missing package directory: {}", directory.display());
    }
    let metadata_path = directory.join(METADATA);
    if !metadata_path.is_file() {
        bail!("missing metadata record: {}", metadata_path.display());
    }
    let text = fs::read_to_string(&metadata_path)
        .with_context(|| format!("cannot read {}", metadata_path.display()))?;
    let metadata: Metadata = toml::from_str(&text)
        .with_context(|| format!("cannot parse {}", metadata_path.display()))?;
    if metadata.name != package.name {
        bail!(
            "metadata name `{}` does not match package `{}`",
            metadata.name,
            package.name
        );
    }
    if metadata.build != package.build {
        bail!(
            "metadata build key `{}` does not match `{}` for {}",
            metadata.build,
            package.build,
            package.name
        );
    }
    if metadata.license.trim().is_empty() {
        bail!(
            "metadata record has no licence: {}",
            metadata_path.display()
        );
    }
    if package.version != PLACEHOLDER && metadata.version != package.version {
        bail!(
            "metadata version `{}` does not match frozen `{}` for {}",
            metadata.version,
            package.version,
            package.name
        );
    }
    if package.sha256 != PLACEHOLDER && !metadata.sha256.eq_ignore_ascii_case(&package.sha256) {
        bail!(
            "metadata sha256 does not match the frozen world row for {}",
            package.name
        );
    }
    let archive = directory.join(&package.tarball);
    if !archive.is_file() {
        bail!("missing package archive: {}", archive.display());
    }
    let digest = tarball::file_sha256(&archive)?;
    if !digest.eq_ignore_ascii_case(&metadata.sha256) {
        bail!(
            "sha256 mismatch for {}: metadata {}, archive {digest}",
            package.name,
            metadata.sha256
        );
    }
    let sums = directory.join(SUMS);
    if !sums.is_file() {
        bail!("missing checksum file: {}", sums.display());
    }
    let listed = fs::read_to_string(&sums)
        .with_context(|| format!("cannot read {}", sums.display()))?
        .lines()
        .any(|line| {
            let mut fields = line.split_whitespace();
            match (fields.next(), fields.next()) {
                (Some(hash), Some(name)) => {
                    hash.eq_ignore_ascii_case(&digest)
                        && name.trim_start_matches('*') == package.tarball
                }
                _ => false,
            }
        });
    if !listed {
        bail!(
            "{} does not list the verified archive for {}",
            sums.display(),
            package.name
        );
    }
    Ok(Source {
        directory,
        archive,
        metadata,
    })
}

/// Resolve and verify an extra archive in one package directory (a build overlay).
///
/// # Errors
/// Missing file, unreadable `SHA256SUMS`, or a hash that is not listed for `name`.
pub fn resolve_extra(directory: &Path, name: &str) -> Result<PathBuf> {
    let path = directory.join(name);
    if !path.is_file() {
        bail!("missing package overlay: {}", path.display());
    }
    let digest = tarball::file_sha256(&path)?;
    let sums = directory.join(SUMS);
    if !sums.is_file() {
        bail!("missing checksum file: {}", sums.display());
    }
    let listed = fs::read_to_string(&sums)
        .with_context(|| format!("cannot read {}", sums.display()))?
        .lines()
        .any(|line| {
            let mut fields = line.split_whitespace();
            match (fields.next(), fields.next()) {
                (Some(hash), Some(listed)) => {
                    hash.eq_ignore_ascii_case(&digest) && listed.trim_start_matches('*') == name
                }
                _ => false,
            }
        });
    if !listed {
        bail!(
            "{} does not list the verified overlay {name}",
            sums.display()
        );
    }
    Ok(path)
}

/// Whether a row is a real package input the build path must verify.
#[must_use]
pub fn required(package: &Package, implemented: &[&str]) -> bool {
    !package.optional
        && package.version != PLACEHOLDER
        && implemented.contains(&package.build.as_str())
}

/// Load the owner-recorded licence table (`[licenses] name = "SPDX"`).
pub fn licenses(path: &Path) -> Result<std::collections::BTreeMap<String, String>> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("cannot read licence table {}", path.display()))?;
    #[derive(Deserialize)]
    struct Table {
        licenses: std::collections::BTreeMap<String, String>,
    }
    let table: Table =
        toml::from_str(&text).with_context(|| format!("cannot parse {}", path.display()))?;
    Ok(table.licenses)
}

/// One release in the fetch specification (no hash until the archive is verified).
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Release {
    /// Package name (the world row).
    pub name: String,
    /// Official upstream version.
    pub version: String,
    /// Official source URL.
    pub url: String,
    /// SPDX licence.
    pub license: String,
    /// Archive file name.
    pub tarball: String,
    /// Build key from the world row.
    pub build: String,
    /// Expected SHA-256 from the official index, when known; the download is verified against it.
    #[serde(default)]
    pub sha256: Option<String>,
}

/// Load a `[[release]]` table.
pub fn releases(path: &Path) -> Result<std::collections::BTreeMap<String, Release>> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("cannot read release table {}", path.display()))?;
    #[derive(Deserialize)]
    struct Table {
        release: Vec<Release>,
    }
    let table: Table =
        toml::from_str(&text).with_context(|| format!("cannot parse {}", path.display()))?;
    Ok(table
        .release
        .into_iter()
        .map(|release| (release.name.clone(), release))
        .collect())
}

/// Write one package directory from an official archive and return its verified SHA-256.
pub fn install_release(packages: &Path, release: &Release, source: &Path) -> Result<String> {
    if release.license.trim().is_empty() {
        bail!("no licence recorded for `{}`", release.name);
    }
    let archive = source.join(&release.tarball);
    if !archive.is_file() {
        bail!("missing source archive: {}", archive.display());
    }
    let digest = tarball::file_sha256(&archive)?;
    if let Some(expected) = &release.sha256
        && !digest.eq_ignore_ascii_case(expected)
    {
        bail!(
            "sha256 mismatch for {}: expected {expected}, got {digest}",
            release.name
        );
    }
    let directory = packages.join(&release.name);
    fs::create_dir_all(&directory)
        .with_context(|| format!("cannot create {}", directory.display()))?;
    let destination = directory.join(&release.tarball);
    if destination != archive {
        fs::copy(&archive, &destination)
            .with_context(|| format!("cannot copy {}", destination.display()))?;
    }
    let record = Metadata {
        name: release.name.clone(),
        version: release.version.clone(),
        url: release.url.clone(),
        license: release.license.clone(),
        sha256: digest.clone(),
        build: release.build.clone(),
    };
    let text = toml::to_string(&record).context("cannot serialise package metadata")?;
    fs::write(directory.join(METADATA), text)
        .with_context(|| format!("cannot write {}", directory.join(METADATA).display()))?;
    fs::write(
        directory.join(SUMS),
        format!("{digest}  {}\n", release.tarball),
    )
    .with_context(|| format!("cannot write {}", directory.join(SUMS).display()))?;
    Ok(digest)
}

/// Write one package directory from an already-downloaded official archive.
///
/// The archive's SHA-256 must equal the frozen world row; the caller supplies the licence from
/// the owner-recorded table. `resolve` then re-reads and verifies the written layout.
pub fn install_from_source(
    packages: &Path,
    package: &Package,
    source: &Path,
    license: &str,
) -> Result<Source> {
    if package.version == PLACEHOLDER
        || package.sha256 == PLACEHOLDER
        || package.tarball == PLACEHOLDER
        || package.url == PLACEHOLDER
    {
        bail!("package `{}` is not frozen", package.name);
    }
    if license.trim().is_empty() {
        bail!("no licence recorded for `{}`", package.name);
    }
    let archive = source.join(&package.tarball);
    if !archive.is_file() {
        bail!("missing source archive: {}", archive.display());
    }
    let digest = tarball::file_sha256(&archive)?;
    if !digest.eq_ignore_ascii_case(&package.sha256) {
        bail!(
            "sha256 mismatch for {}: expected {}, got {digest}",
            package.name,
            package.sha256
        );
    }
    let directory = packages.join(&package.name);
    fs::create_dir_all(&directory)
        .with_context(|| format!("cannot create {}", directory.display()))?;
    let destination = directory.join(&package.tarball);
    if destination != archive {
        fs::copy(&archive, &destination)
            .with_context(|| format!("cannot copy {}", destination.display()))?;
    }
    let record = Metadata {
        name: package.name.clone(),
        version: package.version.clone(),
        url: package.url.clone(),
        license: license.to_string(),
        sha256: package.sha256.clone(),
        build: package.build.clone(),
    };
    let text = toml::to_string(&record).context("cannot serialise package metadata")?;
    fs::write(directory.join(METADATA), text)
        .with_context(|| format!("cannot write {}", directory.join(METADATA).display()))?;
    fs::write(
        directory.join(SUMS),
        format!("{}  {}\n", package.sha256, package.tarball),
    )
    .with_context(|| format!("cannot write {}", directory.join(SUMS).display()))?;
    resolve(packages, package)
}

#[cfg(test)]
#[path = "packages_ut.rs"]
mod tests;
