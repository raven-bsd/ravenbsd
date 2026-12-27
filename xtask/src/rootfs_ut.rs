// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for rootfs spec resolution, package-tree staging and Pi 4 staging paths.

use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixListener;

use super::*;

#[test]
fn cypress_rejects_direct_spec_imports_outside_radio_profile() {
    let tmp = temp_root("radio-recovery");
    let path = tmp.join("rootfs.toml");
    for (kind, src) in [
        ("trees", "proprietary/firmware/cypress"),
        ("trees", "./proprietary/firmware"),
        (
            "files",
            "proprietary/firmware/cypress/bluetooth/BCM4345C0.hcd",
        ),
    ] {
        fs::write(
            &path,
            format!("size = 16777216\n[[{kind}]]\nsrc = '{src}'\npath = '/usr/lib/firmware'\n"),
        )
        .unwrap();
        assert!(
            sd_root_spec(&path, Arch::Aarch64, "pi4-rootfs").is_err(),
            "{src}"
        );
    }
    fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn cypress_ufs_contains_exact_read_only_package() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let tmp = temp_root("radio-ufs");
    let path = spec_path(root, "rpi4-0.1-release").unwrap();
    let spec = sd_root_spec(&path, Arch::Aarch64, "rpi4-0.1-release").unwrap();
    let staging = tmp.join("staging");
    stage_trees(root, Arch::Aarch64, &path, &spec.trees, &staging).unwrap();
    let image = tmp.join("radio.ufs");
    build_ufs_root(&staging, 16 * 1024 * 1024, &image).unwrap();
    let image = ufs_inject::Image::new(image, 0, 0);
    ufs_inject::fsck(&image).unwrap();
    let package = root.join(RADIO_SOURCE);
    for entry in scan_tree(&package).unwrap() {
        if matches!(entry.kind, TreeEntryKind::File { .. }) {
            let path = format!("{RADIO_PATH}/{}", entry.relative.display());
            let attr = ufs_inject::lstat(&image, &path).unwrap();
            assert_eq!(
                (attr.uid, attr.gid, attr.mode & 0o7777),
                (0, 0, 0o444),
                "{path}"
            );
            assert_eq!(
                ufs_inject::cat(&image, &path).unwrap(),
                fs::read(package.join(entry.relative)).unwrap(),
                "{path}"
            );
        }
    }
    fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn cypress_only_in_pi4_radio_ufs() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut radio = None;
    for profile in ["pi4-rootfs", "rpi4-0.1-release"] {
        let path = spec_path(root, profile).unwrap();
        let spec = sd_root_spec(&path, Arch::Aarch64, profile).unwrap();
        let package = spec
            .trees
            .iter()
            .find(|t| t.src == "proprietary/firmware/cypress");
        assert_eq!(package.is_some(), profile == "rpi4-0.1-release");
        let initfs = Profile::load_relaxed(root, profile).unwrap().initfs;
        assert!(
            initfs
                .files
                .iter()
                .all(|f| !f.src.starts_with("proprietary/"))
        );
        if let Some(tree) = package {
            assert_eq!(tree.path, "/usr/lib/firmware/cypress");
            assert!(sd_root_spec(&path, Arch::X86_64, profile).is_err());
            radio = Some((path, tree.clone()));
        }
    }
    let (path, tree) = radio.unwrap();
    let tmp = temp_root("radio-firmware");
    stage_trees(root, Arch::Aarch64, &path, &[tree], &tmp).unwrap();
    let staged = tmp.join("usr/lib/firmware/cypress");
    verify_radio_firmware(&staged).unwrap();
    let manifest: toml::Value =
        toml::from_str(&fs::read_to_string(staged.join("PROVENANCE.toml")).unwrap()).unwrap();
    let records = manifest["firmware"].as_array().unwrap();
    assert_eq!(records.len(), 4);
    for name in [
        "wifi/brcmfmac43455-sdio.bin",
        "wifi/brcmfmac43455-sdio.raspberrypi,4-model-b.txt",
        "wifi/cyfmac43455-sdio.clm_blob",
        "bluetooth/BCM4345C0.hcd",
    ] {
        let item = records
            .iter()
            .find(|r| r["path"].as_str() == Some(name))
            .unwrap();
        assert_eq!(item["license"].as_str(), Some("LicenseRef-Cypress"));
        assert_eq!(item["revision"].as_str().unwrap().len(), 40);
        assert_eq!(item["blob"].as_str().unwrap().len(), 40);
        assert_eq!(
            fs::read(staged.join(name)).unwrap(),
            fs::read(root.join("proprietary/firmware/cypress").join(name)).unwrap()
        );
    }
    fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn cypress_rejects_replaced_extra_or_unlicensed_files() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let tmp = temp_root("radio-corrupt");
    let package = root.join("proprietary/firmware/cypress");
    for e in scan_tree(&package).unwrap() {
        if matches!(e.kind, TreeEntryKind::File { .. }) {
            write_tree_file(
                &tmp.join(&e.relative),
                &fs::read(package.join(e.relative)).unwrap(),
                0o644,
            );
        }
    }
    verify_radio_firmware(&tmp).unwrap();
    let extra = tmp.join("wifi/unreviewed.bin");
    fs::write(&extra, b"other").unwrap();
    assert!(verify_radio_firmware(&tmp).is_err());
    fs::remove_file(extra).unwrap();
    for name in [
        "LICENSE",
        "PROVENANCE.toml",
        "SHA256SUMS",
        "bluetooth/BCM4345C0.hcd",
        "wifi/cyfmac43455-sdio.clm_blob",
    ] {
        let path = tmp.join(name);
        fs::remove_file(&path).unwrap();
        assert!(verify_radio_firmware(&tmp).is_err(), "missing {name}");
        let mut bytes = fs::read(package.join(name)).unwrap();
        bytes[0] ^= 1;
        fs::write(&path, &bytes).unwrap();
        assert!(verify_radio_firmware(&tmp).is_err(), "changed {name}");
        fs::copy(package.join(name), path).unwrap();
    }
    fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn pi4_rootfs_preserves_qemu_user_directory_metadata_and_shell() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let pi4 = load_spec(&root.join("profiles/pi4-rootfs/rootfs.toml")).unwrap();
    let ufs = load_spec(&root.join("profiles/0.1.0-ufs/rootfs.toml")).unwrap();
    for path in ["/home/raven", "/tmp", "/var/log"] {
        let expected = ufs
            .directories
            .iter()
            .find(|entry| entry.path == path)
            .unwrap_or_else(|| panic!("missing QEMU directory {path}"));
        let actual = pi4
            .directories
            .iter()
            .find(|entry| entry.path == path)
            .unwrap_or_else(|| panic!("Pi rootfs missing directory {path}"));
        assert_eq!(
            (actual.mode, actual.uid, actual.gid),
            (expected.mode, expected.uid, expected.gid),
            "{path} metadata"
        );
    }
    for spec in [&pi4, &ufs] {
        assert!(
            !spec
                .directories
                .iter()
                .any(|entry| entry.path == "/addons" || entry.path.starts_with("/addons/")),
            "rootfs spec still declares /addons"
        );
    }
    let sh = pi4
        .files
        .iter()
        .find(|file| file.path == "/usr/bin/sh")
        .unwrap();
    let ufs_sh = ufs
        .files
        .iter()
        .find(|file| file.path == "/usr/bin/sh")
        .unwrap();
    assert_eq!(
        (sh.src.as_str(), sh.mode, sh.generated),
        (ufs_sh.src.as_str(), ufs_sh.mode, true)
    );
    let keep = pi4
        .files
        .iter()
        .find(|file| file.path == "/home/raven/.keep")
        .unwrap();
    assert_eq!((keep.uid, keep.gid), (1000, 1000));
}

#[test]
fn release_root_journal_size_uses_donor_scale_clamps_and_block_alignment() {
    let mib = 1024 * 1024;
    let gib = 1024 * mib;
    for (size, log) in [
        (2 * mib, mib),
        (256 * mib, mib),
        (gib, mib),
        (gib + 4096, mib + 4096),
        (2 * gib, 2 * mib),
        (64 * gib, 64 * mib),
        (128 * gib, 64 * mib),
        (u64::MAX - 4095, 64 * mib),
    ] {
        assert_eq!(root_journal_size(size).unwrap(), log, "image={size}");
    }
    for size in [0, mib, mib + 4096, 2 * mib - 4096, 2 * mib + 1] {
        assert!(root_journal_size(size).is_err(), "image={size}");
    }
}

fn temp_root(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("raven-sd1-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

fn write_tree_file(path: &Path, data: &[u8], mode: u32) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, data).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn root_tree(src: &str, path: &str) -> RootTree {
    RootTree {
        src: src.to_string(),
        path: path.to_string(),
        generated: false,
    }
}

/// A minimal but valid ELF64 image with one read/execute load segment.
fn minimal_elf(machine: u16) -> Vec<u8> {
    let mut data = vec![0u8; 64 + 56];
    data[..4].copy_from_slice(b"\x7fELF");
    data[4] = 2; // ELFCLASS64
    data[5] = 1; // ELFDATA2LSB
    let put16 = |data: &mut [u8], offset: usize, value: u16| {
        data[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    };
    let put32 = |data: &mut [u8], offset: usize, value: u32| {
        data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    };
    let put64 = |data: &mut [u8], offset: usize, value: u64| {
        data[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    };
    put16(&mut data, 16, 2); // ET_EXEC
    put16(&mut data, 18, machine);
    put64(&mut data, 24, 0x1000); // entry
    put64(&mut data, 32, 64); // program headers
    put16(&mut data, 52, 64); // ELF header size
    put16(&mut data, 54, 56); // program header size
    put16(&mut data, 56, 1); // one program header
    put32(&mut data, 64, 1); // PT_LOAD
    put32(&mut data, 68, 4 | 1); // PF_R | PF_X
    put64(&mut data, 72, 0); // p_offset
    put64(&mut data, 80, 0x1000); // p_vaddr
    put64(&mut data, 88, 0); // p_paddr
    put64(&mut data, 96, 0); // p_filesz
    put64(&mut data, 104, 4096); // p_memsz
    put64(&mut data, 112, 4096); // p_align
    data
}

#[test]
fn dynamic_image_rejects_static_services_and_tools_but_allows_bootstrap_init() {
    let data = minimal_elf(62);
    for path in ["/usr/libexec/vfsd", "/usr/libexec/getty", "/usr/bin/dtrace", "/usr/bin/raven"] {
        let error = crate::initfs::require_dynamic_application(Arch::X86_64, path, &data)
            .expect_err("static application must not be packed");
        assert!(error.to_string().contains("static executable"), "{error}");
    }
    crate::initfs::require_dynamic_application(Arch::X86_64, "/init", &data).unwrap();
}

#[test]
fn profile_adjacent_rootfs_spec_is_resolved() {
    let root = temp_root("adjacent");
    let spec = root.join("profiles/pi4-rootfs/rootfs.toml");
    fs::create_dir_all(spec.parent().unwrap()).unwrap();
    fs::write(&spec, "size = 268435456\n").unwrap();
    assert_eq!(spec_path(&root, "pi4-rootfs"), Some(spec));
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn conventional_rootfs_spec_wins_over_the_profile_adjacent_one() {
    let root = temp_root("conventional");
    let conventional = root.join("rootfs/pi4-rootfs.toml");
    let adjacent = root.join("profiles/pi4-rootfs/rootfs.toml");
    fs::create_dir_all(conventional.parent().unwrap()).unwrap();
    fs::create_dir_all(adjacent.parent().unwrap()).unwrap();
    fs::write(&conventional, "size = 268435456\n").unwrap();
    fs::write(&adjacent, "size = 134217728\n").unwrap();
    assert_eq!(spec_path(&root, "pi4-rootfs"), Some(conventional));
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn explicit_rootfs_metadata_is_written_to_the_ufs_image() {
    let root = temp_root("ownership");
    let staging = root.join("staging");
    write_tree_file(&staging.join("home/raven/.keep"), b"keep\n", 0o644);
    let metadata = BTreeMap::from([
        (
            "/home/raven".to_string(),
            SetAttrOptions {
                mode: Some(0o750),
                uid: Some(1000),
                gid: Some(1000),
                mtime: None,
            },
        ),
        (
            "/home/raven/.keep".to_string(),
            SetAttrOptions {
                mode: Some(0o600),
                uid: Some(1000),
                gid: Some(1000),
                mtime: None,
            },
        ),
    ]);
    let image_path = root.join("root.ufs");
    build_ufs_root_with_metadata(&staging, 4 * 1024 * 1024, &image_path, &metadata, 0).unwrap();
    let image = ufs_inject::Image::new(&image_path, 0, 0);
    let directory = ufs_inject::stat(&image, "/home/raven").unwrap();
    assert_eq!(
        (directory.uid, directory.gid, directory.mode),
        (1000, 1000, 0o750)
    );
    let file = ufs_inject::stat(&image, "/home/raven/.keep").unwrap();
    assert_eq!((file.uid, file.gid, file.mode), (1000, 1000, 0o600));
    assert!(ufs_inject::fsck(&image).unwrap().clean_after);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn implicit_staging_directories_ignore_a_restrictive_umask() {
    let root = temp_root("umask-dirs");
    let staging = root.join("staging");
    // Simulate the directories created under the demo launcher's `umask 077`.
    for path in [
        staging.clone(),
        staging.join("usr/bin"),
        staging.join("dev"),
        staging.join("etc"),
        staging.join("etc/services.d"),
    ] {
        fs::create_dir_all(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    write_tree_file(&staging.join("usr/bin/tool"), b"tool\n", 0o755);
    write_tree_file(&staging.join("dev/.keep"), b"keep\n", 0o644);
    write_tree_file(
        &staging.join("etc/services.d/a.toml"),
        b"name = \"a\"\n",
        0o644,
    );
    fs::create_dir_all(staging.join("tmp")).unwrap();
    fs::set_permissions(staging.join("tmp"), fs::Permissions::from_mode(0o700)).unwrap();
    let metadata = BTreeMap::from([(
        "/tmp".to_string(),
        SetAttrOptions {
            mode: Some(0o1777),
            uid: Some(0),
            gid: Some(0),
            mtime: None,
        },
    )]);
    let image_path = root.join("root.ufs");
    build_ufs_root_with_metadata(&staging, 4 * 1024 * 1024, &image_path, &metadata, 0).unwrap();
    let image = ufs_inject::Image::new(&image_path, 0, 0);
    for path in ["/", "/usr/bin", "/dev", "/etc", "/etc/services.d"] {
        let stat = ufs_inject::stat(&image, path).unwrap();
        assert_eq!(stat.mode & 0o7777, 0o755, "{path} mode");
    }
    let tmp = ufs_inject::stat(&image, "/tmp").unwrap();
    assert_eq!(tmp.mode & 0o7777, 0o1777);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn tree_entries_are_parsed_with_the_generated_flag() {
    let root = temp_root("tree-parse");
    let spec_path = root.join("rootfs.toml");
    fs::write(
        &spec_path,
        "size = 16777216\n\
         [[trees]]\n\
         src = \"build/root\"\n\
         path = \"/usr\"\n\
         generated = true\n",
    )
    .unwrap();
    let spec = load_spec(&spec_path).unwrap();
    assert_eq!(
        spec.trees,
        vec![RootTree {
            src: "build/root".to_string(),
            path: "/usr".to_string(),
            generated: true,
        }]
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_fixture_tree_stages_files_modes_directories_and_symlinks() {
    let root = temp_root("tree-stage");
    let source = root.join("package");
    write_tree_file(&source.join("usr/sbin/nginx"), b"nginx\n", 0o750);
    write_tree_file(&source.join("usr/conf/site.conf"), b"site\n", 0o640);
    fs::create_dir_all(source.join("usr/empty")).unwrap();
    fs::create_dir_all(source.join("usr/lib")).unwrap();
    symlink("gzip", source.join("usr/sbin/gunzip")).unwrap();
    symlink("../sbin/nginx", source.join("usr/lib/nginx")).unwrap();
    let staging = root.join("staging");
    fs::create_dir_all(&staging).unwrap();

    let trees = [root_tree("package", "/opt/pkg")];
    stage_trees(
        &root,
        Arch::X86_64,
        &root.join("spec.toml"),
        &trees,
        &staging,
    )
    .unwrap();

    let nginx = staging.join("opt/pkg/usr/sbin/nginx");
    assert_eq!(fs::read(&nginx).unwrap(), b"nginx\n");
    assert_eq!(
        fs::metadata(&nginx).unwrap().permissions().mode() & 0o777,
        0o750
    );
    let config = staging.join("opt/pkg/usr/conf/site.conf");
    assert_eq!(fs::read(&config).unwrap(), b"site\n");
    assert_eq!(
        fs::metadata(&config).unwrap().permissions().mode() & 0o777,
        0o640
    );
    assert_eq!(
        fs::read_link(staging.join("opt/pkg/usr/sbin/gunzip")).unwrap(),
        Path::new("gzip")
    );
    assert_eq!(
        fs::read_link(staging.join("opt/pkg/usr/lib/nginx")).unwrap(),
        Path::new("../sbin/nginx")
    );
    assert!(staging.join("opt/pkg/usr/empty").is_dir());
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn tree_scan_order_is_deterministic() {
    let root = temp_root("tree-order");
    let source = root.join("package");
    write_tree_file(&source.join("b"), b"b\n", 0o644);
    write_tree_file(&source.join("a"), b"a\n", 0o644);
    write_tree_file(&source.join("sub/c"), b"c\n", 0o644);
    write_tree_file(&source.join("sub/a"), b"a\n", 0o644);
    let entries = scan_tree(&source).unwrap();
    let relative: Vec<PathBuf> = entries.iter().map(|entry| entry.relative.clone()).collect();
    assert_eq!(
        relative,
        vec![
            PathBuf::from("a"),
            PathBuf::from("b"),
            PathBuf::from("sub"),
            PathBuf::from("sub/a"),
            PathBuf::from("sub/c"),
        ]
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn an_absolute_symlink_target_is_rejected() {
    let root = temp_root("tree-absolute");
    let source = root.join("package");
    fs::create_dir_all(source.join("usr")).unwrap();
    symlink("/etc/passwd", source.join("usr/passwd")).unwrap();
    let staging = root.join("staging");
    fs::create_dir_all(&staging).unwrap();
    let trees = [root_tree("package", "/usr")];
    let error = stage_trees(
        &root,
        Arch::X86_64,
        &root.join("spec.toml"),
        &trees,
        &staging,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("absolute"), "{error}");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_symlink_that_escapes_the_tree_root_is_rejected() {
    let root = temp_root("tree-escape");
    let source = root.join("package");
    fs::create_dir_all(source.join("usr")).unwrap();
    symlink("../../../etc/passwd", source.join("usr/passwd")).unwrap();
    let staging = root.join("staging");
    fs::create_dir_all(&staging).unwrap();
    let trees = [root_tree("package", "/usr")];
    let error = stage_trees(
        &root,
        Arch::X86_64,
        &root.join("spec.toml"),
        &trees,
        &staging,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("escapes"), "{error}");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_symlink_loop_is_rejected() {
    let root = temp_root("tree-loop");
    let source = root.join("package");
    fs::create_dir_all(source.join("usr")).unwrap();
    symlink("b", source.join("usr/a")).unwrap();
    symlink("a", source.join("usr/b")).unwrap();
    let staging = root.join("staging");
    fs::create_dir_all(&staging).unwrap();
    let trees = [root_tree("package", "/usr")];
    let error = stage_trees(
        &root,
        Arch::X86_64,
        &root.join("spec.toml"),
        &trees,
        &staging,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("loop"), "{error}");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_symlink_loop_through_a_parent_component_is_rejected() {
    let root = temp_root("tree-loop-parent");
    let source = root.join("package");
    fs::create_dir_all(source.join("usr")).unwrap();
    symlink("d/b", source.join("usr/a")).unwrap();
    symlink("a/..", source.join("usr/d")).unwrap();
    let staging = root.join("staging");
    fs::create_dir_all(&staging).unwrap();
    let trees = [root_tree("package", "/usr")];
    let error = stage_trees(
        &root,
        Arch::X86_64,
        &root.join("spec.toml"),
        &trees,
        &staging,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("loop"), "{error}");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_socket_node_is_rejected() {
    let root = temp_root("tree-socket");
    let source = root.join("package");
    fs::create_dir_all(&source).unwrap();
    let _listener = UnixListener::bind(source.join("control.sock")).unwrap();
    let staging = root.join("staging");
    fs::create_dir_all(&staging).unwrap();
    let trees = [root_tree("package", "/run")];
    let error = stage_trees(
        &root,
        Arch::X86_64,
        &root.join("spec.toml"),
        &trees,
        &staging,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("socket"), "{error}");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_tree_source_outside_the_repository_is_rejected() {
    let root = temp_root("tree-source");
    let staging = root.join("staging");
    fs::create_dir_all(&staging).unwrap();
    for src in ["../outside", "/tmp/outside"] {
        let trees = [root_tree(src, "/usr")];
        let error = stage_trees(
            &root,
            Arch::X86_64,
            &root.join("spec.toml"),
            &trees,
            &staging,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("not repo-relative"), "{src}: {error}");
    }
    fs::remove_dir_all(&root).unwrap();
}

fn only_tree_error(seen: &[&str], trees: &[RootTree]) -> String {
    let spec_path = Path::new("rootfs.toml");
    let seen: BTreeSet<String> = seen.iter().map(|path| path.to_string()).collect();
    validate_tree_paths(spec_path, &seen, trees)
        .unwrap_err()
        .to_string()
}

#[test]
fn a_tree_that_collides_with_a_file_destination_is_rejected() {
    let error = only_tree_error(&["/usr/bin/app"], &[root_tree("package", "/usr/bin/app")]);
    assert!(error.contains("collides"), "{error}");
}

#[test]
fn a_tree_that_contains_a_file_destination_is_rejected() {
    let error = only_tree_error(
        &["/usr/share/doc/readme"],
        &[root_tree("package", "/usr/share")],
    );
    assert!(error.contains("collides"), "{error}");
}

#[test]
fn a_tree_that_collides_with_a_program_destination_is_rejected() {
    let error = only_tree_error(
        &["/usr/libexec/nginx"],
        &[root_tree("package", "/usr/libexec")],
    );
    assert!(error.contains("collides"), "{error}");
}

#[test]
fn overlapping_trees_are_rejected() {
    let error = only_tree_error(
        &[],
        &[
            root_tree("first", "/usr"),
            root_tree("second", "/usr/share"),
        ],
    );
    assert!(error.contains("collides"), "{error}");
}

#[test]
fn an_elf_with_the_wrong_machine_is_rejected() {
    let root = temp_root("tree-elf-wrong");
    let source = root.join("package");
    write_tree_file(&source.join("bin/tool"), &minimal_elf(183), 0o755);
    let staging = root.join("staging");
    fs::create_dir_all(&staging).unwrap();
    let trees = [root_tree("package", "/usr")];
    let error = stage_trees(
        &root,
        Arch::X86_64,
        &root.join("spec.toml"),
        &trees,
        &staging,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("ELF machine does not match"), "{error}");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn an_elf_with_the_target_machine_is_accepted() {
    let root = temp_root("tree-elf-target");
    let source = root.join("package");
    write_tree_file(&source.join("bin/tool"), &minimal_elf(62), 0o755);
    let staging = root.join("staging");
    fs::create_dir_all(&staging).unwrap();
    let trees = [root_tree("package", "/usr")];
    stage_trees(
        &root,
        Arch::X86_64,
        &root.join("spec.toml"),
        &trees,
        &staging,
    )
    .unwrap();
    assert!(staging.join("usr/bin/tool").is_file());
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_tree_rootfs_spec_needs_the_full_build_path() {
    let root = temp_root("tree-files-only");
    let spec = root.join("spec.toml");
    fs::write(
        &spec,
        "size = 1048576\n[[trees]]\nsrc = \"package\"\npath = \"/usr\"\n",
    )
    .unwrap();
    let staging = root.join("staging");
    let error = stage_rootfs_spec(&root, &spec, &staging)
        .unwrap_err()
        .to_string();
    assert!(error.contains("full rootfs build path"), "{error}");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn prohibited_native_rootfs_paths_are_rejected_with_their_descendants() {
    for path in [
        "/bin/tool",
        "/sbin/daemon",
        "/usr/sbin/admin",
        "/lib/libfoo.so",
        "/libexec/helper",
        "/lib64/loader",
        "/usr/lib64/loader",
        "/usr/local/bin/tool",
        "/usr/local/share/data",
        "/addons",
        "/addons/etc/ssl/certs/ca-bundle.pem",
        "/etc/hostid",
        "/etc/hostid/child",
    ] {
        let root = temp_root("prohibited-rootfs");
        fs::write(root.join("payload"), b"data").unwrap();
        let spec = root.join("spec.toml");
        fs::write(
            &spec,
            format!("size = 1048576\n[[files]]\nsrc = \"payload\"\npath = \"{path}\"\n"),
        )
        .unwrap();
        let staging = root.join("staging");
        let error = stage_rootfs_spec(&root, &spec, &staging)
            .unwrap_err()
            .to_string();
        assert!(error.contains("prohibited"), "{path}: {error}");
        fs::remove_dir_all(&root).unwrap();
    }
}

#[test]
fn prohibited_native_rootfs_directories_are_rejected_with_their_descendants() {
    for path in ["/addons", "/addons/etc/ssl/certs"] {
        let root = temp_root("prohibited-rootfs-dir");
        fs::write(
            root.join("spec.toml"),
            format!("size = 1048576\n[[directories]]\npath = \"{path}\"\n"),
        )
        .unwrap();
        let error = stage_rootfs_spec(&root, &root.join("spec.toml"), &root.join("staging"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("prohibited"), "{path}: {error}");
        fs::remove_dir_all(&root).unwrap();
    }
}
