// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
use super::*;

#[test]
fn pi_bootstrap_needs_must_be_satisfied_before_pivot() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let dependencies = |name| {
        let profile = crate::profiles::Profile::load_relaxed(root, name).unwrap();
        verify::libraries(&profile, crate::build::Arch::Aarch64)
    };
    let boot = dependencies("rpi4-0.1-release-boot");
    let full = dependencies("rpi4-0.1-release");
    assert!(boot.contains("libc.so.1"));
    for late in ["libcrypto.so.3", "libssl.so.3"] {
        assert!(full.contains(late));
        assert!(!boot.contains(late));
    }
}

#[test]
fn pi_bootstrap_key_tracks_staged_inputs_independently_of_ufs() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir_all(root.join("profiles")).unwrap();
    fs::create_dir_all(root.join("build/aarch64")).unwrap();
    fs::write(
        root.join("profiles/demo.toml"),
        r#"
name = "demo"
[boot]
cmdline = "console=ttyAMA0"
log_level = "info"
[[initfs.files]]
src = "config"
path = "/etc/config"
"#,
    )
    .unwrap();
    fs::write(root.join("config"), "early").unwrap();
    let mut profile = crate::profiles::Profile::load(root, "demo").unwrap();
    let archive = root.join("build/aarch64/initfs.img");
    let key = |p: &crate::profiles::Profile, epoch| {
        incremental::bootstrap(root, crate::build::Arch::Aarch64, p, epoch).unwrap()
    };
    fs::write(&archive, "archive").unwrap();
    key(&profile, 1).record().unwrap();
    fs::write(root.join("build/aarch64/rootfs.ufs"), "changed").unwrap();
    assert!(key(&profile, 1).current());
    assert!(!key(&profile, 2).current());
    profile.initfs.files[0].mode = 0o600;
    assert!(!key(&profile, 1).current());
    profile.initfs.files[0].mode = 0o644;
    fs::write(root.join("config"), "changed").unwrap();
    assert!(!key(&profile, 1).current());
    fs::write(root.join("config"), "early").unwrap();
    assert!(key(&profile, 1).current());
    fs::write(&archive, "corrupt").unwrap();
    assert!(!key(&profile, 1).current());
}

#[test]
fn payload_revision_ignores_private_kernel_edits_but_tracks_shared_sources() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let git = |args: &[&str]| pipeline::output(root, "git", args).unwrap();
    git(&["init", "-q"]);
    let commit = |path: &str| {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "changed").unwrap();
        git(&["add", "."]);
        git(&[
            "-c",
            "user.name=xtask",
            "-c",
            "user.email=test@example.org",
            "commit",
            "-qm",
            path,
        ]);
        incremental::payload_revision(root).unwrap()
    };
    let initial = commit("userland/init/src/main.rs");
    for path in [
        "kernel/src/memory/heap.rs",
        "crates/raven-kmem/src/lib.rs",
        "docs/note.md",
    ] {
        assert_eq!(commit(path), initial, "{path}");
    }
    let mut previous = initial;
    for path in [
        "kernel/src/ipc/protocol.rs",
        "kernel/src/ipc/model.rs",
        "kernel/src/kstat/mod.rs",
        "crates/raven-abi/src/lib.rs",
        "profiles/pi4-rootfs.toml",
        "profiles/rpi4-0.1-release-boot.toml",
        "profiles/rpi4-0.1-release-boot.d/getty.manifest",
        "profiles/rpi4-0.1-release/rootfs.toml",
        "docs/man1/ls.1",
        "tests/brush/bash-compat.sh",
        "libc/ravenlibc/src/lib.rs",
        "userland/drivers/sd/src/main.rs",
        "xtask/src/rootfs.rs",
        "Cargo.lock",
    ] {
        let next = commit(path);
        assert_ne!(next, previous, "{path}");
        previous = next;
    }
}

#[test]
fn native_reuse_checks_all_profile_outputs_and_separates_drivers() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join("build")).unwrap();
    let bin = root.join("build/driver");
    let manifest = root.join("build/manifest");
    let group = incremental::Native::new(root, "genet", "key", vec![bin.clone(), manifest.clone()])
        .unwrap();
    fs::write(&bin, "executable").unwrap();
    fs::write(&manifest, "provenance").unwrap();
    group.record().unwrap();
    assert!(group.current());
    assert!(
        !incremental::Native::new(root, "bwfm", "key", group.outputs.clone())
            .unwrap()
            .current()
    );
    fs::write(&manifest, "bad").unwrap();
    assert!(!group.current());
    group.discard().unwrap();
    assert!(!bin.exists() && !manifest.exists());
}

#[test]
fn reuse_requires_matching_inputs_and_intact_regular_outputs() {
    use incremental::Stamp;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let initfs = path.join("initfs.img");
    let ufs = path.join("rootfs.ufs");
    fs::write(&initfs, "boot").unwrap();
    fs::write(&ufs, "root").unwrap();
    let files = [initfs.clone(), ufs.clone()];
    let stamp = path.join("verified");
    assert!(!Stamp::matches(&stamp, "epoch=1", &files));
    Stamp::save(&stamp, "epoch=1", &files).unwrap();
    assert!(Stamp::matches(&stamp, "epoch=1", &files));
    assert!(!Stamp::matches(&stamp, "epoch=2", &files));
    assert!(!Stamp::matches(&stamp, "epoch=1", &files[..1]));
    fs::write(&ufs, "oops").unwrap();
    assert!(!Stamp::matches(&stamp, "epoch=1", &files));
    fs::remove_file(&ufs).unwrap();
    assert!(!Stamp::matches(&stamp, "epoch=1", &files));
    fs::write(path.join("other"), "root").unwrap();
    std::os::unix::fs::symlink("other", &ufs).unwrap();
    assert!(!Stamp::matches(&stamp, "epoch=1", &files));
    fs::write(&stamp, "{").unwrap();
    assert!(!Stamp::matches(&stamp, "epoch=1", &files));
}

#[test]
fn reject_missing_and_malformed_elf_programs() {
    for data in [b"".as_slice(), b"broken", b"\x7fELF"] {
        assert!(verify::executable("/usr/bin/ls", data, &Default::default()).is_err());
        assert!(verify::executable("/usr/lib/libc.so.1", data, &Default::default()).is_err());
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
    fs::create_dir_all(build.join("aarch64/cargo")).unwrap();
    fs::write(build.join("aarch64/cargo/fingerprint"), "valid").unwrap();
    fs::write(build.join("aarch64/libc.a"), "partial").unwrap();
    fs::write(build.join("cargo/state"), "valid").unwrap();
    fs::write(build.join("stale"), "stale").unwrap();
    pipeline::invalidate(dir.path()).unwrap();
    assert!(!build.join("stale").exists());
    assert!(build.join("cargo/state").is_file());
    assert!(build.join("aarch64/cargo/fingerprint").is_file());
    assert!(!build.join("aarch64/libc.a").exists());
}

#[test]
fn terminus_font_archive_is_pinned_to_the_verified_release() {
    let input = terminus_font();
    assert_eq!(input.path, "terminus/terminus-font-4.49.1.tar.gz");
    assert_eq!(input.revision, "4.49.1");
    assert_eq!(
        input.url,
        "https://downloads.sourceforge.net/project/terminus-font/terminus-font-4.49/terminus-font-4.49.1.tar.gz"
    );
    assert_eq!(
        input.sha256,
        "d961c1b781627bf417f9b340693d64fc219e0113ad3a3af1a3424c7aa373ef79"
    );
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
    assert!(verify::portable(b"/mnt/work/build/work-rpi4-0.1-release/src/build").is_err());
    assert!(verify::portable(b"ELF\0/home/alice/.cargo/registry").is_err());
    assert!(verify::portable(b"ELF\0/mnt/dev/build/work-pi4/src/build").is_err());
    assert!(verify::portable(b"/usr/share/ca-certificates").is_ok());
}

#[test]
#[ignore = "requires a completed distribution and its source checkout"]
fn completed_image_inspection() {
    let root = std::path::PathBuf::from(std::env::var_os("IMAGE_SOURCE").unwrap());
    let image = std::path::PathBuf::from(std::env::var_os("IMAGE_UNDER_TEST").unwrap());
    let name = std::env::var("IMAGE_PROFILE").unwrap_or_else(|_| "pi4".into());
    let p = &catalog(&root).unwrap()[&name];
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
fn inventory_accepts_radio_network_startup_only_with_bwfm() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("initfs");
    for bwfm in [false, true] {
        let mut b = raven_initfs::InitfsBuilder::new();
        for name in [
            "/usr/bin/rsh",
            "/usr/bin/login",
            "/usr/libexec/getty",
            "/usr/bin/ls",
            "/usr/bin/ping",
            "/usr/bin/brush",
            "/etc/passwd",
            "/etc/shadow",
            "/usr/libexec/netd",
            "/usr/libexec/genet",
            "/usr/libexec/devd",
            "/usr/libexec/platd",
            "/etc/pi4.dtb",
        ] {
            b.add_file(name, b"fixture", 0o755).unwrap();
        }
        if bwfm {
            b.add_file("/usr/libexec/bwfm", b"fixture", 0o755).unwrap();
        }
        for (name, data) in [
            (
                "/etc/services.d/netd.toml",
                include_str!("../../../profiles/rpi4-0.1-release.d/netd.manifest"),
            ),
            (
                "/etc/services.d/devd.toml",
                include_str!("../../../profiles/rpi4-0.1-release.d/devd.manifest"),
            ),
            (
                "/etc/services.d/genet.toml",
                include_str!("../../../profiles/pi4-release.d/genet.manifest"),
            ),
            (
                "/etc/drivers.toml",
                include_str!("../../../userland/init/pi4-rootfs-drivers.conf"),
            ),
        ] {
            b.add_file(name, data.as_bytes(), 0o644).unwrap();
        }
        fs::write(&path, b.build()).unwrap();
        assert_eq!(
            inventory::run(&[
                "--initfs".into(),
                path.display().to_string(),
                "--kind".into(),
                "pi4".into()
            ])
            .is_ok(),
            bwfm
        );
    }
}

#[test]
fn read_back_cypress_inventory_from_ufs_and_reject_missing_firmware() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let staging = dir.path().join("staging");
    let package = staging.join("usr/lib/firmware/cypress");
    for sub in ["", "wifi", "bluetooth"] {
        fs::create_dir_all(package.join(sub)).unwrap();
        for item in
            fs::read_dir(root.join(raven_pi4::firmware::SOURCE_DIRECTORY).join(sub)).unwrap()
        {
            let item = item.unwrap();
            if item.file_type().unwrap().is_file() {
                let path = package.join(sub).join(item.file_name());
                fs::copy(item.path(), &path).unwrap();
                let mut perms = fs::metadata(&path).unwrap().permissions();
                perms.set_readonly(true);
                fs::set_permissions(path, perms).unwrap();
            }
        }
    }
    let image = dir.path().join("test.ufs");
    crate::rootfs::build_ufs_root(&staging, 16 * 1024 * 1024, &image).unwrap();
    let disk = ufs_inject::Image::new(image, 0, 0);
    verify::radio_package(&disk).unwrap();
    ufs_inject::remove(
        &disk,
        "/usr/lib/firmware/cypress/bluetooth/BCM4345C0.hcd",
        false,
    )
    .unwrap();
    assert!(verify::radio_package(&disk).is_err());
}

#[test]
fn release_profile_selects_radio_inputs_only_for_the_versioned_image() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let profiles = catalog(root).unwrap();
    assert!(!profiles.contains_key("pi4-radio"));
    let name = "rpi4-0.1-release";
    assert_eq!(profiles[name].payload, name);
    assert!(crate::profiles::Profile::load_relaxed(root, "pi4-radio").is_err());
    for (profile, radio) in [(name, true), ("pi4", false)] {
        let files = sources(root, &profiles[profile]).unwrap();
        let has = |s: &str| files.iter().any(|f| f.path.ends_with(s));
        assert_eq!(has("overlays/miniuart-bt.dtbo"), radio);
        assert!(!has("overlays/pwm1.dtbo"));
        assert_eq!(has("overlays/disable-bt.dtbo"), !radio);
        assert_eq!(has("sys/dev/ic/bwfm.c"), radio);
        assert!(has("sys/arch/arm/broadcom/bcm2835_vcaudio.c"));
        assert!(has("vchiq_arm/vchiq_core.c"));
        assert_eq!(has("wpa/dist/src/rsn_supp/wpa.c"), radio);
        if radio {
            for path in include_str!("../../../addons/drivers/rump/bwfm-sources.list")
                .lines()
                .filter(|s| s.starts_with("sys/"))
            {
                assert!(has(path), "{path}");
            }
        }
    }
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
