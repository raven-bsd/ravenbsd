// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Presentation-behaviour tests for bounded scanline staging.

use super::*;
use crate::font::default_font;
use crate::pixel::{Color, PixelFormat};
use crate::present::{ConsoleLayout, DirtyRect, MAX_SCRATCH_BYTES, present};
use crate::text::{DirtyRows, ScreenBuffer, TextConsole};
use alloc::format;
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

fn cell(character: char, background: Color) -> PaintCell {
    PaintCell {
        character,
        foreground: Color::White,
        background,
        bold: false,
        underline: false,
    }
}

fn layout_for(
    font: &'static crate::font::ConsoleFont,
    columns: u32,
    rows: u32,
    x: u32,
    y: u32,
) -> ConsoleLayout {
    ConsoleLayout {
        width: columns * font.width() as u32,
        height: rows * font.height() as u32,
        scale: 1,
        x,
        y,
        font,
    }
}

#[test]
fn staged_renderer_commits_complete_scanlines_in_monotonic_order() {
    let font = default_font();
    let layout = layout_for(font, 4, 2, 3, 5);
    let width = layout.width + 8;
    let height = layout.height + 10;
    let pitch = (width * 4) as usize;
    let surface = CellSurface {
        columns: 4,
        rows: 2,
        cursor: Some((2, 0)),
        layout,
    };
    let changes = [
        CellChange {
            index: 0,
            cell: cell('A', Color::Black),
        },
        CellChange {
            index: 2,
            cell: cell('B', Color::Green),
        },
        CellChange {
            index: 5,
            cell: cell('C', Color::Blue),
        },
    ];
    let mut expected_pixels = vec![0x5a; pitch * height as usize];
    {
        let mut expected = screen(
            &mut expected_pixels,
            width,
            height,
            pitch as u32,
            crate::pixel::PixelFormat::Rgb888,
        );
        render_cell_changes_filtered(
            changes.iter().copied(),
            surface,
            None,
            None,
            &mut expected,
            |_| {},
        )
        .unwrap();
    }
    let initial = vec![0x5a; pitch * height as usize];
    let mut target_pixels = initial.clone();
    let scratch_len = layout.width as usize * font.height() * 4;
    let mut scratch = vec![0u8; scratch_len + 64];
    let scratch_guard = vec![0xa5u8; 64];
    scratch[scratch_len..].copy_from_slice(&scratch_guard);
    let mut rects = Vec::new();
    let mut last_y = 0u32;
    let mut committed_y = None;
    let changed = {
        let mut target = screen(
            &mut target_pixels,
            width,
            height,
            pitch as u32,
            crate::pixel::PixelFormat::Rgb888,
        );
        render_cell_changes_staged_filtered(
            changes.iter().copied(),
            surface,
            None,
            None,
            &mut target,
            &mut scratch,
            |rect, snapshot| {
                assert_eq!(rect.height, 1, "only complete scanlines may commit");
                assert!(rect.y >= last_y, "scanline order must be monotonic");
                last_y = rect.y;
                if committed_y != Some(rect.y) {
                    committed_y = Some(rect.y);
                }
                rects.push(rect);
                let current_y = rect.y as usize;
                // No row below this committed scanline has been touched yet.
                let next_start = (current_y + 1) * pitch;
                if next_start < snapshot.len() {
                    assert_eq!(
                        &snapshot[next_start..],
                        &initial[next_start..],
                        "future scanlines must remain untouched"
                    );
                }
                // The committed scanline is complete final pixels for its changed runs.
                for x in rect.x..rect.x + rect.width {
                    for byte in 0..4usize {
                        let offset = current_y * pitch + x as usize * 4 + byte;
                        assert_eq!(snapshot[offset], expected_pixels[offset]);
                    }
                }
            },
        )
        .unwrap()
    };
    assert!(changed);
    assert!(!rects.is_empty());
    assert_eq!(&scratch[scratch_len..], &scratch_guard[..]);
    assert_eq!(target_pixels, expected_pixels);
    // Verify every row below the first committed changed row remained untouched until its scanline.
    let first_y = rects[0].y;
    for y in (first_y as usize + 1)..height as usize {
        let row_start = y * pitch;
        let row_end = row_start + pitch;
        // Rows outside the changed cell rows are untouched throughout.
        if y < layout.y as usize || y >= (layout.y + layout.height) as usize {
            assert_eq!(
                &initial[row_start..row_end],
                &target_pixels[row_start..row_end]
            );
        }
    }
}

#[test]
fn staged_renderer_rejects_small_scratch_and_skips_unchanged_cells() {
    let font = default_font();
    let layout = layout_for(font, 2, 1, 0, 0);
    let width = layout.width;
    let height = layout.height;
    let mut pixels = vec![0u8; (width * height * 4) as usize];
    let changes = [CellChange {
        index: 0,
        cell: cell('A', Color::Black),
    }];
    {
        let mut target = screen(
            &mut pixels,
            width,
            height,
            width * 4,
            crate::pixel::PixelFormat::Rgb888,
        );
        let mut short = vec![0u8; 16];
        assert_eq!(
            render_cell_changes_staged_filtered(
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
                &mut short,
                |_, _| {},
            ),
            Err(TextError::ScratchTooSmall)
        );
    }
    let presented = vec![cell('A', Color::Black), PaintCell::BLANK];
    let mut scratch = vec![0u8; layout.width as usize * height as usize * 4];
    let mut calls = 0;
    let changed = {
        let mut target = screen(
            &mut pixels,
            width,
            height,
            width * 4,
            crate::pixel::PixelFormat::Rgb888,
        );
        render_cell_changes_staged_filtered(
            changes.iter().copied(),
            CellSurface {
                columns: 2,
                rows: 1,
                cursor: None,
                layout,
            },
            Some(&presented),
            None,
            &mut target,
            &mut scratch,
            |_, _| calls += 1,
        )
        .unwrap()
    };
    assert!(!changed);
    assert_eq!(calls, 0);
}

struct Harness {
    width: u32,
    height: u32,
    pitch: u32,
    layout: ConsoleLayout,
    text: TextConsole,
    transcript: Vec<u8>,
    scanout: Vec<u8>,
    scratch: Vec<u8>,
    presented: Vec<PaintCell>,
    presented_cursor: Option<(u32, u32)>,
    changes: Vec<CellChange>,
    rects: Vec<DirtyRect>,
    presents: usize,
}

impl Harness {
    fn new(layout: ConsoleLayout) -> Self {
        let width = layout
            .x
            .checked_mul(2)
            .and_then(|margin| margin.checked_add(layout.width))
            .expect("test physical width");
        let height = layout
            .y
            .checked_mul(2)
            .and_then(|margin| margin.checked_add(layout.height))
            .expect("test physical height");
        let pitch = width * 4;
        let cells = (layout.columns() * layout.rows()) as usize;
        let mut logical = vec![0u8; (layout.width * layout.height * 4) as usize];
        let logical_screen = ScreenBuffer {
            pixels: &mut logical,
            width: layout.width,
            height: layout.height,
            pitch: layout.width * 4,
            format: PixelFormat::Rgb888,
        };
        let mut text = TextConsole::with_font(&logical_screen, layout.font).expect("console");
        let _ = text.clear_cells();
        logical_screen.pixels.fill(0);
        let scratch_len = staged_scratch_bytes(layout, PixelFormat::Rgb888).expect("scratch size");
        let mut changes = Vec::new();
        changes.try_reserve_exact(cells).expect("changes capacity");
        let mut presented = Vec::new();
        presented
            .try_reserve_exact(cells)
            .expect("presented capacity");
        presented.resize(cells, PaintCell::BLANK);
        let mut harness = Self {
            width,
            height,
            pitch,
            layout,
            text,
            transcript: Vec::new(),
            scanout: vec![0u8; (pitch * height) as usize],
            scratch: vec![0u8; scratch_len],
            presented,
            presented_cursor: None,
            changes,
            rects: Vec::new(),
            presents: 0,
        };
        harness.present();
        harness.rects.clear();
        harness
    }

    fn write(&mut self, bytes: &[u8]) -> bool {
        self.transcript.extend_from_slice(bytes);
        let _ = self.text.write_cells(bytes);
        self.rects.clear();
        if !self.text.presentation_ready() {
            return false;
        }
        self.present()
    }

    fn present(&mut self) -> bool {
        if !self.text.presentation_ready() {
            return false;
        }
        self.changes.clear();
        let cursor = self
            .text
            .snapshot_dirty(&mut self.changes)
            .expect("snapshot");
        self.rects.clear();
        let before = self.scanout.clone();
        let layout = self.layout;
        let width = self.width;
        let height = self.height;
        let pitch = self.pitch;
        let presented_cursor = self.presented_cursor;
        let changes = &self.changes;
        let presented = &self.presented;
        let scanout = &mut self.scanout;
        let scratch = &mut self.scratch;
        let mut rects = Vec::new();
        let mut last_y = 0u32;
        let changed = {
            let mut target = ScreenBuffer {
                pixels: scanout,
                width,
                height,
                pitch,
                format: PixelFormat::Rgb888,
            };
            let mut on_scanline = |rect: DirtyRect, snapshot: &[u8]| {
                assert_eq!(rect.height, 1, "complete scanline commits only");
                assert!(rect.width > 0);
                assert!(rect.x >= layout.x);
                assert!(rect.x + rect.width <= layout.x + layout.width);
                assert!(rect.y >= layout.y);
                assert!(rect.y < layout.y + layout.height);
                assert!(rect.y >= last_y, "scanlines committed top-to-bottom");
                last_y = rect.y;
                let next_start = (rect.y as usize + 1) * pitch as usize;
                if next_start < snapshot.len() {
                    assert_eq!(
                        &snapshot[next_start..],
                        &before[next_start..],
                        "future scanlines must not be touched before their commit"
                    );
                }
                rects.push(rect);
            };
            render_cell_changes_staged_filtered(
                changes.iter().copied(),
                CellSurface {
                    columns: layout.columns(),
                    rows: layout.rows(),
                    cursor,
                    layout,
                },
                Some(presented.as_slice()),
                presented_cursor,
                &mut target,
                scratch,
                &mut on_scanline,
            )
            .expect("staged render")
        };
        if changed {
            for change in changes {
                if let Some(slot) = self.presented.get_mut(change.index as usize) {
                    *slot = change.cell;
                }
            }
        }
        self.presented_cursor = cursor;
        self.rects = rects;
        if changed {
            self.presents += 1;
        }
        changed
    }

    fn expected(&self, transcript: &[u8]) -> Vec<u8> {
        let layout = self.layout;
        let mut logical = vec![0u8; (layout.width * layout.height * 4) as usize];
        let mut logical_screen = ScreenBuffer {
            pixels: &mut logical,
            width: layout.width,
            height: layout.height,
            pitch: layout.width * 4,
            format: PixelFormat::Rgb888,
        };
        let mut text = TextConsole::with_font(&logical_screen, layout.font).expect("expected");
        text.clear(&mut logical_screen).expect("clear");
        if !transcript.is_empty() {
            text.write(&mut logical_screen, transcript)
                .expect("transcript");
        }
        let mut expected = vec![0u8; self.scanout.len()];
        let mut target = ScreenBuffer {
            pixels: &mut expected,
            width: self.width,
            height: self.height,
            pitch: self.pitch,
            format: PixelFormat::Rgb888,
        };
        present(
            &logical_screen,
            &mut target,
            layout,
            DirtyRows {
                first: 0,
                last: layout.height - 1,
            },
        )
        .expect("present expected");
        expected
    }

    fn assert_only_reported_scanlines_changed(&self, before: &[u8]) {
        let after = &self.scanout;
        assert_eq!(before.len(), after.len());
        for (offset, (old, new)) in before.iter().zip(after.iter()).enumerate() {
            if old == new {
                continue;
            }
            let row = (offset / self.pitch as usize) as u32;
            let pixel_x = ((offset % self.pitch as usize) / 4) as u32;
            assert!(
                self.rects.iter().any(|rect| {
                    rect.y == row
                        && rect.height == 1
                        && pixel_x >= rect.x
                        && pixel_x < rect.x + rect.width
                }),
                "pixel ({pixel_x},{row}) changed outside reported scanline runs"
            );
        }
    }

    fn rect_area(&self) -> u32 {
        self.rects.iter().map(|rect| rect.width * rect.height).sum()
    }

    fn assert_matches_expected(&self) {
        assert_eq!(self.scanout, self.expected(&self.transcript));
    }
}

fn custom_layout(columns: u32, rows: u32, x: u32, y: u32) -> ConsoleLayout {
    layout_for(default_font(), columns, rows, x, y)
}

#[test]
fn staged_scratch_budget_covers_all_normal_native_layouts() {
    for (width, height) in [
        (640u32, 480u32),
        (800, 600),
        (1024, 600),
        (1024, 768),
        (1280, 720),
        (1920, 1080),
        (3840, 2160),
        (5120, 2880),
    ] {
        let layout = ConsoleLayout::new(width, height).expect("layout");
        let needed = staged_scratch_bytes(layout, PixelFormat::Rgb888).expect("scratch bytes");
        assert!(
            needed <= MAX_SCRATCH_BYTES,
            "{width}x{height} needs {needed} > {MAX_SCRATCH_BYTES}"
        );
        assert_eq!(layout.scale, 1);
        assert!(layout.columns() <= 640);
    }
}

#[test]
fn staged_static_output_is_presented_once_and_never_rewritten_while_idle() {
    let layout = custom_layout(24, 8, 3, 4);
    let mut harness = Harness::new(layout);
    let initial = harness.scanout.clone();
    let frame = b"\x1b[?25l\x1b[HR A V E N   B S D\r\nstatic output\r\nlogin: ";
    assert!(harness.write(frame));
    assert_ne!(harness.scanout, initial);
    harness.assert_matches_expected();
    harness.assert_only_reported_scanlines_changed(&initial);
    let stable = harness.scanout.clone();
    let presents = harness.presents;
    assert_eq!(presents, 2, "initial clear cursor + first frame");

    // Rewriting identical cells must not trigger a presentation or any scanline commit.
    assert!(!harness.write(frame));
    assert_eq!(harness.presents, presents);
    assert!(harness.rects.is_empty());
    assert_eq!(harness.scanout, stable);

    // An idle console does not rewrite scanout or strip/repaint cells.
    for _ in 0..4 {
        assert!(!harness.present());
        assert!(harness.rects.is_empty());
    }
    assert_eq!(harness.presents, presents);
    assert_eq!(harness.scanout, stable);
    harness.assert_matches_expected();
}

#[test]
fn staged_cursor_updates_recompose_whole_cells_and_restore_the_old_cell() {
    let layout = custom_layout(24, 8, 4, 5);
    let font = layout.font;
    let mut harness = Harness::new(layout);
    assert!(harness.write(b"\x1b[?25lhello\r\nworld"));
    harness.assert_matches_expected();
    let hidden = harness.scanout.clone();
    let hidden_presents = harness.presents;

    // Moving a hidden cursor changes no cell and causes no scanout write.
    assert!(!harness.write(b"\x1b[3;12H"));
    assert_eq!(harness.scanout, hidden);
    assert_eq!(harness.presents, hidden_presents);
    assert!(harness.rects.is_empty());

    // Showing the cursor composes the caret cell through staging; only that cell is cleaned.
    assert!(harness.write(b"\x1b[2;6H\x1b[?25h"));
    harness.assert_matches_expected();
    harness.assert_only_reported_scanlines_changed(&hidden);
    let cell_pixels = (font.width() * font.height()) as u32;
    assert_eq!(harness.rect_area(), cell_pixels);
    for rect in &harness.rects {
        assert_eq!(rect.width, font.width() as u32);
        assert_eq!(rect.height, 1);
        assert_eq!(rect.x, layout.x + 5 * font.width() as u32);
        assert!(rect.y >= layout.y + font.height() as u32);
        assert!(rect.y < layout.y + 2 * font.height() as u32);
    }

    // Moving the visible cursor to another cell restores the old glyph and inverts the new one.
    let with_cursor = harness.scanout.clone();
    assert!(harness.write(b"\x1b[1;2H"));
    harness.assert_matches_expected();
    harness.assert_only_reported_scanlines_changed(&with_cursor);
    assert_eq!(harness.rect_area(), cell_pixels * 2);
    let old_cell_x = layout.x + 5 * font.width() as u32;
    let new_cell_x = layout.x + font.width() as u32;
    let old_row_y = layout.y + 16;
    let new_row_y = layout.y;
    let mut old_rows = 0;
    let mut new_rows = 0;
    for rect in &harness.rects {
        if rect.x == old_cell_x && rect.y >= old_row_y && rect.y < old_row_y + 16 {
            old_rows += 1;
        } else if rect.x == new_cell_x && rect.y >= new_row_y && rect.y < new_row_y + 16 {
            new_rows += 1;
        } else {
            panic!("unexpected cursor clean rect {rect:?}");
        }
    }
    assert_eq!(old_rows, font.height());
    assert_eq!(new_rows, font.height());

    // Hiding the cursor restores the glyph and leaves no inverse pixels behind.
    let shown = harness.scanout.clone();
    assert!(harness.write(b"\x1b[?25l"));
    harness.assert_matches_expected();
    harness.assert_only_reported_scanlines_changed(&shown);
    assert_eq!(harness.rect_area(), cell_pixels);
    assert_ne!(harness.scanout, shown);
}

#[test]
fn staged_continuous_scrolling_never_repaints_unchanged_trailing_cells() {
    let layout = custom_layout(20, 6, 4, 5);
    let font = layout.font;
    let mut harness = Harness::new(layout);
    assert!(harness.write(b"\x1b[?25l"));
    let line_columns = 7u32;
    for index in 0..30 {
        let before = harness.scanout.clone();
        let line = format!("line-{index:02}\r\n");
        assert!(harness.write(line.as_bytes()));
        harness.assert_matches_expected();
        harness.assert_only_reported_scanlines_changed(&before);
        assert!(!harness.rects.is_empty());
        for rect in &harness.rects {
            assert_eq!(rect.height, 1);
            assert!(rect.x >= layout.x);
            assert!(rect.x + rect.width <= layout.x + line_columns * font.width() as u32);
        }
    }
    assert!(harness.presents >= 31);
    // All trailing cells beyond the seven-column text stay untouched on every row.
    let max_x = layout.x + line_columns * font.width() as u32;
    for y in layout.y..layout.y + layout.height {
        for x in max_x..layout.x + layout.width {
            let offset = (y * harness.pitch + x * 4) as usize;
            assert_eq!(&harness.scanout[offset..offset + 4], &[0, 0, 0, 0]);
        }
    }
}

#[test]
fn staged_synchronized_rtop_redraw_waits_and_cleans_only_changed_cells() {
    let layout = custom_layout(30, 10, 5, 6);
    let font = layout.font;
    let mut harness = Harness::new(layout);
    let frame = concat!(
        "\x1b[?25l\x1b[?2026h\x1b[2J\x1b[H",
        "┌──────────┬──────────┐\r\n",
        "│ cpu: 12% │ mem: 45% │\r\n",
        "├──────────┼──────────┤\r\n",
        "│ load 0.4 │ temp 51C │\r\n",
        "└──────────┴──────────┘\x1b[?2026l"
    );
    assert!(harness.write(frame.as_bytes()));
    harness.assert_matches_expected();
    let before = harness.scanout.clone();
    let presents = harness.presents;

    // First half of a synchronized update must not reach scanout.
    assert!(!harness.write(b"\x1b[?2026h\x1b[2;8H3"));
    assert_eq!(harness.scanout, before);
    assert_eq!(harness.presents, presents);
    assert!(harness.rects.is_empty());

    // Close the update; only the two changed digit cells (cpu and mem) are committed.
    assert!(harness.write(b"\x1b[3;8H6\x1b[?2026l"));
    harness.assert_matches_expected();
    harness.assert_only_reported_scanlines_changed(&before);
    assert_eq!(harness.presents, presents + 1);
    let cell_pixels = (font.width() * font.height()) as u32;
    assert_eq!(harness.rect_area(), cell_pixels * 2);
    for rect in &harness.rects {
        assert_eq!(rect.height, 1);
        assert_eq!(rect.width, font.width() as u32);
        let expected_x = layout.x + 7 * font.width() as u32;
        assert_eq!(rect.x, expected_x);
        assert!(
            rect.y >= layout.y + font.height() as u32
                && rect.y < layout.y + 3 * font.height() as u32
        );
    }
    assert!(harness.scanout != before);
}

#[test]
fn staged_alternate_screen_transitions_preserve_primary_pixels_and_borders() {
    let layout = custom_layout(22, 7, 3, 4);
    let mut harness = Harness::new(layout);
    let primary = b"\x1b[?25lprimary screen\r\nsecond line";
    assert!(harness.write(primary));
    harness.assert_matches_expected();
    let primary_pixels = harness.scanout.clone();
    let presents = harness.presents;

    let alternate = "\x1b[?1049h\x1b[2J\x1b[HALT \u{2588}\u{250c}\u{2500}\u{2510}";
    assert!(harness.write(alternate.as_bytes()));
    harness.assert_matches_expected();
    harness.assert_only_reported_scanlines_changed(&primary_pixels);
    assert_ne!(harness.scanout, primary_pixels);
    assert_eq!(harness.presents, presents + 1);
    // Unchanged blank cells remain untouched while changed cells are committed in full.
    assert!(harness.rect_area() <= layout.width * layout.height);
    assert!(harness.rect_area() >= 8 * 16);
    let alternate_pixels = harness.scanout.clone();

    assert!(harness.write(b"\x1b[?1049l"));
    harness.assert_matches_expected();
    harness.assert_only_reported_scanlines_changed(&alternate_pixels);
    assert_eq!(harness.scanout, primary_pixels);
    assert_eq!(harness.presents, presents + 2);
    // Safe-area border pixels stayed black through both transitions.
    for y in 0..harness.height {
        for x in 0..harness.width {
            let inside = x >= layout.x
                && x < layout.x + layout.width
                && y >= layout.y
                && y < layout.y + layout.height;
            if !inside {
                let offset = (y * harness.pitch + x * 4) as usize;
                assert_eq!(&harness.scanout[offset..offset + 4], &[0, 0, 0, 0]);
            }
        }
    }
}
