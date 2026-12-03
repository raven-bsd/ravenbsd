// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Tests for the per-package source layout.

use super::*;
use crate::world::World;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

const WORLD: &str = r#"
schema = 1
freeze = "frozen"
[[package]]
n = 25
name = "zlib"
tier = 1
build = "cf"
version = "1.3.1"
url = "https://example.invalid/zlib-1.3.1.tar.gz"
sha256 = "SHA"
tarball = "zlib-1.3.1.tar.gz"
stresses = "stdio"
"#;

fn scratch() -> PathBuf {
    let id = NEXT.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!("k600-layout-{}-{id}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("scratch");
    root
}

fn package(sha: &str) -> Package {
    let world = World::parse(&WORLD.replace("SHA", sha)).expect("world");
    world.package("zlib").cloned().expect("zlib")
}

fn fixture(root: &Path, sha: &str, licence: &str) {
    let dir = root.join("zlib");
    fs::create_dir_all(&dir).expect("dir");
    fs::write(dir.join("zlib-1.3.1.tar.gz"), b"pristine archive").expect("archive");
    let record = format!(
        "name = \"zlib\"\nversion = \"1.3.1\"\nurl = \"https://example.invalid/zlib-1.3.1.tar.gz\"\nlicense = \"{licence}\"\nsha256 = \"{sha}\"\nbuild = \"cf\"\n"
    );
    fs::write(dir.join(METADATA), record).expect("metadata");
    fs::write(dir.join(SUMS), format!("{sha}  zlib-1.3.1.tar.gz\n")).expect("sums");
}

#[test]
fn resolves_a_valid_layout() {
    let root = scratch();
    let sha = tarball::file_sha256(&{
        let archive = root.join("seed");
        fs::write(&archive, b"pristine archive").expect("seed");
        archive
    })
    .expect("digest");
    let _ = fs::remove_file(root.join("seed"));
    fixture(&root, &sha, "Zlib");
    let source = resolve(&root, &package(&sha)).expect("valid layout");
    assert_eq!(source.metadata.name, "zlib");
    assert_eq!(source.metadata.license, "Zlib");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_missing_directory_is_an_error() {
    let root = scratch();
    let error = resolve(&root, &package("00")).expect_err("missing dir");
    assert!(error.to_string().contains("missing package directory"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_extra_overlay_is_verified_against_the_sums_file() {
    let root = scratch();
    fixture(&root, "SHA", "BSD-3-Clause");
    let dir = root.join("zlib");
    fs::write(dir.join("overlay.tar.gz"), b"overlay").expect("overlay");
    let digest = tarball::file_sha256(&dir.join("overlay.tar.gz")).expect("sha");
    let mut sums = fs::read_to_string(dir.join(SUMS)).expect("sums");
    sums.push_str(&format!("{digest}  overlay.tar.gz\n"));
    fs::write(dir.join(SUMS), sums).expect("sums");
    assert_eq!(
        resolve_extra(&dir, "overlay.tar.gz").expect("overlay"),
        dir.join("overlay.tar.gz")
    );
    fs::write(dir.join("unlisted.tar.gz"), b"unlisted").expect("unlisted");
    assert!(resolve_extra(&dir, "unlisted.tar.gz").is_err());
}

#[test]
fn a_missing_archive_is_an_error() {
    let root = scratch();
    fixture(&root, "00", "Zlib");
    fs::remove_file(root.join("zlib/zlib-1.3.1.tar.gz")).expect("remove archive");
    let error = resolve(&root, &package("00")).expect_err("missing archive");
    assert!(error.to_string().contains("missing package archive"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_missing_metadata_record_is_an_error() {
    let root = scratch();
    fixture(&root, "00", "Zlib");
    fs::remove_file(root.join("zlib/package.toml")).expect("remove metadata");
    let error = resolve(&root, &package("00")).expect_err("missing metadata");
    assert!(error.to_string().contains("missing metadata record"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_missing_licence_is_an_error() {
    let root = scratch();
    fixture(&root, "00", "");
    let error = resolve(&root, &package("00")).expect_err("missing licence");
    assert!(error.to_string().contains("no licence"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_hash_mismatch_is_an_error() {
    let root = scratch();
    fixture(&root, "deadbeef", "Zlib");
    let error = resolve(&root, &package("deadbeef")).expect_err("hash mismatch");
    assert!(error.to_string().contains("sha256 mismatch"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_checksum_file_that_does_not_list_the_archive_is_an_error() {
    let root = scratch();
    let archive = root.join("seed");
    fs::write(&archive, b"pristine archive").expect("seed");
    let sha = tarball::file_sha256(&archive).expect("digest");
    let _ = fs::remove_file(&archive);
    fixture(&root, &sha, "Zlib");
    fs::write(root.join("zlib/SHA256SUMS"), b"00  other.tar.gz\n").expect("sums");
    let error = resolve(&root, &package(&sha)).expect_err("sums mismatch");
    assert!(error.to_string().contains("does not list"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn install_from_source_writes_a_verified_layout() {
    let root = scratch();
    let source = root.join("source");
    fs::create_dir_all(&source).expect("source");
    fs::write(source.join("zlib-1.3.1.tar.gz"), b"pristine archive").expect("archive");
    let sha = tarball::file_sha256(&source.join("zlib-1.3.1.tar.gz")).expect("digest");
    let packages = root.join("ravenbsd-packages");
    let installed =
        install_from_source(&packages, &package(&sha), &source, "Zlib").expect("installed layout");
    assert_eq!(installed.metadata.license, "Zlib");
    assert_eq!(
        resolve(&packages, &package(&sha))
            .expect("resolve")
            .metadata
            .version,
        "1.3.1"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn install_from_source_rejects_a_bad_hash() {
    let root = scratch();
    let source = root.join("source");
    fs::create_dir_all(&source).expect("source");
    fs::write(source.join("zlib-1.3.1.tar.gz"), b"different archive").expect("archive");
    let error = install_from_source(
        &root.join("ravenbsd-packages"),
        &package("deadbeef"),
        &source,
        "Zlib",
    )
    .expect_err("bad hash");
    assert!(error.to_string().contains("sha256 mismatch"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn install_from_source_requires_a_licence() {
    let root = scratch();
    let source = root.join("source");
    fs::create_dir_all(&source).expect("source");
    fs::write(source.join("zlib-1.3.1.tar.gz"), b"pristine archive").expect("archive");
    let sha = tarball::file_sha256(&source.join("zlib-1.3.1.tar.gz")).expect("digest");
    let error = install_from_source(&root.join("ravenbsd-packages"), &package(&sha), &source, "")
        .expect_err("missing licence");
    assert!(error.to_string().contains("no licence"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_licence_table_is_loaded() {
    let root = scratch();
    let path = root.join("licenses.toml");
    fs::write(&path, "[licenses]\nzlib = \"Zlib\"\n").expect("licences");
    let table = licenses(&path).expect("table");
    assert_eq!(table.get("zlib").map(String::as_str), Some("Zlib"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_release_installs_and_resolves() {
    let root = scratch();
    let source = root.join("source");
    fs::create_dir_all(&source).expect("source");
    fs::write(source.join("zlib-1.3.1.tar.gz"), b"pristine archive").expect("archive");
    let path = root.join("releases.toml");
    fs::write(
        &path,
        "[[release]]\nname = \"zlib\"\nversion = \"1.3.1\"\nurl = \"https://example.invalid/zlib-1.3.1.tar.gz\"\nlicense = \"Zlib\"\ntarball = \"zlib-1.3.1.tar.gz\"\nbuild = \"cf\"\n",
    )
    .expect("releases");
    let releases = releases(&path).expect("parsed");
    let release = releases.get("zlib").expect("zlib");
    let packages = root.join("ravenbsd-packages");
    let sha = install_release(&packages, release, &source).expect("installed");
    assert_eq!(sha.len(), 64);
    let resolved = resolve(&packages, &package(&sha)).expect("resolved");
    assert_eq!(resolved.metadata.license, "Zlib");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_release_without_a_licence_is_an_error() {
    let root = scratch();
    let release = Release {
        name: "zlib".to_string(),
        version: "1.3.1".to_string(),
        url: "https://example.invalid".to_string(),
        license: String::new(),
        tarball: "zlib-1.3.1.tar.gz".to_string(),
        build: "cf".to_string(),
        sha256: None,
    };
    let error = install_release(&root, &release, &root).expect_err("no licence");
    assert!(error.to_string().contains("no licence"));
    let _ = fs::remove_dir_all(&root);
}
