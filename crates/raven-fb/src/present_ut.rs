// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use crate::PixelFormat;
use crate::text::TextConsole;
use std::{format, vec};

fn buffer(pixels: &mut [u8], width: u32, height: u32, pitch: u32) -> ScreenBuffer<'_> {
    ScreenBuffer {
        pixels,
        width,
        height,
        pitch,
        format: PixelFormat::Rgb888,
    }
}

#[test]
fn automatic_readability_accounts_for_density_only_when_plausible() {
    let panel = |mm| ConsoleLayout::select(1024, 600, mm, FontPreference::Automatic).unwrap();
    let normal = panel(Some((221, 130)));
    assert_eq!(normal.winsize(), [30, 102, 1020, 600]);
    assert_eq!((normal.font.width(), normal.font.height()), (10, 20));
    let small = panel(Some((154, 90)));
    assert_eq!(small.winsize(), [25, 85, 1020, 600]);
    for mm in [
        None,
        Some((0, 0)),
        Some((20, 12)),
        Some((150, 50)),
        Some((9999, 6000)),
    ] {
        assert_eq!(panel(mm), normal);
    }
}

#[test]
fn font_preferences_and_explicit_sizes_use_native_cells() {
    for (name, width) in [
        ("auto", 10),
        ("compact", 8),
        ("normal", 10),
        ("large", 12),
        ("6x12", 6),
        ("16x32", 16),
    ] {
        let pref = FontPreference::parse(name).unwrap();
        let layout = ConsoleLayout::select(1024, 600, None, pref).unwrap();
        assert_eq!(layout.font.width(), width);
        assert_eq!(layout.scale, 1);
        assert_eq!(layout.columns(), 1024 / width as u32);
    }
    for bad in ["10x21", "0x0", "12", "large!", "999x999"] {
        assert!(FontPreference::parse(bad).is_none());
    }
    let huge = ConsoleLayout::select(3840, 2160, None, FontPreference::parse("6x12").unwrap());
    assert_eq!(huge, ConsoleLayout::new(3840, 2160));
}

#[test]
fn all_profiles_keep_minimum_when_possible_and_use_full_cells() {
    for (w, h) in [
        (480, 300),
        (639, 400),
        (800, 600),
        (1024, 600),
        (1179, 661),
        (1920, 1080),
        (3840, 2160),
    ] {
        for pref in [
            FontPreference::Automatic,
            FontPreference::Compact,
            FontPreference::Normal,
            FontPreference::Large,
        ] {
            let l = ConsoleLayout::select(w, h, None, pref).unwrap();
            assert!(l.columns() >= 80 && l.rows() >= 25);
            assert_eq!(l.columns(), w / l.font.width() as u32);
            assert_eq!(l.rows(), h / l.font.height() as u32);
            assert_eq!((l.x, l.y), ((w - l.width) / 2, (h - l.height) / 2));
        }
    }
}

#[test]
fn native_strikes_fill_the_framebuffer_with_complete_cells() {
    for (width, height, font_width, font_height) in [
        (1024u32, 600u32, 10usize, 20usize),
        (1280u32, 720u32, 12usize, 24usize),
        (1920, 1080, 16, 32),
        (3840, 2160, 16, 32),
        (1024, 768, 10, 20),
        (800, 600, 8, 16),
        (640, 480, 6, 12),
    ] {
        let layout = ConsoleLayout::new(width, height).expect("layout");
        assert_eq!(layout.scale, 1, "{width}x{height} must use native pixels");
        assert_eq!(
            (layout.font.width(), layout.font.height()),
            (font_width, font_height),
            "{width}x{height} native strike"
        );
        assert_eq!(layout.columns(), width / font_width as u32);
        assert_eq!(layout.rows(), height / font_height as u32);
        assert!(layout.columns() >= 80, "{width}x{height} columns");
        assert!(layout.rows() >= 25, "{width}x{height} rows");
        assert_eq!(layout.x, (width - layout.width) / 2);
        assert_eq!(layout.y, (height - layout.height) / 2);
        assert!(layout.x * 2 + layout.width <= width);
        assert!(layout.y * 2 + layout.height <= height);
        assert!(
            layout.width.is_multiple_of(font_width as u32),
            "{width}x{height} columns multiple"
        );
        assert!(
            layout.height.is_multiple_of(font_height as u32),
            "{width}x{height} rows multiple"
        );
    }
    assert_eq!(ConsoleLayout::new(0, 0), None);
    assert_eq!(ConsoleLayout::new(1, 1), None);
    assert_eq!(ConsoleLayout::new(5, 5), None);
}

#[test]
fn only_subcell_remainders_are_centered() {
    let panel = ConsoleLayout::new(1024, 600).unwrap();
    assert_eq!((panel.columns(), panel.rows()), (102, 30));
    assert_eq!(
        (panel.width, panel.height, panel.x, panel.y),
        (1020, 600, 2, 0)
    );
    for (w, h) in [(6, 12), (1024, 600), (1031, 607), (1366, 768), (1920, 1080)] {
        let layout = ConsoleLayout::new(w, h).unwrap();
        let right = w - layout.width - layout.x;
        let bottom = h - layout.height - layout.y;
        assert!(layout.x.abs_diff(right) <= 1 && layout.y.abs_diff(bottom) <= 1);
        assert!(layout.x + right < layout.font.width() as u32);
        assert!(layout.y + bottom < layout.font.height() as u32);
    }
}

#[test]
fn every_native_advance_places_the_final_value_in_the_last_two_cells() {
    for font in fonts() {
        let (w, h) = (font.width(), font.height());
        let width = (120 * w + w - 1) as u32;
        let layout =
            ConsoleLayout::select(width, 600, None, FontPreference::Explicit(w, h)).unwrap();
        assert_eq!(layout.columns(), 120);
        assert_eq!(layout.width as usize, 120 * w);
        let mut pixels = vec![0; (layout.width * layout.height * 4) as usize];
        let mut screen = buffer(&mut pixels, layout.width, layout.height, layout.width * 4);
        let mut console = TextConsole::with_font(&screen, layout.font).unwrap();
        let mut out = std::string::String::new();
        raven_boot_console::Console::with_columns(layout.columns() as usize)
            .diagnostic(
                &mut out,
                3430,
                format!("genet0: {}idle-errors=0", "x".repeat(81)).as_bytes(),
            )
            .unwrap();
        console.write(&mut screen, out.as_bytes()).unwrap();
        assert_eq!(console.cursor(), (0, 1), "{w}x{h}");
        let mut cells = vec![crate::cell::PaintCell::EMPTY; 120 * layout.rows() as usize];
        assert!(console.copy_cells(&mut cells));
        assert_eq!((cells[118].character, cells[119].character), ('=', '0'));
    }
}

#[test]
fn boot_enclosure_uses_the_usable_grid_without_extra_autowrap_rows() {
    for (width, height, columns) in [
        (1024, 600, 102),
        (1280, 720, 106),
        (1920, 1080, 120),
        (3840, 2160, 240),
    ] {
        let layout = ConsoleLayout::new(width, height).unwrap();
        assert_eq!(layout.columns(), columns);
        let mut pixels = vec![0; (layout.width * layout.height * 4) as usize];
        let mut screen = buffer(&mut pixels, layout.width, layout.height, layout.width * 4);
        let mut text = TextConsole::with_font(&screen, layout.font).unwrap();
        text.clear(&mut screen).unwrap();
        let mut console = raven_boot_console::Console::with_columns(columns as usize);
        console.ascii = true;
        let mut transcript = std::string::String::new();
        console.heading(&mut transcript).unwrap();
        console
            .diagnostic(
                &mut transcript,
                1234,
                format!("devd: {}", "x".repeat(2 * (columns as usize - 28))).as_bytes(),
            )
            .unwrap();
        console.finish(&mut transcript).unwrap();
        for byte in transcript.bytes() {
            text.write(&mut screen, &[byte]).unwrap();
        }
        assert_eq!(
            text.cursor(),
            (0, 5),
            "unexpected extra wrap at {width}x{height}"
        );
    }
}

#[test]
fn pixel_exact_scaling_keeps_borders_padding_and_last_cell_intact() {
    let (width, height, pitch) = (1024, 600, 1024 * 4 + 64);
    let layout = ConsoleLayout::new(width, height).expect("layout");
    let mut shadow = vec![0; (layout.width * layout.height * 4) as usize];
    let mut scanout = vec![0x42; (pitch * height) as usize];
    let mut source = buffer(&mut shadow, layout.width, layout.height, layout.width * 4);
    let mut target = buffer(&mut scanout, width, height, pitch);
    let mut text = TextConsole::with_font(&source, layout.font).expect("text");
    text.clear(&mut source).expect("clear");
    let sequence = format!("A\x1b[{};{}HZ\x1b[?25l", layout.rows(), layout.columns());
    text.write(&mut source, sequence.as_bytes()).expect("write");
    let dirty = DirtyRows {
        first: 0,
        last: layout.height - 1,
    };
    assert!(
        present(&source, &mut target, layout, dirty)
            .expect("present")
            .is_some()
    );
    for y in 0..height {
        for x in 0..width {
            let offset = (y * pitch + x * 4) as usize;
            let actual = &target.pixels[offset..offset + 4];
            if x >= layout.x
                && x < layout.x + layout.width * layout.scale
                && y >= layout.y
                && y < layout.y + layout.height * layout.scale
            {
                let source_x = (x - layout.x) / layout.scale;
                let source_y = (y - layout.y) / layout.scale;
                let offset = ((source_y * layout.width + source_x) * 4) as usize;
                assert_eq!(actual, &source.pixels[offset..offset + 4], "{x},{y}");
            } else {
                assert_eq!(actual, &[0x42; 4], "border {x},{y}");
            }
        }
        assert!(
            target.pixels[(y * pitch + width * 4) as usize..((y + 1) * pitch) as usize]
                .iter()
                .all(|byte| *byte == 0x42),
            "pitch padding"
        );
    }
    assert_eq!(
        present(&source, &mut target, layout, dirty).expect("repeat"),
        None
    );
}

#[test]
fn synchronized_redraw_never_presents_the_erased_prompt_across_any_split() {
    for chunk_size in [1, 2, 7, 256, 4096] {
        let layout = ConsoleLayout::new(1920, 1080).expect("layout");
        let mut shadow = vec![0; (layout.width * layout.height * 4) as usize];
        let mut scanout = vec![0; 1920 * 1080 * 4];
        let mut source = buffer(&mut shadow, layout.width, layout.height, layout.width * 4);
        let mut target = buffer(&mut scanout, 1920, 1080, 1920 * 4);
        let mut text = TextConsole::with_font(&source, layout.font).expect("text");
        text.clear(&mut source).expect("clear");
        let dirty = text
            .write(&mut source, b"raven$ echo original")
            .expect("write");
        present(&source, &mut target, layout, dirty).expect("initial");
        let before = target.pixels.to_vec();
        let long = "x".repeat(300);
        let redraw = format!("\x1b[?2026h\r\x1b[Jraven$ {long}\r\x1b[25C\x1b[?2026l");
        let mut pending = DirtyRows { first: 0, last: 0 };
        let mut processed = 0;
        for chunk in redraw.as_bytes().chunks(chunk_size) {
            let dirty = text.write(&mut source, chunk).expect("chunk");
            pending.first = pending.first.min(dirty.first);
            pending.last = pending.last.max(dirty.last);
            processed += chunk.len();
            if text.presentation_ready() {
                present(&source, &mut target, layout, pending).expect("present");
            }
            if processed < redraw.len() {
                assert_eq!(
                    target.pixels, before,
                    "intermediate redraw, split={chunk_size}"
                );
            }
        }
        assert_ne!(target.pixels, before);
        assert_eq!(text.cursor().0, 25);
        let mut expected = vec![0; (layout.width * layout.height * 4) as usize];
        let mut expected = buffer(&mut expected, layout.width, layout.height, layout.width * 4);
        let mut expected_text = TextConsole::with_font(&expected, layout.font).expect("text");
        expected_text.clear(&mut expected).expect("clear");
        expected_text
            .write(&mut expected, redraw.as_bytes())
            .expect("whole write");
        assert_eq!(source.pixels, expected.pixels, "split versus whole");
    }
}

#[test]
fn boot_timestamps_and_welcome_are_rendered_inside_the_full_cell_area() {
    let layout = ConsoleLayout::new(3840, 2160).expect("layout");
    let mut pixels = vec![0; (layout.width * layout.height * 4) as usize];
    let mut source = buffer(&mut pixels, layout.width, layout.height, layout.width * 4);
    let mut text = TextConsole::with_font(&source, layout.font).expect("text");
    text.clear(&mut source).expect("clear");
    let boot = raven_boot_console::Console::new();
    let mut line = std::string::String::new();
    boot.diagnostic(&mut line, 1230, b"consd: ready")
        .expect("diagnostic");
    text.write(&mut source, line.as_bytes()).expect("boot");
    text.write(&mut source, b"Welcome to RavenBSD\r\nlogin: \x1b[?25l")
        .expect("greeting");
    // Compare every native glyph pixel of the timestamp and greeting, including their first column.
    let cell_width = layout.font.width();
    let cell_height = layout.font.height();
    assert_eq!(layout.scale, 1);
    for (row, contents) in [(0, "001.23"), (1, "Welcome to RavenBSD"), (2, "login: ")] {
        for (column, character) in contents.chars().enumerate() {
            for y in 0..cell_height {
                let bits = layout.font.glyph_row(character, y, false);
                for x in 0..cell_width {
                    let offset =
                        ((row * cell_height + y) * layout.width as usize + column * cell_width + x)
                            * 4;
                    let expected = if bits & (1u32 << (cell_width - 1 - x)) != 0 {
                        0xff
                    } else {
                        0
                    };
                    assert_eq!(source.pixels[offset], expected, "row={row}, col={column}");
                }
            }
        }
    }
}

#[test]
fn oversize_or_incompatible_present_is_rejected() {
    let mut source = vec![0; 16 * 32 * 4];
    let source = buffer(&mut source, 16, 32, 64);
    let mut target = vec![0; 16 * 32 * 4];
    let mut target = buffer(&mut target, 16, 32, 64);
    let layout = ConsoleLayout {
        width: 16,
        height: 32,
        scale: 2,
        x: 0,
        y: 0,
        font: crate::font::default_font(),
    };
    assert_eq!(
        present(
            &source,
            &mut target,
            layout,
            DirtyRows { first: 0, last: 31 }
        ),
        Err(TextError::ScreenTooSmall)
    );
}
