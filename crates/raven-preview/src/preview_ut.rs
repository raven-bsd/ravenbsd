// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

#[test]
fn rgb888_conversion_crop_and_nearest_neighbour_preserve_exact_pixels() {
    let mut scanout = vec![0u8; 3 * 2 * 4];
    for (index, pixel) in scanout.chunks_exact_mut(4).enumerate() {
        pixel[0] = index as u8;
        pixel[1] = (index as u8).wrapping_mul(2);
        pixel[2] = (index as u8).wrapping_mul(3);
        pixel[3] = 0xff;
    }
    let image = RgbImage::from_rgb888(&scanout, 3, 2, 12).unwrap();
    assert_eq!(image.width(), 3);
    assert_eq!(image.height(), 2);
    assert_eq!(image.pixels().len(), 18);
    let cropped = image.crop(1, 0, 2, 2).unwrap();
    let enlarged = cropped.nearest_neighbour(2).unwrap();
    assert_eq!((enlarged.width(), enlarged.height()), (4, 4));
    assert_eq!(
        &enlarged.pixels()[..12],
        &enlarged.pixels()[12..24],
        "row replication"
    );
    assert_eq!(&enlarged.pixels()[..3], &cropped.pixels()[..3]);
    assert_eq!(&enlarged.pixels()[3..6], &cropped.pixels()[..3]);
    assert_eq!(&enlarged.pixels()[6..9], &cropped.pixels()[3..6]);
    assert!(image.crop(2, 1, 2, 1).is_err());
    assert!(image.nearest_neighbour(0).is_err());
}

#[test]
fn png_writer_emits_valid_lossless_signature_chunks_and_compressed_pixels() {
    let image = RgbImage {
        width: 2,
        height: 2,
        pixels: vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255],
    };
    let dir = std::env::temp_dir().join(format!("raven-preview-{}", std::process::id()));
    let path = dir.join("preview.png");
    image.write_png(&path).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(&bytes[12..16], b"IHDR");
    assert_eq!(&bytes[bytes.len() - 8..bytes.len() - 4], b"IEND");
    assert!(bytes.len() > 40);
    let _ = std::fs::remove_dir_all(dir);
}
