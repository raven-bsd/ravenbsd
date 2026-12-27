// SPDX-License-Identifier: BSD-3-Clause
use super::*;

#[test]
fn reject_missing_and_malformed_elf_programs() {
    for data in [b"".as_slice(), b"broken", b"\x7fELF"] {
        assert!(verify::executable("/usr/bin/ls", data).is_err());
        assert!(verify::executable("/usr/lib/libc.so.1", data).is_err());
    }
}

#[test]
fn nested_cargo_metadata_tracks_package_and_features_without_checkout_location() {
    let normalize = |root: &str, hash: &str, feature: &str, package: &str| {
        let mut args = vec![
            "--crate-name".to_owned(),
            "dep".into(),
            "--target".into(),
            "aarch64-unknown-ravenbsd".into(),
            "--cfg".into(),
            feature.into(),
            "-C".into(),
            format!("metadata={hash}"),
            "-C".into(),
            format!("extra-filename=-{hash}"),
        ];
        pipeline::normalize_metadata(&mut args, Path::new(root), &Path::new(root).join(package))
            .unwrap();
        assert_eq!(args[9], format!("extra-filename=-{hash}"));
        args[7].clone()
    };
    let a = normalize("/one", "111", "a", "crates/local");
    assert_eq!(a, normalize("/two", "222", "a", "crates/local"));
    assert_ne!(a, normalize("/one", "111", "b", "crates/local"));
    assert_ne!(a, normalize("/one", "111", "a", "crates/other"));
}

#[test]
fn check_platform_grants_and_single_genet_launcher() {
    let drivers = include_str!("../../../userland/init/pi4-rootfs-drivers.conf");
    let genet = include_str!("../../../profiles/pi4-release.d/genet.manifest");
    verify::drivers(drivers, genet).unwrap();
    assert!(verify::drivers(&drivers.replace("dma=5:256", "dma=6:256"), genet).is_err());
    assert!(verify::drivers(&drivers.repeat(2), genet).is_err());
    assert!(verify::drivers(drivers, &genet.replace("enable = false", "enable = true")).is_err());
}

#[test]
fn stale_staging_is_discarded_but_valid_cargo_state_survives() {
    let dir = tempfile::tempdir().unwrap();
    let build = dir.path().join("build");
    fs::create_dir_all(build.join("cargo")).unwrap();
    fs::write(build.join("cargo/state"), "valid").unwrap();
    fs::write(build.join("stale"), "stale").unwrap();
    pipeline::invalidate(dir.path()).unwrap();
    assert!(!build.join("stale").exists());
    assert!(build.join("cargo/state").is_file());
}

#[test]
fn cache_refuses_symlinked_subdirectories() {
    let temp = tempfile::tempdir().unwrap();
    let cache = temp.path().join("cache");
    fs::create_dir(&cache).unwrap();
    std::os::unix::fs::symlink(temp.path(), cache.join("ca")).unwrap();
    fs::write(temp.path().join("cert"), b"test").unwrap();
    let input = Input {
        path: "ca/cert".into(),
        url: String::new(),
        revision: "test".into(),
        sha256: digest(b"test"),
    };
    assert!(fetch(&cache, &[input]).is_err());
}

#[test]
fn reject_host_paths_in_release_binaries() {
    assert!(verify::portable(b"ELF\0/home/alice/.cargo/registry").is_err());
    assert!(verify::portable(b"ELF\0/mnt/dev/build/work-pi4/src/build").is_err());
    assert!(verify::portable(b"/usr/share/ca-certificates").is_ok());
}

#[test]
#[ignore = "requires a completed distribution and its source checkout"]
fn completed_image_inspection() {
    let root = std::path::PathBuf::from(std::env::var_os("IMAGE_SOURCE").unwrap());
    let image = std::path::PathBuf::from(std::env::var_os("IMAGE_UNDER_TEST").unwrap());
    let p = &catalog(&root).unwrap()["pi4"];
    let head = crate::repo::head_info(&root).unwrap();
    verify::inspect(
        &root,
        &image,
        p,
        &sources(&root, p).unwrap(),
        &head.short,
        crate::initfs::image_epoch(&root),
    )
    .unwrap();
}

#[test]
fn embedded_bootstrap_rejects_bad_crc_wrong_partition_and_trailing_data() {
    let mut kernel = vec![0; 4096];
    let mut b = raven_initfs::InitfsBuilder::new();
    b.add_file(
        "/etc/services.d/fsd-ufs.toml",
        b"[env]\nFSD_UFS_PARTITION = \"1\"\n",
        0o644,
    )
    .unwrap();
    kernel.extend(b.build());
    let (_, a) = verify::archive(&kernel).unwrap();
    assert!(verify::storage(&a).is_err());
    kernel.push(0);
    assert!(verify::archive(&kernel).is_err());
    kernel.pop();
    kernel[8192] ^= 1;
    assert!(verify::archive(&kernel).is_err());
}

#[test]
fn distribution_rejects_identity_and_legacy_paths() {
    for path in [
        "/etc/machine-id",
        "/etc/ssh/ssh_host_ed25519_key",
        "/bin/sh",
        "/lib",
        "/sbin/init",
    ] {
        assert!(verify::native(path).is_err(), "{path}");
    }
    verify::native("/usr/bin/sh").unwrap();
}

#[test]
fn aborted_publication_keeps_previous_generation() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("ravenbsd-pi4.img");
    publish::generation(dir.path(), "pi4", |stage| {
        fs::write(stage.join("ravenbsd-pi4.img"), b"first")?;
        fs::write(stage.join("ravenbsd-pi4.img.sha256"), b"first")?;
        fs::write(stage.join("ravenbsd-pi4.manifest.json"), b"first")?;
        Ok(())
    })
    .unwrap();
    assert!(
        publish::generation(dir.path(), "pi4", |stage| {
            fs::write(stage.join("ravenbsd-pi4.img"), b"second")?;
            bail!("interrupted")
        })
        .is_err()
    );
    assert_eq!(fs::read(output).unwrap(), b"first");
}

#[test]
fn profile_lock_is_exclusive_and_released_after_failure() {
    let dir = tempfile::tempdir().unwrap();
    let first = pipeline::lock(dir.path(), "pi4").unwrap();
    assert!(pipeline::lock(dir.path(), "pi4").is_err());
    assert!(pipeline::lock(dir.path(), "other").is_ok());
    drop(first);
    assert!(pipeline::lock(dir.path(), "pi4").is_ok());
}

#[test]
fn refuse_shared_worktree_outputs() {
    let dir = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(dir.path(), dir.path().join("build")).unwrap();
    assert!(pipeline::directory(&dir.path().join("build")).is_err());
}

#[test]
fn only_declared_distributions_are_public() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let profiles = catalog(root).unwrap();
    assert_eq!(profiles["pi4"].payload, "pi4-rootfs");
    assert!(!profiles.contains_key("pi4-root-pivot"));
    let files = sources(root, &profiles["pi4"]).unwrap();
    assert!(
        files
            .iter()
            .any(|f| f.path.ends_with("openrsync-0.5.0.tar.gz"))
    );
    assert!(files.iter().any(|f| f.path.ends_with("bcmgenet.c")));
    assert!(files.iter().any(|f| f.path.ends_with("start4.elf")));
}

#[test]
fn acquire_once_and_reject_corrupt_or_partial_downloads() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input");
    let sha = digest(b"verified");
    assert!(acquire(&path, &sha, |p| Ok(fs::write(p, b"verified")?)).unwrap());
    assert!(!acquire(&path, &sha, |_| panic!("cache hit")).unwrap());
    fs::write(&path, b"partial").unwrap();
    assert!(acquire(&path, &sha, |_| panic!("must reject")).is_err());
    fs::remove_file(&path).unwrap();
    assert!(acquire(&path, &sha, |p| Ok(fs::write(p, b"bad")?)).is_err());
    assert!(!path.exists());
}
