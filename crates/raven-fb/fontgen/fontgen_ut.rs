// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the build-time Terminus BDF converter.

use super::*;
use std::format;
use std::vec;
use std::vec::Vec;

fn font_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("terminus")
}

#[test]
fn selected_strikes_are_native_terminus_sizes() {
    let sizes: Vec<(u16, u16)> = STRIKES
        .iter()
        .map(|strike| (strike.width, strike.height))
        .collect();
    assert_eq!(sizes, vec![(6, 12), (8, 16), (10, 20), (12, 24), (16, 32)]);
    for strike in STRIKES {
        assert!(font_dir().join("bdf").join(strike.regular).is_file());
        assert!(font_dir().join("bdf").join(strike.bold).is_file());
    }
}

#[test]
fn parse_bdf_preserves_exact_terminus_pixels_and_metrics() {
    let face = read_bdf(&font_dir().join("bdf/ter-u16n.bdf")).expect("valid BDF");
    assert_eq!((face.width, face.height), (8, 16));
    assert_eq!((face.ascent, face.descent), (12, 4));
    assert_eq!(face.row_bytes, 1);
    assert_eq!(face.glyphs.len(), 1356);
    let a = face.glyphs.get(&u32::from('A')).expect("A glyph");
    assert_eq!(
        a,
        &vec![
            0x00, 0x00, 0x3c, 0x42, 0x42, 0x42, 0x42, 0x7e, 0x42, 0x42, 0x42, 0x42, 0x00, 0x00,
            0x00, 0x00
        ]
    );
    let horizontal = face.glyphs.get(&0x2500).expect("box horizontal");
    assert_eq!(horizontal[7], 0xff);
    assert!(
        horizontal
            .iter()
            .enumerate()
            .all(|(row, byte)| { if row == 7 { *byte == 0xff } else { *byte == 0 } })
    );
}

#[test]
fn each_glyph_must_advance_one_full_native_cell() {
    let source = fs::read_to_string(font_dir().join("bdf/ter-u20n.bdf")).unwrap();
    for replacement in ["DWIDTH 12 0", "DWIDTH 10 1", "", "DWIDTH 10 0\nDWIDTH 10 0"] {
        let changed = source.replacen("DWIDTH 10 0", replacement, 1);
        assert!(parse_bdf(&changed).is_err(), "{replacement}");
    }
}

#[test]
fn parse_bdf_rejects_truncated_or_malformed_glyphs() {
    let source = fs::read_to_string(font_dir().join("bdf/ter-u12n.bdf")).expect("BDF text");
    let truncated = source.replace("CHARS 1356", "CHARS 1355");
    assert!(parse_bdf(&truncated).is_err());
    let malformed = "FONTBOUNDINGBOX 8 8 0 0\nFONT_ASCENT 8\nFONT_DESCENT 0\nCHARS 1\n\
                     STARTCHAR broken\nENCODING 65\nBBX 8 8 0 0\nBITMAP\n00\nENDCHAR\n";
    assert!(parse_bdf(malformed).is_err());
    assert!(parse_bdf("FONTBOUNDINGBOX nope").is_err());
    assert!(parse_bdf("").is_err());
}

#[test]
fn generate_emits_shared_lookup_and_compact_face_binaries() {
    let out = std::env::temp_dir().join(format!("raven-fb-fontgen-{}", std::process::id()));
    let _ = fs::remove_dir_all(&out);
    generate(&font_dir(), &out).expect("generate");
    let tables = fs::read_to_string(out.join("terminus_tables.rs")).expect("tables.rs");
    assert!(tables.contains("TERMINUS_CODEPOINTS"));
    assert!(tables.contains("FONT_U12N"));
    assert!(tables.contains("FONT_U16B"));
    assert!(tables.contains("FONT_U20N"));
    assert!(tables.contains("FONT_U24B"));
    assert!(tables.contains("FONT_U32N"));
    assert!(tables.contains("SIL Open Font License 1.1"));
    assert!(tables.contains("TERMINUS_CODEPOINTS, glyphs:"));
    for (stem, width, height) in [
        ("u12", 6u16, 12u16),
        ("u16", 8, 16),
        ("u20", 10, 20),
        ("u24", 12, 24),
        ("u32", 16, 32),
    ] {
        let row_bytes = usize::from(width.div_ceil(8));
        let expected = 1356 * row_bytes * usize::from(height);
        for weight in ["n", "b"] {
            let path = out.join(format!("terminus_{stem}{weight}.bin"));
            let bytes = fs::read(&path).expect("glyph binary");
            assert_eq!(bytes.len(), expected, "{}", path.display());
        }
    }
    let _ = fs::remove_dir_all(&out);
}
