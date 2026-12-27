// SPDX-License-Identifier: BSD-3-Clause
use super::*;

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
