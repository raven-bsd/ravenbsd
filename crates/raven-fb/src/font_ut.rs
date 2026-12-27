// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the native Terminus console fonts and procedural fallbacks.

use super::*;
use std::vec;
use std::vec::Vec;

fn rows(font: &BitmapFont, character: char) -> Vec<u32> {
    (0..font.height())
        .map(|row| font.glyph_row(character, row))
        .collect()
}

fn row_has_ink(bits: u32) -> bool {
    bits != 0
}

fn width_bit(bits: u32, width: usize, x: usize) -> bool {
    width > 0 && x < width && bits & (1u32 << (width - 1 - x)) != 0
}

#[test]
fn printable_ascii_has_a_full_glyph() {
    for character in FIRST_ASCII..=LAST_ASCII {
        let glyph = glyph(character);
        assert_eq!(glyph.width, 8, "byte 0x{character:02x}");
        assert_eq!(glyph.height, 16, "byte 0x{character:02x}");
        assert_eq!(glyph.data.len(), FONT_HEIGHT, "byte 0x{character:02x}");
    }
}

#[test]
fn a_known_glyph_is_non_blank() {
    let a = glyph(b'A');
    assert!(a.data.iter().any(|row| *row != 0), "the A glyph is blank");
    assert_ne!(a.data, glyph(b' ').data, "A and space are identical");
}

#[test]
fn outside_ascii_uses_the_question_mark_replacement() {
    let replacement = glyph(REPLACEMENT).data;
    for character in [0x00, 0x09, 0x1f, 0x7f, 0x80, 0xff] {
        assert_eq!(glyph(character).data, replacement, "byte 0x{character:02x}");
    }
}

#[test]
fn default_font_is_native_terminus_8x16_with_exact_bdf_pixels() {
    let font = default_font();
    assert_eq!((font.width(), font.height()), (FONT_WIDTH, FONT_HEIGHT));
    assert_eq!((font.ascent(), font.descent()), (12, 4));
    let a = font.native_glyph('A').expect("native Terminus A");
    assert_eq!(a.width, 8);
    assert_eq!(a.height, 16);
    assert_eq!(
        a.data,
        &[
            0x00, 0x00, 0x3c, 0x42, 0x42, 0x42, 0x42, 0x7e, 0x42, 0x42, 0x42, 0x42, 0x00, 0x00,
            0x00, 0x00
        ]
    );
    let horizontal = rows(font.regular(), '─');
    assert_eq!(horizontal.iter().filter(|bits| **bits != 0).count(), 1);
    assert_eq!(horizontal[7], 0xff);
}

#[test]
fn selected_strikes_are_native_regular_and_bold_faces_with_shared_lookup() {
    let all = fonts();
    assert_eq!(all.len(), 5);
    let sizes: Vec<_> = all
        .iter()
        .map(|font| (font.width(), font.height()))
        .collect();
    assert_eq!(sizes, vec![(6, 12), (8, 16), (10, 20), (12, 24), (16, 32)]);
    for font in all {
        assert_eq!(font.regular().glyph_count(), 1356);
        assert_eq!(font.bold().glyph_count(), 1356);
        assert_eq!(font.regular().codepoints, font.bold().codepoints);
        assert!(
            font.regular()
                .codepoints
                .windows(2)
                .all(|pair| pair[0] < pair[1]),
            "Unicode lookup must be strictly sorted"
        );
        assert_eq!(font.regular().width(), font.width());
        assert_eq!(font.regular().height(), font.height());
        assert_eq!(font.bold().width(), font.width());
        assert_eq!(font.bold().height(), font.height());
        assert!(font.regular().has_native('A'));
        assert!(font.regular().has_native('Ж'));
        assert!(font.regular().has_native('Ω'));
        assert!(font.regular().has_native('é'));
        assert!(!font.regular().has_native('中'));
        assert_eq!(
            font.glyph_row('中', 0, false),
            font.glyph_row('?', 0, false)
        );
        assert!(font.has_glyph('?'));
        assert!(!font.has_glyph('中'));
    }
    let sizes = all
        .iter()
        .map(|font| (font.width(), font.height()))
        .collect::<Vec<_>>();
    assert_eq!(font_for_display_height(1080).width(), 12);
    assert_eq!(font_for_display_height(1080).height(), 24);
    assert_eq!(font_for_display_height(720).width(), 10);
    assert_eq!(font_for_display_height(720).height(), 20);
    assert_eq!(font_for_display_height(600).width(), 8);
    assert_eq!(font_for_display_height(480).width(), 6);
    assert_eq!(font_for_display_height(2160).width(), 16);
    assert_eq!(sizes.len(), 5);
}

#[test]
fn regular_and_bold_faces_preserve_distinct_native_bitmaps() {
    let font = default_font();
    assert!(font.regular().has_native('A'));
    assert!(font.bold().has_native('A'));
    assert_ne!(rows(font.regular(), 'A'), rows(font.bold(), 'A'));
    let bold_a = font.native_bold_glyph('A').expect("bold A");
    assert_eq!(bold_a.data.len(), font.height());
    assert!(bold_a.data.iter().any(|row| *row != 0));
    let regular_a = font.native_glyph('A').expect("regular A");
    assert_ne!(bold_a.data, regular_a.data);
}

#[test]
fn complete_box_drawing_and_block_elements_render_with_native_strikes() {
    for font in fonts() {
        for face in [font.regular(), font.bold()] {
            for cp in 0x2500..=0x259f {
                let ch = char::from_u32(cp).expect("Unicode scalar");
                assert!(font.has_glyph(ch), "U+{cp:04X} unsupported");
                let ink = rows(face, ch).into_iter().any(row_has_ink);
                assert!(ink, "U+{cp:04X} is blank");
            }
            for cp in 0x2800..=0x28ff {
                let ch = char::from_u32(cp).expect("Unicode scalar");
                assert!(face.has_native(ch), "braille U+{cp:04X} not native");
            }
            assert!(rows(face, '\u{28ff}').into_iter().any(row_has_ink));
        }
    }
}

#[test]
fn procedural_box_dashes_follow_native_stroke_geometry() {
    for font in fonts() {
        for face in [font.regular(), font.bold()] {
            let horizontal_light = rows(face, '─');
            let horizontal_heavy = rows(face, '━');
            let vertical_light = rows(face, '│');
            let vertical_heavy = rows(face, '┃');
            for ch in ['\u{2504}', '\u{2505}', '\u{254c}', '\u{254d}'] {
                let rendered = rows(face, ch);
                assert!(rendered.iter().any(|bits| *bits != 0), "{ch}");
                let probe = if matches!(ch, '\u{2505}' | '\u{254d}') {
                    &horizontal_heavy
                } else {
                    &horizontal_light
                };
                for (row, bits) in rendered.iter().enumerate() {
                    assert_eq!(
                        bits & !probe[row],
                        0,
                        "{ch} row {row} leaves the native horizontal rows"
                    );
                }
            }
            for ch in ['\u{2506}', '\u{2507}', '\u{254e}', '\u{254f}'] {
                let rendered = rows(face, ch);
                assert!(rendered.iter().any(|bits| *bits != 0), "{ch}");
                let probe = if matches!(ch, '\u{2507}' | '\u{254f}') {
                    &vertical_heavy
                } else {
                    &vertical_light
                };
                for (row, bits) in rendered.iter().enumerate() {
                    assert_eq!(
                        bits & !probe[row],
                        0,
                        "{ch} row {row} leaves the native vertical columns"
                    );
                }
            }
        }
    }
}

#[test]
fn adjacent_and_mixed_box_cells_join_pixel_perfectly() {
    for font in fonts() {
        for bold in [false, true] {
            let face = font.face(bold);
            let width = face.width();
            let height = face.height();
            let right_edge = |ch: char, row: usize| -> bool {
                width_bit(face.glyph_row(ch, row), width, width - 1)
            };
            let left_edge =
                |ch: char, row: usize| -> bool { width_bit(face.glyph_row(ch, row), width, 0) };
            for row in 0..height {
                for (left, right) in [
                    ('┌', '─'),
                    ('─', '┐'),
                    ('└', '─'),
                    ('─', '┘'),
                    ('╭', '─'),
                    ('─', '╮'),
                    ('╰', '─'),
                    ('─', '╯'),
                    ('├', '─'),
                    ('─', '┤'),
                    ('┬', '─'),
                    ('─', '┴'),
                    ('┼', '─'),
                ] {
                    assert_eq!(
                        right_edge(left, row),
                        left_edge(right, row),
                        "{width}x{height} bold={bold} `{left}{right}` row={row}"
                    );
                }
            }
            for (top, bottom) in [
                ('│', '│'),
                ('┌', '│'),
                ('╭', '│'),
                ('│', '└'),
                ('│', '╰'),
                ('├', '│'),
                ('│', '┤'),
                ('┼', '│'),
            ] {
                assert_eq!(
                    face.glyph_row(top, height - 1),
                    face.glyph_row(bottom, 0),
                    "{width}x{height} bold={bold} `{top}` over `{bottom}`"
                );
            }
            // The missing box-drawing fallbacks keep the native row/column geometry as well.
            for (ch, reference) in [('\u{254e}', '│'), ('\u{254f}', '┃')] {
                let reference_bits = face.glyph_row(reference, 0);
                for bits in rows(face, ch) {
                    assert_eq!(bits & !reference_bits, 0);
                }
            }
        }
    }
}

#[test]
fn ui_icons_have_consistent_procedural_fallbacks_only_where_terminus_lacks_them() {
    let missing = [
        '\u{25a3}', '\u{25b8}', '\u{25be}', '\u{2610}', '\u{2611}', '\u{2699}',
    ];
    for font in fonts() {
        for bold in [false, true] {
            let face = font.face(bold);
            let replacement = rows(face, '?');
            for ch in missing {
                assert!(!face.has_native(ch), "{ch} unexpectedly native");
                let rendered = rows(face, ch);
                assert!(rendered.iter().any(|bits| *bits != 0), "{ch} blank");
                assert_ne!(rendered, replacement, "{ch} equals replacement");
                assert!(font.has_glyph(ch), "{ch} not reported supported");
            }
            // Upstream Terminus includes native Powerline separators; retain those native
            // pixels rather than overriding them with the procedural fallback.
            let e0b0 = rows(face, '\u{e0b0}');
            let e0b2 = rows(face, '\u{e0b2}');
            let width = face.width();
            assert!(face.has_native('\u{e0b0}'));
            assert!(face.has_native('\u{e0b2}'));
            for row in 0..face.height() {
                assert_ne!(e0b0[row], 0, "powerline row {row} must span the cell");
                assert_ne!(e0b2[row], 0, "powerline row {row} must span the cell");
                let mirrored = e0b0[row].reverse_bits() >> (32 - width);
                assert_eq!(e0b2[row], mirrored, "powerline mirror row {row}");
            }
        }
    }
    // Missing block element fallbacks have the expected one-eighth extent.
    for font in fonts() {
        let width = font.width();
        let height = font.height();
        let upper = rows(font.regular(), '\u{2594}');
        let expected_rows = (height / 8).max(1);
        for (row, bits) in upper.iter().enumerate() {
            let expected = if row < expected_rows {
                width_mask(width)
            } else {
                0
            };
            assert_eq!(*bits, expected, "U+2594 row {row}");
        }
        let right = rows(font.regular(), '\u{2595}');
        let expected_columns = (width / 8).max(1).min(width);
        let expected = width_mask(expected_columns);
        assert!(right.iter().all(|bits| *bits == expected));
    }
}

#[test]
fn raven_runtime_ui_and_prompt_code_points_are_covered() {
    let runtime = [
        '\u{00b7}', '\u{2013}', '\u{2014}', '\u{2022}', '\u{2026}', '\u{2039}', '\u{203a}',
        '\u{2190}', '\u{2191}', '\u{2192}', '\u{2193}', '\u{2500}', '\u{2502}', '\u{2503}',
        '\u{251c}', '\u{256d}', '\u{256e}', '\u{256f}', '\u{2570}', '\u{2571}', '\u{2588}',
        '\u{2591}', '\u{25a0}', '\u{25a3}', '\u{25b2}', '\u{25b6}', '\u{25b8}', '\u{25bc}',
        '\u{25be}', '\u{25c6}', '\u{2610}', '\u{2611}', '\u{2699}', '\u{28ff}', '\u{e0a0}',
        '\u{e0b0}', '\u{e0b2}',
    ];
    for font in fonts() {
        for ch in runtime {
            assert!(
                font.has_glyph(ch),
                "runtime U+{:04X} unsupported",
                ch as u32
            );
            let ink = (0..font.height()).any(|row| font.glyph_row(ch, row, false) != 0);
            assert!(ink, "runtime U+{:04X} blank", ch as u32);
        }
    }
}

#[test]
fn unsupported_unicode_uses_the_same_replacement_glyph_in_every_face() {
    for font in fonts() {
        let replacement = rows(font.regular(), '?');
        for ch in ['中', '🐍', '\u{1f980}', '\u{10ffff}'] {
            assert_eq!(rows(font.regular(), ch), replacement, "{ch}");
            assert_eq!(rows(font.bold(), ch), rows(font.bold(), '?'), "bold {ch}");
            assert!(!font.has_glyph(ch));
        }
    }
}
