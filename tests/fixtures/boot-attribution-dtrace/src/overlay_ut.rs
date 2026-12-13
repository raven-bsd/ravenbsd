// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

#[test]
fn overlay_preserves_opaque_paths_bytes_mode_mtime_and_epoch() {
    let mut builder = InitfsBuilder::new().with_image_epoch(1234);
    builder
        .add_file_bytes_with_mtime(b"/opaque-\xff", b"sentinel", 0o640, 5678)
        .unwrap();
    builder
        .add_file_with_mtime("/bin/existing", b"binary", 0o755, 1234)
        .unwrap();
    let source = builder.build();
    let image = Initfs::parse(&source).unwrap();
    let result = overlay(&image, BTreeMap::new()).unwrap();
    assert!(
        result == source,
        "overlay changed an untouched byte-path image at {:?}",
        result.iter().zip(&source).position(|(a, b)| a != b),
    );
}
