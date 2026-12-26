// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use std::collections::{BTreeMap, BTreeSet};

struct Scratch(std::path::PathBuf);
impl Scratch {
    fn new() -> Self {
        let path = std::path::PathBuf::from("/tmp/opencode").join(format!(
            "image-update-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }
}

#[test]
fn shared_dependencies_expand_to_every_installed_consumer() {
    let dependencies = BTreeMap::from([
        ("su".into(), BTreeSet::from(["userdb".into(), "rt".into()])),
        (
            "passwd".into(),
            BTreeSet::from(["userdb".into(), "rt".into()]),
        ),
        ("userdb".into(), BTreeSet::from(["rt".into()])),
        ("unrelated".into(), BTreeSet::new()),
    ]);
    assert_eq!(
        dependency_closure(&dependencies, BTreeSet::from(["rt".into()])),
        BTreeSet::from(["rt".into(), "userdb".into(), "su".into(), "passwd".into()])
    );
    assert_eq!(
        dependency_closure(&dependencies, BTreeSet::from(["su".into()])),
        BTreeSet::from(["su".into()])
    );
}

#[test]
fn lockfile_changes_only_mark_the_workspace_consumer_for_workspace_dependency_edges() {
    let old = "version = 4\n\n[[package]]\nname = \"net\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"tool\"\nversion = \"0.1.0\"\n";
    let new = "version = 4\n\n[[package]]\nname = \"net\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"tool\"\nversion = \"0.1.0\"\ndependencies = [\n \"net\",\n]\n";
    let workspace = BTreeSet::from(["net".to_string(), "tool".to_string()]);
    assert_eq!(
        lockfile_changed_packages(old, new, &workspace),
        BTreeSet::from(["tool".to_string()])
    );
    let external =
        "version = 4\n\n[[package]]\nname = \"ext\"\nversion = \"1.0.0\"\nchecksum = \"a\"\n";
    let external_new =
        "version = 4\n\n[[package]]\nname = \"ext\"\nversion = \"1.0.0\"\nchecksum = \"b\"\n";
    assert_eq!(
        lockfile_changed_packages(external, external_new, &workspace),
        workspace
    );
}

#[test]
fn initfs_update_preserves_every_untouched_entry_and_metadata() {
    let mut builder = raven_initfs::InitfsBuilder::new().with_image_epoch(12345);
    builder
        .add_file_with_mtime("/usr/bin/su", b"old", 0o4755, 12000)
        .unwrap();
    builder
        .add_file_with_mtime("/etc/config", b"keep", 0o640, 11111)
        .unwrap();
    let original = builder.build();
    let updated = patch_initfs(
        &original,
        &BTreeMap::from([("/usr/bin/su".into(), b"new binary".to_vec())]),
        &BTreeMap::new(),
        &BTreeMap::new(),
    )
    .unwrap();
    let parsed = raven_initfs::Initfs::parse(&updated).unwrap();
    assert_eq!(parsed.image_epoch(), 12345);
    let su = parsed.get("/usr/bin/su").unwrap();
    assert_eq!(
        (su.data, su.mode, su.mtime),
        (b"new binary".as_slice(), 0o4755, 12000)
    );
    let config = parsed.get("/etc/config").unwrap();
    assert_eq!(
        (config.data, config.mode, config.mtime),
        (b"keep".as_slice(), 0o640, 11111)
    );
    assert!(
        patch_initfs(
            &original,
            &BTreeMap::from([("/absent".into(), vec![1])]),
            &BTreeMap::new(),
            &BTreeMap::new()
        )
        .is_err()
    );
    let added = patch_initfs(
        &original,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeMap::from([("/etc/new".into(), (b"new".to_vec(), 0o640))]),
    )
    .unwrap();
    let parsed = raven_initfs::Initfs::parse(&added).unwrap();
    assert_eq!(parsed.get("/etc/new").unwrap().data, b"new");
    assert_eq!(parsed.get("/etc/new").unwrap().mode, 0o640);
    assert_eq!(parsed.get("/etc/new").unwrap().mtime, 12345);
    let re_mode = patch_initfs(
        &original,
        &BTreeMap::new(),
        &BTreeMap::from([("/etc/config".into(), 0o600)]),
        &BTreeMap::new(),
    )
    .unwrap();
    let parsed = raven_initfs::Initfs::parse(&re_mode).unwrap();
    assert_eq!(parsed.get("/etc/config").unwrap().mode, 0o600);
    assert_eq!(parsed.get("/etc/config").unwrap().data, b"keep");
}

#[test]
fn inventory_covers_regular_files_directories_and_symlink_targets() {
    let scratch = Scratch::new();
    let staging = scratch.0.join("staging");
    fs::create_dir(&staging).unwrap();
    fs::write(staging.join("keep"), b"keep data").unwrap();
    std::os::unix::fs::symlink("keep", staging.join("link")).unwrap();
    let ufs = scratch.0.join("root.ufs");
    crate::rootfs::build_ufs_root(&staging, 4 * 1024 * 1024, &ufs).unwrap();
    let disk = scratch.0.join("root.img");
    crate::rootfs::build_root_disk(&ufs, &disk).unwrap();
    let image = root_image(&disk).unwrap();
    let mut records = BTreeMap::new();
    inventory(&image, "/", &mut records).unwrap();
    // mkfs::format_mount creates /lost+found before staging the payload.
    assert_eq!(
        records.keys().map(String::as_str).collect::<Vec<_>>(),
        ["/", "/keep", "/link", "/lost+found"]
    );
    assert_eq!(records["/"].kind, "directory");
    assert_eq!(records["/keep"].sha256, digest(b"keep data"));
    assert_eq!(records["/link"].sha256, digest(b"keep"));
    assert_eq!(records["/link"].kind, "symlink");
}

#[test]
fn real_fat_update_keeps_loader_kernel_boot_config_and_gpt_unchanged() {
    let scratch = Scratch::new();
    let path = scratch.0.join("bootstrap.img");
    let mut initfs = raven_initfs::InitfsBuilder::new().with_image_epoch(12345);
    initfs.add_file("/init", b"keep init", 0o755).unwrap();
    initfs.add_file("/usr/bin/su", b"old su", 0o4755).unwrap();
    let esp = crate::image::build_esp(
        "EFI/BOOT/BOOTX64.EFI",
        b"keep loader",
        b"keep kernel",
        &initfs.build(),
        b"keep boot config",
    )
    .unwrap();
    crate::image::write_image(&path, &crate::image::preflight_gpt().unwrap(), &esp).unwrap();
    let copy = scratch.0.join("candidate.img");
    fs::copy(&path, &copy).unwrap();
    let before = file_digest(&path).unwrap();
    patch_bootstrap(
        &copy,
        &BTreeMap::from([("/usr/bin/su".into(), b"new su".to_vec())]),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(file_digest(&path).unwrap(), before, "base image changed");
    assert_ne!(file_digest(&copy).unwrap(), before);
    verify_gpt(&copy, &crate::image::preflight_gpt().unwrap()).unwrap();
    let mut disk = File::open(&copy).unwrap();
    disk.seek(SeekFrom::Start(crate::image::ESP_START_LBA * SECTOR_SIZE))
        .unwrap();
    let mut esp = vec![0; usize::try_from(crate::image::ESP_SECTORS * SECTOR_SIZE).unwrap()];
    disk.read_exact(&mut esp).unwrap();
    let fat = FileSystem::new(Cursor::new(esp), FsOptions::new()).unwrap();
    let root = fat.root_dir();
    for (name, expected) in [
        ("EFI/BOOT/BOOTX64.EFI", b"keep loader".as_slice()),
        ("raven/kernel.elf", b"keep kernel"),
        ("raven/boot.toml", b"keep boot config"),
    ] {
        let mut data = Vec::new();
        root.open_file(name)
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        assert_eq!(data, expected);
    }
    let mut data = Vec::new();
    root.open_file("raven/initfs.img")
        .unwrap()
        .read_to_end(&mut data)
        .unwrap();
    let parsed = raven_initfs::Initfs::parse(&data).unwrap();
    assert_eq!(parsed.get("/init").unwrap().data, b"keep init");
    assert_eq!(parsed.get("/usr/bin/su").unwrap().data, b"new su");
    assert_eq!(parsed.get("/usr/bin/su").unwrap().mode, 0o4755);
}

#[test]
fn root_layout_guards_separate_metadata_files_from_structural_changes() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let profile = crate::profiles::Profile::load(root, "0.1.0-ufs").unwrap();
    assert!(profile_layout_matches(&profile, &profile));
    let mut changed = profile.clone();
    changed.boot.cmdline.push_str(" extra");
    assert!(!profile_layout_matches(&profile, &changed));
    let spec_path = crate::rootfs::spec_path(root, "0.1.0-ufs").unwrap();
    let spec = crate::rootfs::load_spec(&spec_path).unwrap();
    assert!(root_spec_layout_matches(&spec, &spec));
    let mut larger = spec.clone();
    larger.size += 4096;
    assert!(!root_spec_layout_matches(&spec, &larger));

    let mut features_changed = profile.clone();
    let program = features_changed
        .initfs
        .programs
        .iter_mut()
        .find(|program| program.path == "/usr/bin/curl")
        .unwrap();
    program.features = vec!["other".into()];
    assert!(
        profile_layout_matches(&profile, &features_changed),
        "feature changes are eligible for incremental rebuilds"
    );
    let mut changed_features = BTreeSet::new();
    changed_program_features(&profile, &features_changed, &mut changed_features);
    assert!(changed_features.contains("curl"));

    let mut moved = profile.clone();
    moved.initfs.programs[1].path = "/usr/bin/moved".into();
    assert!(!profile_layout_matches(&profile, &moved));
}

#[test]
fn shared_source_includes_expand_to_the_including_package() {
    let scratch = Scratch::new();
    let shared = scratch.0.join("kernel/shared.rs");
    let package = scratch.0.join("crates/scheme/src");
    fs::create_dir_all(shared.parent().unwrap()).unwrap();
    fs::create_dir_all(&package).unwrap();
    fs::write(&shared, "pub const VALUE: u32 = 1;\n").unwrap();
    fs::write(
        package.join("lib.rs"),
        "#[path = \"../../../kernel/shared.rs\"]\nmod shared;\n",
    )
    .unwrap();
    let references = package_references(&scratch.0, Path::new("crates/scheme")).unwrap();
    assert!(references.contains(&fs::canonicalize(shared).unwrap()));
}

#[test]
fn real_boot_artifact_update_replaces_kernel_and_preserves_other_fat_files_and_metadata() {
    let scratch = Scratch::new();
    let path = scratch.0.join("bootstrap.img");
    let mut initfs = raven_initfs::InitfsBuilder::new().with_image_epoch(12345);
    initfs.add_file("/init", b"keep init", 0o755).unwrap();
    let esp = crate::image::build_esp(
        "EFI/BOOT/BOOTX64.EFI",
        b"keep loader",
        b"old kernel",
        &initfs.build(),
        b"keep boot config",
    )
    .unwrap();
    crate::image::write_image(&path, &crate::image::preflight_gpt().unwrap(), &esp).unwrap();
    let copy = scratch.0.join("candidate.img");
    fs::copy(&path, &copy).unwrap();
    let before = file_digest(&path).unwrap();
    let update = patch_bootstrap(
        &copy,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeMap::from([("/raven/kernel.elf".into(), b"new kernel".to_vec())]),
    )
    .unwrap();
    assert_eq!(update.changed_files.len(), 1);
    assert_eq!(update.changed_files[0].path, "/raven/kernel.elf");
    assert_eq!(file_digest(&path).unwrap(), before);
    let mut disk = File::open(&copy).unwrap();
    disk.seek(SeekFrom::Start(crate::image::ESP_START_LBA * SECTOR_SIZE))
        .unwrap();
    let mut esp = vec![0; usize::try_from(crate::image::ESP_SECTORS * SECTOR_SIZE).unwrap()];
    disk.read_exact(&mut esp).unwrap();
    let fat = FileSystem::new(Cursor::new(esp), FsOptions::new()).unwrap();
    let root = fat.root_dir();
    for (name, expected) in [
        ("EFI/BOOT/BOOTX64.EFI", b"keep loader".as_slice()),
        ("raven/kernel.elf", b"new kernel"),
        ("raven/boot.toml", b"keep boot config"),
    ] {
        let mut data = Vec::new();
        root.open_file(name)
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        assert_eq!(data, expected);
    }
    let mut data = Vec::new();
    root.open_file("raven/initfs.img")
        .unwrap()
        .read_to_end(&mut data)
        .unwrap();
    assert_eq!(
        raven_initfs::Initfs::parse(&data)
            .unwrap()
            .get("/init")
            .unwrap()
            .data,
        b"keep init"
    );
}

#[test]
fn component_provenance_survives_userland_only_updates_without_relabelling() {
    let base = "6057dc06de715acd13960e14132f36cd1c524037";
    let previous = "8bae5184c46a8b5b811f8d5e3ab0688a75852ad4";
    let update = serde_json::json!({ "kernel": "updated", "loader": "unchanged" });
    assert_eq!(
        base_component_commit("", Some(&update), base, previous, "kernel").unwrap(),
        previous
    );
    assert_eq!(
        base_component_commit("", Some(&update), base, previous, "loader").unwrap(),
        base
    );
    assert_eq!(
        base_component_commit(
            &format!("profile=x\nkernel_commit={previous}\n"),
            None,
            base,
            previous,
            "kernel"
        )
        .unwrap(),
        previous
    );
    assert!(base_component_commit("", None, base, previous, "kernel").is_err());
}

#[test]
fn incompatible_layout_is_rejected_without_writing() {
    let scratch = Scratch::new();
    let path = scratch.0.join("bad.img");
    fs::write(&path, [0; 8192]).unwrap();
    let before = file_digest(&path).unwrap();
    assert!(
        patch_bootstrap(
            &path,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new()
        )
        .is_err()
    );
    assert_eq!(file_digest(&path).unwrap(), before);
    assert!(root_image(&path).is_err());
}

#[test]
fn read_only_published_bases_produce_private_writable_candidates_without_chmodding_the_base() {
    let scratch = Scratch::new();
    let base = scratch.0.join("base.img");
    let candidate = scratch.0.join("candidate.img");
    fs::write(&base, b"preserve base").unwrap();
    fs::set_permissions(&base, fs::Permissions::from_mode(0o444)).unwrap();
    private_image_copy(&base, &candidate).unwrap();
    assert_eq!(
        fs::metadata(&candidate).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(&base).unwrap().permissions().mode() & 0o777,
        0o444
    );
    assert_eq!(fs::read(&base).unwrap(), b"preserve base");
    assert_eq!(fs::read(&candidate).unwrap(), b"preserve base");
}
