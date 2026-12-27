// SPDX-License-Identifier: BSD-3-Clause
use super::*;

#[test]
fn accept_only_published_pi_profile_names() {
    for name in ["pi4", "rpi4-0.1-release", "pi4-radio", "other"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("ravenbsd-{name}.img"));
        fs::write(&path, []).unwrap();
        fs::write(path.with_extension("img.sha256"), "").unwrap();
        fs::write(
            path.with_extension("manifest.json"),
            serde_json::json!({
                "verification":"passed","dirty":false,"profile":name,"platform":"pi4",
                "architecture":"aarch64","sha256":"bad"
            })
            .to_string(),
        )
        .unwrap();
        let expected = if matches!(name, "pi4" | "rpi4-0.1-release") {
            "checksum file and manifest disagree"
        } else {
            "unsupported or unverified distribution"
        };
        assert_eq!(load(&path).unwrap_err().to_string(), expected);
    }
}

#[test]
#[ignore = "requires a published image and its sidecars"]
fn published_image_roundtrip_to_larger_regular_file() {
    let path = std::env::var_os("IMAGE_UNDER_TEST").unwrap();
    let bytes = load(Path::new(&path)).unwrap();
    let mut file = tempfile::tempfile().unwrap();
    let capacity = bytes.len() as u64 + 4096;
    file.set_len(capacity).unwrap();
    file.seek(io::SeekFrom::End(-4096)).unwrap();
    file.write_all(&[0x5a; 4096]).unwrap();
    transfer(
        &mut file,
        &bytes,
        capacity,
        |_| Ok(()),
        |f| Ok(f.sync_all()?),
    )
    .unwrap();
    let mut tail = [0; 4096];
    file.read_exact(&mut tail).unwrap();
    assert_eq!(tail, [0x5a; 4096]);
}

#[test]
fn manifest_layout_must_match_scanned_partitions() {
    let part = raven_proto_block::gpt::Partition {
        index: 1,
        start_lba: 2048,
        last_lba: 4095,
        name: "BOOT".into(),
    };
    let mut meta = serde_json::json!([{"index":1,"name":"BOOT","start_lba":2048,"sectors":2048}]);
    assert!(layout_matches(std::slice::from_ref(&part), &meta));
    meta[0]["sectors"] = 2049.into();
    assert!(!layout_matches(&[part], &meta));
}

#[test]
fn exact_confirmation_only() {
    let token = "ERASE /dev/sdb 1001 23";
    assert!(confirmed("ERASE /dev/sdb 1001 23\n", token));
    for line in [
        "",
        "yes\n",
        "ERASE /dev/sdc 1001 23\n",
        "ERASE /dev/sdb 1001 23 \n",
        "ERASE /dev/sdb 1001 23",
    ] {
        assert!(!confirmed(line, token));
    }
}
use std::io::{Cursor, Read, Seek, Write};

#[test]
fn refuse_empty_implicit_or_ambiguous_selection() {
    for input in ["", " ", "0", "y", "-1", "1 2", "2"] {
        assert!(selection(input, 1).is_err());
    }
    assert_eq!(selection("1\n", 1).unwrap(), 0);
    assert!(selection("1", 0).is_err());
}

#[test]
fn bad_hash_cannot_reach_discovery() {
    let layout = serde_json::Value::Null;
    assert!(validate(b"not an image", &"0".repeat(64), &layout).is_err());
    assert!(validate(b"not an image", &hash(b"not an image"), &layout).is_err());
}

#[test]
fn complete_copy_preserves_tail_and_detects_capacity_or_removal() {
    let mut disk = tempfile::tempfile().unwrap();
    disk.write_all(&[7; 8192]).unwrap();
    disk.rewind().unwrap();
    let image = vec![42; 4096];
    assert!(transfer(&mut disk, &image, 4095, |_| Ok(()), |_| Ok(())).is_err());
    assert!(transfer(&mut disk, &image, 8192, |_| bail!("removed"), |_| Ok(())).is_err());
    transfer(&mut disk, &image, 8192, |_| Ok(()), |d| Ok(d.sync_all()?)).unwrap();
    disk.rewind().unwrap();
    let mut bytes = vec![];
    disk.read_to_end(&mut bytes).unwrap();
    assert_eq!(&bytes[..4096], image);
    assert_eq!(&bytes[4096..], &[7; 4096]);
}

#[test]
fn flush_failure_and_readback_mismatch_are_fatal() {
    let mut d = Cursor::new(vec![0; 4096]);
    assert!(transfer(&mut d, &[1; 4096], 4096, |_| Ok(()), |_| bail!("flush")).is_err());
    assert!(
        transfer(
            &mut d,
            &[1; 4096],
            4096,
            |_| Ok(()),
            |d| {
                d.get_mut()[512] ^= 1;
                Ok(())
            }
        )
        .is_err()
    );
}

#[test]
fn short_or_interrupted_write_aborts() {
    struct Fault(Cursor<Vec<u8>>);
    impl Write for Fault {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            if self.0.position() > 0 {
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            self.0.write(&b[..b.len() / 2])
        }
        fn flush(&mut self) -> std::io::Result<()> {
            panic!("must abort")
        }
    }
    impl Read for Fault {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            panic!("must abort")
        }
    }
    impl Seek for Fault {
        fn seek(&mut self, p: std::io::SeekFrom) -> std::io::Result<u64> {
            self.0.seek(p)
        }
    }
    let mut d = Fault(Cursor::new(vec![]));
    for _ in 0..2 {
        assert!(transfer(&mut d, &[1; 4096], 4096, |_| Ok(()), |_| Ok(())).is_err());
    }
}
