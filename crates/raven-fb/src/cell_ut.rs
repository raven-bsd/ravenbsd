// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use crate::font::default_font;
use crate::pixel::Color;
use crate::present::ConsoleLayout;
use crate::text::ScreenBuffer;
use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;

fn screen<'a>(
    pixels: &'a mut [u8],
    width: u32,
    height: u32,
    pitch: u32,
    format: crate::pixel::PixelFormat,
) -> ScreenBuffer<'a> {
    ScreenBuffer {
        pixels,
        width,
        height,
        pitch,
        format,
    }
}

fn cell(character: char, foreground: Color, background: Color) -> PaintCell {
    PaintCell {
        character,
        foreground,
        background,
        bold: false,
        underline: false,
    }
}

#[test]
fn static_cell_storage_supports_primary_and_alternate_swaps() {
    let active = Box::leak(vec![PaintCell::EMPTY; 8].into_boxed_slice());
    let saved = Box::leak(vec![PaintCell::EMPTY; 8].into_boxed_slice());
    let mut cells = ScreenCells::from_static(4, 2, active, saved).unwrap();
    assert_eq!((cells.columns(), cells.rows(), cells.len()), (4, 2, 8));
    assert!(!cells.has_dirty());
    cells.set(1, cell('A', Color::White, Color::Black));
    assert_eq!(cells.cell(1), Some(cell('A', Color::White, Color::Black)));
    assert!(cells.has_dirty());
    cells.swap_screens();
    assert_eq!(cells.cell(1), Some(PaintCell::BLANK));
    cells.fill_active(PaintCell::blank(Color::Blue));
    cells.mark_all_dirty();
    cells.swap_screens();
    assert_eq!(cells.cell(1), Some(cell('A', Color::White, Color::Black)));
    assert!(
        ScreenCells::from_static(
            4,
            2,
            Box::leak(vec![PaintCell::EMPTY; 7].into_boxed_slice()),
            Box::leak(vec![PaintCell::EMPTY; 8].into_boxed_slice())
        )
        .is_err()
    );
}

#[test]
fn dirty_tracking_is_selective_for_clear_scroll_and_column_edits() {
    let mut cells = ScreenCells::owned(4, 3).unwrap();
    assert!(!cells.has_dirty());
    cells.fill_active(PaintCell::BLANK);
    assert!(!cells.has_dirty());
    cells.set(0, cell('A', Color::White, Color::Black));
    cells.set(4, cell('B', Color::White, Color::Black));
    cells.set(8, cell('C', Color::White, Color::Black));
    cells.clear_dirty();
    cells.scroll_rows_up(0, 2, 1, PaintCell::BLANK);
    // All three occupied rows change content; the rest of the screen stays clean.
    assert_eq!(cells.cell(0), Some(cell('B', Color::White, Color::Black)));
    assert_eq!(cells.cell(4), Some(cell('C', Color::White, Color::Black)));
    let changes: Vec<_> = cells.dirty_iter().collect();
    assert_eq!(changes.len(), 3);
    assert!(changes.iter().all(|change| change.index < 12));
    cells.clear_dirty();
    cells.scroll_rows_down(0, 2, 1, PaintCell::BLANK);
    let changes: Vec<_> = cells.dirty_iter().collect();
    assert_eq!(changes.len(), 3);
    assert_eq!(cells.cell(0), Some(PaintCell::BLANK));
    assert_eq!(cells.cell(4), Some(cell('B', Color::White, Color::Black)));
    assert_eq!(cells.cell(8), Some(cell('C', Color::White, Color::Black)));
    cells.clear_dirty();
    cells.insert_columns(1, 0, 1, PaintCell::BLANK);
    assert_eq!(cells.cell(4), Some(PaintCell::BLANK));
    assert_eq!(cells.cell(5), Some(cell('B', Color::White, Color::Black)));
    let changes: Vec<_> = cells.dirty_iter().collect();
    assert_eq!(changes.len(), 2);
    cells.clear_dirty();
    cells.delete_columns(1, 0, 1, PaintCell::BLANK);
    assert_eq!(cells.cell(4), Some(cell('B', Color::White, Color::Black)));
    assert_eq!(cells.cell(5), Some(PaintCell::BLANK));
    let changes: Vec<_> = cells.dirty_iter().collect();
    assert_eq!(changes.len(), 2);
}

#[test]
fn snapshot_is_bounded_ordered_and_clears_dirty_marks_only_on_success() {
    let mut cells = ScreenCells::owned(4, 2).unwrap();
    cells.set(5, cell('Z', Color::Yellow, Color::Blue));
    cells.set(0, cell('A', Color::White, Color::Black));
    let mut small = Vec::new();
    small.try_reserve_exact(1).unwrap();
    assert_eq!(
        cells.snapshot_dirty(&mut small),
        Err(TextError::OutOfMemory)
    );
    assert!(cells.has_dirty());
    let mut out = Vec::new();
    out.try_reserve_exact(8).unwrap();
    let count = cells.snapshot_dirty(&mut out).unwrap();
    assert_eq!(count, 2);
    assert_eq!(out.iter().map(|c| c.index).collect::<Vec<_>>(), vec![0, 5]);
    assert_eq!(out[0].cell.character, 'A');
    assert_eq!(out[1].cell.character, 'Z');
    assert!(!cells.has_dirty());
    assert_eq!(cells.snapshot_dirty(&mut out).unwrap(), 0);
}

#[test]
fn rendering_coalesces_runs_places_inset_and_applies_scale_and_formats() {
    let font = default_font();
    let layout = ConsoleLayout {
        width: 2 * font.width() as u32,
        height: font.height() as u32,
        scale: 1,
        x: 1,
        y: 2,
        font,
    };
    for format in [
        crate::pixel::PixelFormat::Rgb888,
        crate::pixel::PixelFormat::Bgr888,
        crate::pixel::PixelFormat::Rgb565,
        crate::pixel::PixelFormat::Indexed8,
    ] {
        let bpp = format.bytes_per_pixel() as u32;
        let width = layout.width + 4;
        let height = layout.height + 4;
        let pitch = width * bpp + bpp;
        let mut pixels = vec![0x5a; (pitch * height) as usize];
        let changes = [
            CellChange {
                index: 0,
                cell: cell('A', Color::White, Color::Black),
            },
            CellChange {
                index: 1,
                cell: cell('B', Color::Red, Color::Blue),
            },
        ];
        let mut plain = vec![0x5a; (pitch * height) as usize];
        let mut rects = Vec::new();
        let mut plain_rects = Vec::new();
        {
            let mut target = screen(&mut pixels, width, height, pitch, format);
            let changed = render_cell_changes_filtered(
                changes.iter().copied(),
                CellSurface {
                    columns: 2,
                    rows: 1,
                    cursor: Some((1, 0)),
                    layout,
                },
                None,
                None,
                &mut target,
                |rect| rects.push(rect),
            )
            .unwrap();
            assert!(changed);
        }
        {
            let mut target = screen(&mut plain, width, height, pitch, format);
            let changed = render_cell_changes_filtered(
                changes.iter().copied(),
                CellSurface {
                    columns: 2,
                    rows: 1,
                    cursor: None,
                    layout,
                },
                None,
                None,
                &mut target,
                |rect| plain_rects.push(rect),
            )
            .unwrap();
            assert!(changed);
        }
        assert_eq!(
            rects,
            vec![DirtyRect {
                x: 1,
                y: 2,
                width: layout.width,
                height: layout.height,
            }]
        );
        assert_eq!(rects, plain_rects);
        let cursor_left = layout.x + font.width() as u32;
        let cursor_top = layout.y;
        let cursor_right = cursor_left + font.width() as u32;
        let cursor_bottom = cursor_top + font.height() as u32;
        let mask = match format {
            crate::pixel::PixelFormat::Rgb888 | crate::pixel::PixelFormat::Bgr888 => 0x00ff_ffffu32,
            crate::pixel::PixelFormat::Rgb565 => 0xffff,
            crate::pixel::PixelFormat::Indexed8 => 0xff,
        }
        .to_le_bytes();
        for y in 0..height {
            for x in 0..width {
                let off = (y * pitch + x * bpp) as usize;
                let inside_cursor =
                    x >= cursor_left && x < cursor_right && y >= cursor_top && y < cursor_bottom;
                let inside_logical = x >= layout.x
                    && x < layout.x + layout.width
                    && y >= layout.y
                    && y < layout.y + layout.height;
                if !inside_logical {
                    assert!(
                        pixels[off..off + bpp as usize]
                            .iter()
                            .all(|byte| *byte == 0x5a)
                    );
                    assert_eq!(
                        &pixels[off..off + bpp as usize],
                        &plain[off..off + bpp as usize]
                    );
                } else if inside_cursor {
                    for index in 0..bpp as usize {
                        let expected = if index < 3 { mask[index] } else { 0 };
                        assert_eq!(pixels[off + index], plain[off + index] ^ expected);
                    }
                } else {
                    assert_eq!(
                        &pixels[off..off + bpp as usize],
                        &plain[off..off + bpp as usize]
                    );
                }
            }
        }
    }
    // Scale replicates every native pixel and cursor overlay.
    let scaled = ConsoleLayout {
        width: 2 * font.width() as u32,
        height: font.height() as u32,
        scale: 2,
        x: 0,
        y: 0,
        font,
    };
    let physical_width = scaled.width * scaled.scale;
    let physical_height = scaled.height * scaled.scale;
    let mut pixels = vec![0u8; (physical_width * physical_height * 4) as usize];
    let mut target = screen(
        &mut pixels,
        physical_width,
        physical_height,
        physical_width * 4,
        crate::pixel::PixelFormat::Rgb888,
    );
    let mut rects = Vec::new();
    let changes = [CellChange {
        index: 0,
        cell: cell(' ', Color::White, Color::Black),
    }];
    assert!(
        render_cell_changes_filtered(
            changes.into_iter(),
            CellSurface {
                columns: 2,
                rows: 1,
                cursor: None,
                layout: scaled,
            },
            None,
            None,
            &mut target,
            |rect| rects.push(rect),
        )
        .unwrap()
    );
    assert_eq!(rects.len(), 1);
    assert_eq!((rects[0].width, rects[0].height), (16, 32));
}

#[test]
fn presented_cell_history_skips_unchanged_cells_and_cursor_only_when_unchanged() {
    let font = default_font();
    let layout = ConsoleLayout {
        width: font.width() as u32,
        height: font.height() as u32,
        scale: 1,
        x: 0,
        y: 0,
        font,
    };
    let mut pixels = vec![0u8; (layout.width * layout.height * 4) as usize];
    let mut target = screen(
        &mut pixels,
        layout.width,
        layout.height,
        layout.width * 4,
        crate::pixel::PixelFormat::Rgb888,
    );
    let original = cell('A', Color::White, Color::Black);
    let presented = vec![original];
    let changes = [CellChange {
        index: 0,
        cell: original,
    }];
    let mut calls = 0;
    assert!(
        !render_cell_changes_filtered(
            changes.iter().copied(),
            CellSurface {
                columns: 1,
                rows: 1,
                cursor: None,
                layout
            },
            Some(&presented),
            None,
            &mut target,
            |_| calls += 1,
        )
        .unwrap()
    );
    assert_eq!(calls, 0);
    assert!(
        render_cell_changes_filtered(
            changes.iter().copied(),
            CellSurface {
                columns: 1,
                rows: 1,
                cursor: Some((0, 0)),
                layout
            },
            Some(&presented),
            None,
            &mut target,
            |_| calls += 1,
        )
        .unwrap()
    );
    assert_eq!(calls, 1);
    assert!(
        !render_cell_changes_filtered(
            changes.iter().copied(),
            CellSurface {
                columns: 1,
                rows: 1,
                cursor: Some((0, 0)),
                layout
            },
            Some(&presented),
            Some((0, 0)),
            &mut target,
            |_| calls += 1,
        )
        .unwrap()
    );
    let changed = [CellChange {
        index: 0,
        cell: cell('B', Color::White, Color::Black),
    }];
    assert!(
        render_cell_changes_filtered(
            changed.into_iter(),
            CellSurface {
                columns: 1,
                rows: 1,
                cursor: None,
                layout
            },
            Some(&presented),
            None,
            &mut target,
            |_| calls += 1,
        )
        .unwrap()
    );
}

#[test]
fn cell_renderer_rejects_bad_target_pitch_and_index() {
    let font = default_font();
    let layout = ConsoleLayout {
        width: font.width() as u32,
        height: font.height() as u32,
        scale: 1,
        x: 0,
        y: 0,
        font,
    };
    let mut pixels = vec![0u8; (layout.width * layout.height * 4) as usize];
    let changes = [CellChange {
        index: 4,
        cell: PaintCell::BLANK,
    }];
    {
        let mut bad = screen(
            &mut pixels,
            layout.width,
            layout.height,
            layout.width * 4,
            crate::pixel::PixelFormat::Rgb888,
        );
        assert_eq!(
            render_cell_changes_filtered(
                changes.iter().copied(),
                CellSurface {
                    columns: 1,
                    rows: 1,
                    cursor: None,
                    layout
                },
                None,
                None,
                &mut bad,
                |_| {},
            ),
            Err(TextError::ScreenTooSmall)
        );
    }
    let mut too_short = [0u8; 12];
    let mut bad = screen(
        &mut too_short,
        layout.width,
        layout.height,
        layout.width * 4,
        crate::pixel::PixelFormat::Rgb888,
    );
    let ok = vec![CellChange {
        index: 0,
        cell: PaintCell::BLANK,
    }];
    assert_eq!(
        render_cell_changes_filtered(
            ok.into_iter(),
            CellSurface {
                columns: 1,
                rows: 1,
                cursor: None,
                layout
            },
            None,
            None,
            &mut bad,
            |_| {},
        ),
        Err(TextError::ScreenTooSmall)
    );
}

#[test]
fn static_backed_console_boots_before_heap_and_matches_owned_console() {
    use crate::text::TextConsole;
    let font = default_font();
    let width = 16u32;
    let height = 32u32;
    let cells = (width / font.width() as u32) as usize * (height / font.height() as u32) as usize;
    let active = Box::leak(vec![PaintCell::EMPTY; cells].into_boxed_slice());
    let saved = Box::leak(vec![PaintCell::EMPTY; cells].into_boxed_slice());
    let mut owned_pixels = vec![0u8; (width * height * 4) as usize];
    let mut static_pixels = vec![0u8; (width * height * 4) as usize];
    let mut owned;
    let mut static_console;
    {
        let mut screen = screen(
            &mut owned_pixels,
            width,
            height,
            width * 4,
            crate::pixel::PixelFormat::Rgb888,
        );
        owned = TextConsole::with_font(&screen, font).unwrap();
        owned.clear(&mut screen).unwrap();
    }
    {
        let mut screen = screen(
            &mut static_pixels,
            width,
            height,
            width * 4,
            crate::pixel::PixelFormat::Rgb888,
        );
        static_console = TextConsole::with_font_static(&screen, font, active, saved).unwrap();
        static_console.clear(&mut screen).unwrap();
    }
    let sequence = b"\x1b[1;38;5;45mboot\x1b[0m \xe2\x96\x88\xe2\xa0\x81\r\nlogin: ";
    {
        let mut screen = screen(
            &mut owned_pixels,
            width,
            height,
            width * 4,
            crate::pixel::PixelFormat::Rgb888,
        );
        owned.write(&mut screen, sequence).unwrap();
    }
    {
        let mut screen = screen(
            &mut static_pixels,
            width,
            height,
            width * 4,
            crate::pixel::PixelFormat::Rgb888,
        );
        static_console.write(&mut screen, sequence).unwrap();
    }
    assert_eq!(static_pixels, owned_pixels);
    assert_eq!(static_console.cursor(), owned.cursor());
}
