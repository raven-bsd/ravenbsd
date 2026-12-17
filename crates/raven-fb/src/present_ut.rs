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
fn readable_cells_and_complete_safe_area_at_hd_and_uhd() {
    for (width, height, scale) in [(1280, 720, 1), (1920, 1080, 2), (3840, 2160, 4)] {
        let layout = ConsoleLayout::new(width, height).expect("layout");
        assert_eq!(layout.scale, scale);
        assert!(layout.columns() >= 80);
        assert!(layout.rows() >= 24);
        assert!(layout.x >= width.div_ceil(20));
        assert!(layout.y >= height.div_ceil(20));
        assert!(layout.x + layout.width * scale <= width - width.div_ceil(20));
        assert!(layout.y + layout.height * scale <= height - height.div_ceil(20));
        assert!((layout.width * layout.height * 4) as usize <= BUFFER_BYTES);
    }
    assert_eq!(ConsoleLayout::new(0, 0), None);
    assert_eq!(ConsoleLayout::new(1, 1), None);
}

#[test]
fn pixel_exact_scaling_keeps_borders_padding_and_last_cell_intact() {
    let (width, height, pitch) = (1920, 1080, 1920 * 4 + 64);
    let layout = ConsoleLayout::new(width, height).expect("layout");
    let mut shadow = vec![0; (layout.width * layout.height * 4) as usize];
    let mut scanout = vec![0x42; (pitch * height) as usize];
    let mut source = buffer(&mut shadow, layout.width, layout.height, layout.width * 4);
    let mut target = buffer(&mut scanout, width, height, pitch);
    let mut text = TextConsole::new(&source).expect("text");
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
        let mut text = TextConsole::new(&source).expect("text");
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
        let mut expected_text = TextConsole::new(&expected).expect("text");
        expected_text.clear(&mut expected).expect("clear");
        expected_text
            .write(&mut expected, redraw.as_bytes())
            .expect("whole write");
        assert_eq!(source.pixels, expected.pixels, "split versus whole");
    }
}

#[test]
fn boot_timestamps_and_welcome_are_rendered_inside_the_safe_area() {
    let layout = ConsoleLayout::new(3840, 2160).expect("layout");
    let mut pixels = vec![0; (layout.width * layout.height * 4) as usize];
    let mut source = buffer(&mut pixels, layout.width, layout.height, layout.width * 4);
    let mut text = TextConsole::new(&source).expect("text");
    text.clear(&mut source).expect("clear");
    let boot = raven_boot_console::Console::new();
    let mut line = std::string::String::new();
    boot.diagnostic(&mut line, 1230, b"consd: ready")
        .expect("diagnostic");
    text.write(&mut source, line.as_bytes()).expect("boot");
    text.write(&mut source, b"Welcome to RavenBSD\r\nlogin: \x1b[?25l")
        .expect("greeting");
    // Compare every glyph pixel of the timestamp and greeting, including their first column.
    for (row, contents) in [(0, "001.23"), (1, "Welcome to RavenBSD"), (2, "login: ")] {
        for (column, byte) in contents.bytes().enumerate() {
            let glyph = crate::font::glyph(byte);
            for (y, bits) in glyph.data.iter().enumerate() {
                for x in 0..8 {
                    let offset = ((row * 16 + y) * layout.width as usize + column * 8 + x) * 4;
                    let expected = if bits & (0x80 >> x) != 0 { 0xff } else { 0 };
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
