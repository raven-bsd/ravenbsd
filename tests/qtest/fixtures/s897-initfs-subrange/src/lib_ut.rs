// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the verified initfs witness and the subrange mapping authority.

use super::*;
use raven_initfs::InitfsBuilder;

const PAGE: u64 = 4096;

/// Build one strict initfs image with a single `payload` file at `/init`.
fn image(payload: &[u8]) -> Vec<u8> {
    let mut builder = InitfsBuilder::new();
    builder
        .add_file("/init", payload, 0o755)
        .expect("valid fixture path");
    builder.build()
}

/// Publish `bytes` as the boot image and run the one-shot strict parse.
fn publish(bytes: &'static [u8]) {
    memory::paging::set_initfs(bytes.as_ptr() as u64, bytes.len() as u64);
    initfs::init();
}

#[test]
fn verified_witness_exposes_the_archive_length() {
    let image: &'static [u8] = Box::leak(image(b"s897-verified-payload").into_boxed_slice());
    let length = image.len() as u64;
    publish(image);

    assert_eq!(verified_len(), Some(length));
    assert_eq!(verified_range(0, PAGE), Some(length));
    assert_eq!(verified_range(length - PAGE, PAGE), Some(length));
}

#[test]
fn unverified_image_has_no_mapping_authority() {
    // The structure parses but one payload byte fails its CRC, so the strict parse must not
    // produce a witness and the mapping authority stays closed.
    let mut bytes = image(b"s897-corrupt-payload");
    bytes[PAGE as usize] ^= 0xFF;
    let image: &'static [u8] = Box::leak(bytes.into_boxed_slice());
    publish(image);

    assert_eq!(verified_len(), None);
    assert_eq!(verified_range(0, PAGE), None);
}

#[test]
fn subrange_must_lie_inside_the_verified_archive() {
    let image: &'static [u8] = Box::leak(image(b"s897-subrange-payload").into_boxed_slice());
    let length = image.len() as u64;
    publish(image);

    assert_eq!(verified_range(0, length), Some(length));
    assert_eq!(verified_range(length, PAGE), None);
    assert_eq!(verified_range(length - PAGE, 2 * PAGE), None);
    assert_eq!(verified_range(u64::MAX - 1, PAGE), None);
    assert_eq!(verified_range(0, 0), None);
}
