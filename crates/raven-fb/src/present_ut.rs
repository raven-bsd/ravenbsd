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
    for (width, height, font_width, font_height) in [
        (1280u32, 720u32, 10usize, 20usize),
        (1920, 1080, 12, 24),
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
        assert_eq!(layout.columns(), layout.width / font_width as u32);
        assert_eq!(layout.rows(), layout.height / font_height as u32);
        assert!(layout.columns() >= 80, "{width}x{height} columns");
        assert!(layout.rows() >= 25, "{width}x{height} rows");
        assert!(layout.x >= width.div_ceil(20));
        assert!(layout.y >= height.div_ceil(20));
        assert!(layout.x + layout.width <= width - width.div_ceil(20));
        assert!(layout.y + layout.height <= height - height.div_ceil(20));
        assert!((layout.width * layout.height * 4) as usize <= BUFFER_BYTES);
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
fn boot_enclosure_uses_the_usable_grid_without_extra_autowrap_rows() {
    for (width, height, columns) in [(1280, 720, 115), (1920, 1080, 144), (3840, 2160, 120)] {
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
    let (width, height, pitch) = (1920, 1080, 1920 * 4 + 64);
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
fn boot_timestamps_and_welcome_are_rendered_inside_the_safe_area() {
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

#[test]
fn cached_present_reads_logical_history_and_writes_only_the_changed_rectangle() {
    let layout = ConsoleLayout::new(1920, 1080).unwrap();
    let mut shadow = vec![0; (layout.width * layout.height * 4) as usize];
    let mut previous = shadow.clone();
    let mut scanout = vec![0x42; 1920 * 1080 * 4];
    let mut source = buffer(&mut shadow, layout.width, layout.height, layout.width * 4);
    let mut text = TextConsole::with_font(&source, layout.font).unwrap();
    text.clear(&mut source).unwrap();
    text.write(&mut source, b"\x1b[?25l").unwrap();
    let mut target = buffer(&mut scanout, 1920, 1080, 1920 * 4);
    let all = DirtyRows {
        first: 0,
        last: layout.height - 1,
    };
    present_cached(&source, &mut previous, &mut target, layout, all, false).unwrap();
    let before = target.pixels.to_vec();
    let dirty = text.write(&mut source, b"\x1b[15;50HA").unwrap();
    let rect = present_cached(&source, &mut previous, &mut target, layout, dirty, true)
        .unwrap()
        .unwrap();
    assert!(
        rect.width <= layout.font.width() as u32 && rect.height <= layout.font.height() as u32,
        "{rect:?}"
    );
    for y in 0..1080 {
        for x in 0..1920 {
            if x < rect.x || x >= rect.x + rect.width || y < rect.y || y >= rect.y + rect.height {
                let off = (y * 1920 + x) as usize * 4;
                assert_eq!(&target.pixels[off..off + 4], &before[off..off + 4]);
            }
        }
    }
    assert_eq!(
        present_cached(&source, &mut previous, &mut target, layout, all, true).unwrap(),
        None
    );
    assert_eq!(previous, source.pixels);
}

#[test]
fn cached_present_matches_direct_scaling_for_all_formats_scales_and_padded_rows() {
    for format in [
        PixelFormat::Rgb888,
        PixelFormat::Rgb565,
        PixelFormat::Indexed8,
    ] {
        for scale in [1, 2, 4] {
            let layout = ConsoleLayout {
                width: 24,
                height: 32,
                x: 7,
                y: 5,
                scale,
                font: crate::font::default_font(),
            };
            let width = 24 * scale + 20;
            let height = 32 * scale + 15;
            let bpp = format.bytes_per_pixel();
            let source_pitch = 24 * bpp as u32 + 16;
            let pitch = width * bpp as u32 + 24;
            let mut pixels = vec![0x31; (source_pitch * 32) as usize];
            let mut previous = vec![0; pixels.len()];
            let mut direct = vec![0x42; (pitch * height) as usize];
            let mut cached = direct.clone();
            for pass in 0..5 {
                for (i, byte) in pixels.iter_mut().enumerate() {
                    if (i + pass) % 17 == 0 {
                        *byte = (i.wrapping_mul(13) + pass) as u8;
                    }
                }
                let source = ScreenBuffer {
                    pixels: &mut pixels,
                    width: 24,
                    height: 32,
                    pitch: source_pitch,
                    format,
                };
                let mut target = ScreenBuffer {
                    pixels: &mut direct,
                    width,
                    height,
                    pitch,
                    format,
                };
                let dirty = DirtyRows { first: 0, last: 31 };
                present(&source, &mut target, layout, dirty).unwrap();
                let mut target = ScreenBuffer {
                    pixels: &mut cached,
                    width,
                    height,
                    pitch,
                    format,
                };
                present_cached(
                    &source,
                    &mut previous,
                    &mut target,
                    layout,
                    dirty,
                    pass != 0,
                )
                .unwrap();
                assert_eq!(
                    cached, direct,
                    "format={format:?} scale={scale} pass={pass}"
                );
            }
        }
    }
}

#[test]
fn cached_present_rejects_bad_history_and_never_uses_scanout_as_history() {
    let layout = ConsoleLayout {
        width: 8,
        height: 16,
        scale: 2,
        x: 0,
        y: 0,
        font: crate::font::default_font(),
    };
    let mut pixels = vec![0; 8 * 16 * 4];
    let mut previous = pixels.clone();
    let mut display = vec![0; 16 * 32 * 4];
    let source = buffer(&mut pixels, 8, 16, 8 * 4);
    let mut target = buffer(&mut display, 16, 32, 16 * 4);
    let dirty = DirtyRows { first: 0, last: 15 };
    assert_eq!(
        present_cached(&source, &mut [], &mut target, layout, dirty, true),
        Err(TextError::ScreenTooSmall)
    );
    target.pixels.fill(0x55);
    assert_eq!(
        present_cached(&source, &mut previous, &mut target, layout, dirty, true).unwrap(),
        None
    );
    assert!(target.pixels.iter().all(|byte| *byte == 0x55));
}

#[test]
fn cached_present_rejects_empty_logical_geometry() {
    let mut empty = [];
    let source = buffer(&mut empty, 8, 0, 32);
    let mut pixels = vec![0; 16 * 32 * 4];
    let mut target = buffer(&mut pixels, 16, 32, 64);
    let layout = ConsoleLayout {
        width: 8,
        height: 0,
        scale: 2,
        x: 0,
        y: 0,
        font: crate::font::default_font(),
    };
    assert_eq!(
        present_cached(
            &source,
            &mut [],
            &mut target,
            layout,
            DirtyRows { first: 0, last: 0 },
            false
        ),
        Err(TextError::ScreenTooSmall)
    );
}
