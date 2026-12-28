// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the text blitter, scrolling and cursor.

use std::format;
use std::string::String;
use std::vec;
use std::vec::Vec;

use super::*;
use crate::{FONT_HEIGHT, FONT_WIDTH, glyph};

fn screen32(width: u32, height: u32) -> Vec<u8> {
    vec![0u8; usize::try_from(width * height * 4).expect("screen bytes")]
}

fn read_pixel(screen: &ScreenBuffer<'_>, x: u32, y: u32) -> u32 {
    let bytes = screen.format.bytes_per_pixel();
    let offset = (y * screen.pitch + x * bytes as u32) as usize;
    match bytes {
        4 => u32::from_le_bytes([
            screen.pixels[offset],
            screen.pixels[offset + 1],
            screen.pixels[offset + 2],
            screen.pixels[offset + 3],
        ]),
        2 => u32::from(u16::from_le_bytes([
            screen.pixels[offset],
            screen.pixels[offset + 1],
        ])),
        _ => u32::from(screen.pixels[offset]),
    }
}

fn cell_matches(screen: &ScreenBuffer<'_>, column: u32, row: u32, byte: u8) -> bool {
    let glyph = glyph(byte);
    for (y, bits) in glyph.data.iter().enumerate().take(FONT_HEIGHT) {
        for x in 0..FONT_WIDTH {
            let expected = if *bits & (0x80 >> x) != 0 {
                screen.format.encode(Color::White)
            } else {
                0
            };
            let actual = read_pixel(
                screen,
                column * FONT_WIDTH as u32 + x as u32,
                row * FONT_HEIGHT as u32 + y as u32,
            );
            if actual != expected {
                return false;
            }
        }
    }
    true
}

#[test]
fn clear_paints_black_and_places_the_cursor() {
    let mut pixels = screen32(80, 32);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width: 80,
        height: 32,
        pitch: 320,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    let dirty = console.clear(&mut screen).expect("clear");
    assert_eq!(dirty.first, 0);
    assert_eq!(dirty.last, 31);
    assert_eq!(console.cursor(), (0, 0));
    assert_eq!(read_pixel(&screen, 0, 14), 0x00ff_ffff);
}

#[test]
fn writing_advances_the_cursor_and_draws_the_glyph() {
    let mut pixels = screen32(80, 32);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width: 80,
        height: 32,
        pitch: 320,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    let dirty = console.write(&mut screen, b"A").expect("write");
    assert_eq!(console.cursor(), (1, 0));
    assert_eq!(dirty.first, 0);
    assert_eq!(dirty.last, 15);
    assert!(cell_matches(&screen, 0, 0, b'A'));
}

#[test]
fn line_feed_keeps_the_column_while_cr_and_nel_reset_it() {
    let (mut pixels, width, pitch) = screen_for(20, 4);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width,
        height: 4 * FONT_HEIGHT as u32,
        pitch,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    console
        .write(&mut screen, b"AB\nX\rY\x1bEZ")
        .expect("write");
    assert_eq!(console.cursor(), (1, 2));
    assert!(cell_matches(&screen, 0, 0, b'A'));
    assert!(cell_matches(&screen, 1, 0, b'B'));
    assert!(cell_matches(&screen, 2, 1, b'X'));
    assert!(cell_matches(&screen, 0, 1, b'Y'));
    assert!(cell_matches(&screen, 0, 2, b'Z'));
}

#[test]
fn a_full_console_scrolls_and_keeps_the_last_line() {
    let mut pixels = screen32(80, 32);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width: 80,
        height: 32,
        pitch: 320,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    let dirty = console.write(&mut screen, b"A\r\nB\r\nC").expect("write");
    assert_eq!(console.cursor(), (1, 1));
    assert_eq!(dirty.first, 0);
    assert_eq!(dirty.last, 31);
    assert!(cell_matches(&screen, 0, 0, b'B'));
    assert!(cell_matches(&screen, 0, 1, b'C'));
}

#[test]
fn a_long_line_wraps() {
    let mut pixels = screen32(80, 32);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width: 80,
        height: 32,
        pitch: 320,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    console.write(&mut screen, b"0123456789A").expect("write");
    assert_eq!(console.cursor(), (1, 1));
}

#[test]
fn backspace_moves_without_erasing() {
    let mut pixels = screen32(80, 32);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width: 80,
        height: 32,
        pitch: 320,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    // Hide the cursor after moving back so the cell shows its unmodified glyph; NetBSD
    // `wsemul_vt100` BS only moves the column and clears the delayed-wrap flag.
    console
        .write(&mut screen, b"A\x08\x1b[?25l")
        .expect("write");
    assert_eq!(console.cursor(), (0, 0));
    assert!(cell_matches(&screen, 0, 0, b'A'));
}

#[test]
fn sixteen_and_eight_bit_screens_encode_white() {
    let mut pixels16 = vec![0u8; 80 * 32 * 2];
    let mut screen16 = ScreenBuffer {
        pixels: &mut pixels16,
        width: 80,
        height: 32,
        pitch: 160,
        format: PixelFormat::Rgb565,
    };
    let mut console = TextConsole::new(&screen16).expect("console");
    console.clear(&mut screen16).expect("clear");
    assert_eq!(read_pixel(&screen16, 0, 14), 0xffff);

    let mut pixels8 = vec![0u8; 80 * 32];
    let mut screen8 = ScreenBuffer {
        pixels: &mut pixels8,
        width: 80,
        height: 32,
        pitch: 80,
        format: PixelFormat::Indexed8,
    };
    let mut console = TextConsole::new(&screen8).expect("console");
    console.clear(&mut screen8).expect("clear");
    assert_eq!(read_pixel(&screen8, 0, 14), 0xff);
}

#[test]
fn ansi_sgr_colours_are_parsed_without_printing_escape_bytes() {
    let mut pixels = screen32(80, 32);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width: 80,
        height: 32,
        pitch: 320,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    console
        .write(&mut screen, b"\x1b[31mR\x1b[0mW")
        .expect("write");
    assert_eq!(console.cursor(), (2, 0));
    let red = screen.format.encode(Color::Red);
    let sample = glyph(b'R');
    for (y, bits) in sample.data.iter().enumerate().take(FONT_HEIGHT - 2) {
        for x in 0..FONT_WIDTH {
            let expected = if *bits & (0x80 >> x) != 0 { red } else { 0 };
            assert_eq!(
                read_pixel(&screen, x as u32, y as u32),
                expected,
                "red glyph pixel ({x},{y})"
            );
        }
    }
    assert!(cell_matches(&screen, 1, 0, b'W'));
}

#[test]
fn ansi_256_and_truecolour_sgr_drive_the_drawn_pixels() {
    let mut pixels = screen32(80, 32);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width: 80,
        height: 32,
        pitch: 320,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    console
        .write(
            &mut screen,
            b"\x1b[38;5;183;48;5;16mA\x1b[38;2;80;250;123mB\x1b[0m",
        )
        .expect("write");
    let accent = screen.format.encode(Color::ansi256(183));
    let background = screen.format.encode(Color::ansi256(16));
    let green = screen.format.encode(Color::Rgb(80, 250, 123));
    let a = glyph(b'A');
    let b = glyph(b'B');
    for (y, bits) in a.data.iter().enumerate().take(FONT_HEIGHT) {
        for x in 0..FONT_WIDTH {
            let expected = if *bits & (0x80 >> x) != 0 {
                accent
            } else {
                background
            };
            assert_eq!(
                read_pixel(&screen, x as u32, y as u32),
                expected,
                "256-colour glyph pixel ({x},{y})"
            );
        }
    }
    for (y, bits) in b.data.iter().enumerate().take(FONT_HEIGHT - 2) {
        for x in 0..FONT_WIDTH {
            let expected = if *bits & (0x80 >> x) != 0 { green } else { 0 };
            assert_eq!(
                read_pixel(&screen, FONT_WIDTH as u32 + x as u32, y as u32),
                expected,
                "truecolour glyph pixel ({x},{y})"
            );
        }
    }
    assert_eq!(console.cursor(), (2, 0));
}

#[test]
fn cursor_inverts_its_cell_and_restores_it_when_moved() {
    let mut pixels = screen32(80, 32);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width: 80,
        height: 32,
        pitch: 320,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    let white = screen.format.encode(Color::BrightWhite);
    // Clearing leaves an empty black cell under the cursor; inversion makes it all white.
    assert_eq!(read_pixel(&screen, 0, 0), white);
    assert_eq!(
        read_pixel(&screen, FONT_WIDTH as u32 - 1, FONT_HEIGHT as u32 - 1),
        white
    );
    console.write(&mut screen, b"A").expect("write");
    // The old cell is restored to the glyph and the new empty cell is inverted.
    assert!(cell_matches(&screen, 0, 0, b'A'));
    assert_eq!(read_pixel(&screen, FONT_WIDTH as u32, 0), white);
    assert_eq!(
        read_pixel(&screen, FONT_WIDTH as u32 + 7, FONT_HEIGHT as u32 - 1),
        white
    );
    // Hiding the cursor restores the underlying empty cell without clearing the glyph.
    console
        .write(&mut screen, b"\x1b[?25l")
        .expect("hide cursor");
    assert_eq!(read_pixel(&screen, FONT_WIDTH as u32, 0), 0);
    assert_eq!(
        read_pixel(&screen, FONT_WIDTH as u32 + 7, FONT_HEIGHT as u32 - 1),
        0
    );
    assert!(cell_matches(&screen, 0, 0, b'A'));
}

fn screen_for(columns: u32, rows: u32) -> (Vec<u8>, u32, u32) {
    let width = columns * FONT_WIDTH as u32;
    let height = rows * FONT_HEIGHT as u32;
    let pitch = width * 4;
    (screen32(width, height), width, pitch)
}

fn read(console: &mut TextConsole, screen: &mut ScreenBuffer<'_>, bytes: &[u8]) {
    console.write(screen, bytes).expect("write");
}

#[test]
fn csi_final_arguments_move_by_the_requested_amount() {
    let (mut pixels, width, pitch) = screen_for(20, 32);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width,
        height: 32 * FONT_HEIGHT as u32,
        pitch,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    read(&mut console, &mut screen, b"\x1b[8G");
    assert_eq!(console.cursor(), (7, 0), "CHA must commit its argument");
    read(&mut console, &mut screen, b"\x1b[5D");
    assert_eq!(console.cursor(), (2, 0), "CUB must move five cells left");
    read(&mut console, &mut screen, b"\x1b[4C");
    assert_eq!(console.cursor(), (6, 0), "CUF must move four cells right");
    read(&mut console, &mut screen, b"\x1b[24;8H");
    assert_eq!(
        console.cursor(),
        (7, 23),
        "CUP must commit both coordinates"
    );
}

#[test]
fn erase_display_clears_from_the_cursor_without_touching_rows_above() {
    let (mut pixels, width, pitch) = screen_for(20, 32);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width,
        height: 32 * FONT_HEIGHT as u32,
        pitch,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    read(
        &mut console,
        &mut screen,
        b"top\r\nkeep\r\nclear\x1b[2;3H\x1b[J",
    );
    assert!(cell_matches(&screen, 0, 0, b't'));
    assert!(cell_matches(&screen, 0, 1, b'k'));
    // Row 1 columns 2.. are erased, while the cursor restores its cell when hidden.
    read(&mut console, &mut screen, b"\x1b[?25l");
    let black = screen.format.encode(Color::Black);
    for y in FONT_HEIGHT as u32..(2 * FONT_HEIGHT) as u32 {
        for x in (2 * FONT_WIDTH) as u32..(4 * FONT_WIDTH) as u32 {
            assert_eq!(read_pixel(&screen, x, y), black);
        }
    }
}

#[test]
fn non_black_erase_marks_ink_so_a_later_black_erase_repaints_the_row() {
    let (mut pixels, width, pitch) = screen_for(20, 2);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width,
        height: 2 * FONT_HEIGHT as u32,
        pitch,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    read(&mut console, &mut screen, b"\x1b[?25l\x1b[41m\x1b[2J");
    let red = screen.format.encode(Color::Red);
    assert_eq!(read_pixel(&screen, 0, 0), red);
    assert!(console.row_has_ink(0));

    read(&mut console, &mut screen, b"\x1b[0m\x1b[2J");
    let black = screen.format.encode(Color::Black);
    assert_eq!(read_pixel(&screen, 0, 0), black);
    assert_eq!(read_pixel(&screen, width - 1, FONT_HEIGHT as u32), black);
    assert!(!console.row_has_ink(0));
}

#[test]
fn scrolling_fills_the_new_row_with_the_active_background() {
    let (mut pixels, width, pitch) = screen_for(20, 3);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width,
        height: 3 * FONT_HEIGHT as u32,
        pitch,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    read(&mut console, &mut screen, b"\x1b[?25l\x1b[44m\x1b[3;1H\n");
    let blue = screen.format.encode(Color::Blue);
    assert_eq!(read_pixel(&screen, 0, 2 * FONT_HEIGHT as u32), blue);

    read(&mut console, &mut screen, b"\x1b[42m\x1b[1;1H\x1bM");
    let green = screen.format.encode(Color::Green);
    assert_eq!(read_pixel(&screen, 0, 0), green);
}

#[test]
fn save_restore_and_private_cursor_modes_follow_vt100() {
    let (mut pixels, width, pitch) = screen_for(20, 32);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width,
        height: 32 * FONT_HEIGHT as u32,
        pitch,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    read(
        &mut console,
        &mut screen,
        b"\x1b[31m\x1b7\x1b[2;5H\x1b[32m\x1b8",
    );
    assert_eq!(console.cursor(), (0, 0));
    assert_eq!(console.foreground(), Color::Red);
    read(&mut console, &mut screen, b"\x1b[?25l");
    // Hidden cursor no longer marks the cell.
    let black = screen.format.encode(Color::Black);
    assert_eq!(read_pixel(&screen, 0, 0), black);
    read(&mut console, &mut screen, b"\x1b[?25h");
    assert_eq!(read_pixel(&screen, 0, 0), 0x00ff_ffff);
}

#[test]
fn a_full_row_uses_delayed_wrap() {
    let (mut pixels, width, pitch) = screen_for(10, 2);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width,
        height: 2 * FONT_HEIGHT as u32,
        pitch,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    read(&mut console, &mut screen, b"0123456789");
    assert_eq!(
        console.cursor(),
        (9, 0),
        "last cell holds the cursor until wrap"
    );
    read(&mut console, &mut screen, b"\x1b[?25l");
    assert!(cell_matches(&screen, 9, 0, b'9'));
    read(&mut console, &mut screen, b"A");
    assert_eq!(console.cursor(), (1, 1));
}

#[test]
fn vt_line_editor_repaint_replays_identically_whole_and_bytewise() {
    let sequence: &[u8] =
        b"\r\x1b[Jraven$ \x1b[38;5;183m/bin/uname\x1b[0m\x1b[90m \x1b[0m-a\r\x1b[20C";
    let (mut pixels_a, width, pitch) = screen_for(40, 4);
    let (mut pixels_b, _, _) = screen_for(40, 4);
    let mut screen_a = ScreenBuffer {
        pixels: &mut pixels_a,
        width,
        height: 4 * FONT_HEIGHT as u32,
        pitch,
        format: PixelFormat::Rgb888,
    };
    let mut screen_b = ScreenBuffer {
        pixels: &mut pixels_b,
        width,
        height: 4 * FONT_HEIGHT as u32,
        pitch,
        format: PixelFormat::Rgb888,
    };
    let mut console_a = TextConsole::new(&screen_a).expect("console");
    let mut console_b = TextConsole::new(&screen_b).expect("console");
    console_a.clear(&mut screen_a).expect("clear");
    console_b.clear(&mut screen_b).expect("clear");
    read(&mut console_a, &mut screen_a, sequence);
    assert_eq!(console_a.cursor(), (20, 0));
    for &byte in sequence {
        console_b.write(&mut screen_b, &[byte]).expect("byte");
    }
    assert_eq!(console_a.cursor(), console_b.cursor());
    assert_eq!(screen_a.pixels, screen_b.pixels);

    // Replay the same editor shape without SGR, then check every visible cell and that the
    // cursor reports the column the shell moved to.
    let plain: &[u8] = b"\r\x1b[Jraven$ /bin/uname -a\r\x1b[20C\x1b[?25l";
    let (mut pixels, width, pitch) = screen_for(40, 4);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width,
        height: 4 * FONT_HEIGHT as u32,
        pitch,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    read(&mut console, &mut screen, plain);
    assert_eq!(console.cursor(), (20, 0));
    for (column, byte) in b"raven$ /bin/uname -a".iter().copied().enumerate() {
        assert!(
            cell_matches(&screen, column as u32, 0, byte),
            "cell {column} ({byte:?})"
        );
    }
}

#[test]
fn csi_without_digits_still_produces_one_default_parameter() {
    let (mut pixels, width, pitch) = screen_for(20, 4);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width,
        height: 4 * FONT_HEIGHT as u32,
        pitch,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    read(&mut console, &mut screen, b"\x1b[J\x1b[m");
    assert_eq!(console.foreground(), Color::White);
    assert_eq!(console.background(), Color::Black);
}

#[test]
fn private_mode_one_and_keypad_escapes_track_input_modes() {
    let (mut pixels, width, pitch) = screen_for(20, 4);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width,
        height: 4 * FONT_HEIGHT as u32,
        pitch,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    assert!(!console.application_cursor());
    assert!(!console.application_keypad());
    read(&mut console, &mut screen, b"\x1b[?1h");
    assert!(console.application_cursor());
    assert!(!console.application_keypad());
    read(&mut console, &mut screen, b"\x1b=");
    assert!(console.application_keypad());
    read(&mut console, &mut screen, b"\x1b[?1;25l\x1b>");
    assert!(!console.application_cursor());
    assert!(!console.application_keypad());
    read(&mut console, &mut screen, b"\x1b[?25h\x1b[?1h\x1b=\x1bc");
    assert!(!console.application_cursor());
    assert!(!console.application_keypad());
}

fn write_rows(console: &mut TextConsole, screen: &mut ScreenBuffer<'_>, rows: &[u8]) {
    for (index, byte) in rows.iter().copied().enumerate() {
        let sequence = format!("\x1b[{};1H{}", index + 1, char::from(byte));
        read(console, screen, sequence.as_bytes());
    }
}

#[test]
fn decstbm_scrolls_only_the_region_and_fills_the_active_background() {
    let (mut pixels, width, pitch) = screen_for(10, 5);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width,
        height: 5 * FONT_HEIGHT as u32,
        pitch,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    read(&mut console, &mut screen, b"\x1b[?25l");
    write_rows(&mut console, &mut screen, b"01234");
    read(&mut console, &mut screen, b"\x1b[2;4r\x1b[44m\x1b[4;1H\n");
    assert!(cell_matches(&screen, 0, 0, b'0'));
    assert!(cell_matches(&screen, 0, 1, b'2'));
    assert!(cell_matches(&screen, 0, 2, b'3'));
    assert!(cell_matches(&screen, 0, 4, b'4'));
    let blue = screen.format.encode(Color::Blue);
    assert_eq!(read_pixel(&screen, 0, 3 * FONT_HEIGHT as u32), blue);

    read(&mut console, &mut screen, b"\x1b[2;1H\x1bM");
    let blue = screen.format.encode(Color::Blue);
    assert_eq!(read_pixel(&screen, 0, FONT_HEIGHT as u32), blue);
    assert!(cell_matches(&screen, 0, 2, b'2'));
    assert!(cell_matches(&screen, 0, 3, b'3'));
    assert!(cell_matches(&screen, 0, 0, b'0'));
    assert!(cell_matches(&screen, 0, 4, b'4'));
}

#[test]
fn origin_mode_clamps_cursor_motion_and_addressing_to_the_region() {
    let (mut pixels, width, pitch) = screen_for(10, 6);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width,
        height: 6 * FONT_HEIGHT as u32,
        pitch,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    read(&mut console, &mut screen, b"\x1b[2;4r\x1b[?6h");
    assert_eq!(console.cursor(), (0, 1));
    read(&mut console, &mut screen, b"\x1b[1;1H");
    assert_eq!(console.cursor(), (0, 1));
    read(&mut console, &mut screen, b"\x1b[9;10H");
    assert_eq!(console.cursor(), (9, 3));
    read(&mut console, &mut screen, b"\x1b[1B");
    assert_eq!(console.cursor(), (9, 3));
    read(&mut console, &mut screen, b"\x1b[9A");
    assert_eq!(console.cursor(), (9, 1));
    read(&mut console, &mut screen, b"\x1b[?6l");
    assert_eq!(console.cursor(), (0, 0));
    read(&mut console, &mut screen, b"\x1b[6;1H");
    assert_eq!(console.cursor(), (0, 5));
}

#[test]
fn insert_mode_and_ich_dch_shift_cells_and_blanks() {
    let (mut pixels, width, pitch) = screen_for(10, 2);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width,
        height: 2 * FONT_HEIGHT as u32,
        pitch,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    read(
        &mut console,
        &mut screen,
        b"\x1b[?25lABCDEF\x1b[1;3H\x1b[4hX",
    );
    assert_eq!(console.cursor(), (3, 0));
    for (column, byte) in b"ABXCDEF".iter().copied().enumerate() {
        assert!(
            cell_matches(&screen, column as u32, 0, byte),
            "cell {column}"
        );
    }
    read(&mut console, &mut screen, b"\x1b[4l\x1b[1;2HZ");
    assert!(cell_matches(&screen, 0, 0, b'A'));
    assert!(cell_matches(&screen, 1, 0, b'Z'));
    assert!(cell_matches(&screen, 2, 0, b'X'));

    let (mut pixels, width, pitch) = screen_for(8, 2);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width,
        height: 2 * FONT_HEIGHT as u32,
        pitch,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    read(
        &mut console,
        &mut screen,
        b"\x1b[?25lABCDEFGH\x1b[1;2H\x1b[2@",
    );
    for (column, byte) in b"A  BCDEF".iter().copied().enumerate() {
        if byte == b' ' {
            assert_eq!(read_pixel(&screen, column as u32 * FONT_WIDTH as u32, 0), 0);
        } else {
            assert!(
                cell_matches(&screen, column as u32, 0, byte),
                "cell {column}"
            );
        }
    }
    assert_eq!(console.cursor(), (1, 0));
    read(&mut console, &mut screen, b"\x1b[2P");
    for (column, byte) in b"ABCDEF  ".iter().copied().enumerate() {
        if byte == b' ' {
            assert_eq!(read_pixel(&screen, column as u32 * FONT_WIDTH as u32, 0), 0);
        } else {
            assert!(
                cell_matches(&screen, column as u32, 0, byte),
                "cell {column}"
            );
        }
    }
}

#[test]
fn insert_delete_lines_and_scroll_up_down_operate_within_the_region() {
    let (mut pixels, width, pitch) = screen_for(10, 6);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width,
        height: 6 * FONT_HEIGHT as u32,
        pitch,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    read(&mut console, &mut screen, b"\x1b[?25l");
    write_rows(&mut console, &mut screen, b"012345");
    read(&mut console, &mut screen, b"\x1b[2;5r\x1b[3;1H\x1b[L");
    assert!(cell_matches(&screen, 0, 0, b'0'));
    assert!(cell_matches(&screen, 0, 1, b'1'));
    assert!(cell_matches(&screen, 0, 3, b'2'));
    assert!(cell_matches(&screen, 0, 4, b'3'));
    assert!(cell_matches(&screen, 0, 5, b'5'));

    read(&mut console, &mut screen, b"\x1b[M");
    assert!(cell_matches(&screen, 0, 2, b'2'));
    assert!(cell_matches(&screen, 0, 3, b'3'));
    assert_eq!(read_pixel(&screen, 0, 4 * FONT_HEIGHT as u32), 0);

    // A fresh region verifies explicit scroll up and down commands.
    let (mut pixels, width, pitch) = screen_for(10, 6);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width,
        height: 6 * FONT_HEIGHT as u32,
        pitch,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    read(&mut console, &mut screen, b"\x1b[?25l");
    write_rows(&mut console, &mut screen, b"012345");
    read(&mut console, &mut screen, b"\x1b[2;5r\x1b[2S");
    assert!(cell_matches(&screen, 0, 0, b'0'));
    assert!(cell_matches(&screen, 0, 1, b'3'));
    assert!(cell_matches(&screen, 0, 2, b'4'));
    assert_eq!(read_pixel(&screen, 0, 3 * FONT_HEIGHT as u32), 0);
    assert_eq!(read_pixel(&screen, 0, 4 * FONT_HEIGHT as u32), 0);
    assert!(cell_matches(&screen, 0, 5, b'5'));
    read(&mut console, &mut screen, b"\x1b[2T");
    assert_eq!(read_pixel(&screen, 0, FONT_HEIGHT as u32), 0);
    assert_eq!(read_pixel(&screen, 0, 2 * FONT_HEIGHT as u32), 0);
    assert!(cell_matches(&screen, 0, 3, b'3'));
    assert!(cell_matches(&screen, 0, 4, b'4'));
}

#[test]
fn tab_stops_support_hts_tbc_cht_and_cbt() {
    let (mut pixels, width, pitch) = screen_for(24, 2);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width,
        height: 2 * FONT_HEIGHT as u32,
        pitch,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    read(&mut console, &mut screen, b"\x1b[?25lA\tB");
    assert!(cell_matches(&screen, 0, 0, b'A'));
    assert!(cell_matches(&screen, 8, 0, b'B'));

    read(
        &mut console,
        &mut screen,
        b"\x1b[3g\x1b[1;5H\x1bH\x1b[1;11H\x1bH\x1b[1;1H\x1b[?25l",
    );
    read(&mut console, &mut screen, b"\x1b[1;1HX\tY\tZ");
    assert!(cell_matches(&screen, 4, 0, b'Y'));
    assert!(cell_matches(&screen, 10, 0, b'Z'));
    assert_eq!(console.cursor(), (11, 0));
    read(&mut console, &mut screen, b"\x1b[2Z");
    assert_eq!(console.cursor(), (4, 0));
    read(&mut console, &mut screen, b"\x1b[1;1H\x1b[2I");
    assert_eq!(console.cursor(), (10, 0));
    read(
        &mut console,
        &mut screen,
        b"\x1b[1;11H\x1b[0g\x1b[1;6H\x1b[Z",
    );
    assert_eq!(console.cursor(), (4, 0));
}

#[test]
fn csi_position_aliases_and_invalid_scroll_region_keep_vt_semantics() {
    let (mut pixels, width, pitch) = screen_for(10, 4);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width,
        height: 4 * FONT_HEIGHT as u32,
        pitch,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    read(&mut console, &mut screen, b"\x1b[5`");
    assert_eq!(console.cursor(), (4, 0));
    read(&mut console, &mut screen, b"\x1b[2a");
    assert_eq!(console.cursor(), (6, 0));
    read(&mut console, &mut screen, b"\x1b[3d");
    assert_eq!(console.cursor(), (6, 2));
    read(&mut console, &mut screen, b"\x1b[1e");
    assert_eq!(console.cursor(), (6, 3));
    read(&mut console, &mut screen, b"\x1b[4;2r");
    assert!(console.scroll_top == 0 && console.scroll_bottom == 3);
}

#[test]
fn hard_reset_restores_default_modes_and_full_screen_scrolling() {
    let (mut pixels, width, pitch) = screen_for(12, 4);
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width,
        height: 4 * FONT_HEIGHT as u32,
        pitch,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).expect("console");
    console.clear(&mut screen).expect("clear");
    read(
        &mut console,
        &mut screen,
        b"\x1b[41m\x1b[2;3r\x1b[?6h\x1b[4h\x1b[3gA\x1bc",
    );
    assert_eq!(console.cursor(), (0, 0));
    assert_eq!(console.foreground(), Color::White);
    assert_eq!(console.background(), Color::Black);
    assert!(!console.application_cursor());
    assert!(!console.application_keypad());
    let black = screen.format.encode(Color::Black);
    assert_eq!(read_pixel(&screen, 0, 0), 0x00ff_ffff);
    read(&mut console, &mut screen, b"\x1b[?25l");
    assert_eq!(read_pixel(&screen, 0, 0), black);

    // Default tab stops and overwrite mode are restored; scrolling uses the full screen again.
    read(&mut console, &mut screen, b"A\tB");
    assert!(cell_matches(&screen, 8, 0, b'B'));
    read(&mut console, &mut screen, b"\x1b[2;1HD\x1b[1;1HC");
    assert!(cell_matches(&screen, 0, 0, b'C'));
    assert!(cell_matches(&screen, 0, 1, b'D'));
    read(&mut console, &mut screen, b"\x1b[4;1H\n");
    assert!(cell_matches(&screen, 0, 0, b'D'));
    assert_eq!(read_pixel(&screen, 0, FONT_HEIGHT as u32), 0);
}

#[test]
fn a_short_screen_is_rejected() {
    let mut pixels = vec![0u8; 10];
    let screen = ScreenBuffer {
        pixels: &mut pixels,
        width: 80,
        height: 32,
        pitch: 320,
        format: PixelFormat::Rgb888,
    };
    assert_eq!(
        TextConsole::new(&screen).err(),
        Some(TextError::ScreenTooSmall)
    );
}
#[test]
fn alternate_screen_restores_primary_cells_without_optional_pixel_storage() {
    let mut pixels = [0; 32 * 32 * 4];
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width: 32,
        height: 32,
        pitch: 32 * 4,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).unwrap();
    console.clear(&mut screen).unwrap();
    console.write(&mut screen, b"\x1b[?25lA").unwrap();
    let primary = screen.pixels.to_vec();
    console.write(&mut screen, b"\x1b[?1049h").unwrap();
    console.write(&mut screen, b"B").unwrap();
    assert_ne!(screen.pixels, primary);
    console.write(&mut screen, b"\x1b[?1049l").unwrap();
    assert_eq!(console.cursor(), (1, 0));
    assert_eq!(screen.pixels, primary);
}

fn golden_hash(bytes: &[u8]) -> (u64, u64) {
    let mut fnv = 0xcbf29ce484222325u64;
    let mut djb = 5381u64;
    for &byte in bytes {
        fnv ^= u64::from(byte);
        fnv = fnv.wrapping_mul(0x100000001b3);
        djb = djb.wrapping_mul(33) ^ u64::from(byte);
    }
    (fnv, djb)
}

fn golden_styled_sequence(rows: u32) -> Vec<u8> {
    let mut s = String::new();
    s.push_str("\x1b[?25h\x1b[H\x1b[2J");
    s.push_str("\x1b[1;1H\x1b[1;38;2;80;250;123;48;5;16mRaven\x1b[0m \x1b[4mUnderline\x1b[0m \x1b[7mReverse\x1b[0m \x1b[38;5;183m256-colour\x1b[0m");
    s.push_str("\r\n\x1b[38;5;45m\u{250c}\u{2500}\u{252c}\u{2500}\u{2510} \u{2588}\u{2591}\u{2592}\u{2593} \u{2801}\u{28ff} \u{2699} \u{25b8} \u{25be} \u{2610}\u{2611}\x1b[0m");
    s.push_str("\r\narrow: \u{2191}\u{2193}\u{2022} powerline \u{e0b0}\u{e0b2} latin \u{00e9}\u{00fc}\u{00f1} greek \u{03a9}\u{03b1}\u{03c0} cyrillic \u{0416}\u{042e}");
    s.push_str("\r\n");
    for i in 0..rows.saturating_sub(4) {
        s.push_str(&format!(
            "\x1b[0mline {i:02}: \x1b[32mabcdefghij\x1b[0m \x1b[33m0123456789\x1b[0m\r\n"
        ));
    }
    s.push_str("\x1b[4;3r\x1b[10;1H\n\n\x1b[r");
    s.push_str("\x1b[?25h");
    s.into_bytes()
}

#[test]
fn pixel_output_matches_recorded_pre_refactor_reference_at_identical_geometry() {
    let font8 = &crate::fonts()[1];
    let font12 = &crate::fonts()[3];
    for (label, font, width, height, format, fnv, djb) in [
        (
            "920x528-rgb888",
            font8,
            920u32,
            528u32,
            PixelFormat::Rgb888,
            0xa522e5cc47ba925cu64,
            0x27dff0a3a60dfa82u64,
        ),
        (
            "1728x960-rgb888",
            font12,
            1728,
            960,
            PixelFormat::Rgb888,
            0xf98108b200091544,
            0xad9146ce6cb6233a,
        ),
        (
            "920x528-rgb565",
            font8,
            920,
            528,
            PixelFormat::Rgb565,
            0x41b1739a947bbed2,
            0x2e074caa767b0308,
        ),
        (
            "920x528-indexed8",
            font8,
            920,
            528,
            PixelFormat::Indexed8,
            0x757a98dcbc413a3f,
            0xfde7710646736a07,
        ),
    ] {
        let bpp = format.bytes_per_pixel() as u32;
        let mut pixels = vec![0u8; (width * height * bpp) as usize];
        let mut console;
        {
            let mut screen = ScreenBuffer {
                pixels: &mut pixels,
                width,
                height,
                pitch: width * bpp,
                format,
            };
            console = TextConsole::with_font(&screen, font).unwrap();
            console.clear(&mut screen).unwrap();
            console
                .write(
                    &mut screen,
                    &golden_styled_sequence(height / font.height() as u32),
                )
                .unwrap();
        }
        assert_eq!(
            golden_hash(&pixels),
            (fnv, djb),
            "{label} styled pixels changed"
        );
        {
            let mut screen = ScreenBuffer {
                pixels: &mut pixels,
                width,
                height,
                pitch: width * bpp,
                format,
            };
            console.write(&mut screen, b"\x1b[?25h").unwrap();
            for i in 0..45 {
                let line = format!("line-{i:04} abcdefghijklmnopqrstuvwxyz 0123456789\r\n");
                console.write(&mut screen, line.as_bytes()).unwrap();
            }
        }
        assert_eq!(console.cursor().1, height / font.height() as u32 - 1);
    }
    // Alternate screen reference from the pre-refactor implementation with cell tracking enabled.
    let width = 1728u32;
    let height = 960u32;
    let mut pixels = vec![0u8; (width * height * 4) as usize];
    let mut console;
    {
        let mut screen = ScreenBuffer {
            pixels: &mut pixels,
            width,
            height,
            pitch: width * 4,
            format: PixelFormat::Rgb888,
        };
        console = TextConsole::with_font(&screen, font12).unwrap();
        console.clear(&mut screen).unwrap();
        console
            .write(&mut screen, b"\x1b[2;3Hprimary shell text\x1b[?25l")
            .unwrap();
    }
    assert_eq!(
        golden_hash(&pixels),
        (0xba8895d9f0e63d5cu64, 0x74bf4b2dccd0a13a)
    );
    {
        let mut screen = ScreenBuffer {
            pixels: &mut pixels,
            width,
            height,
            pitch: width * 4,
            format: PixelFormat::Rgb888,
        };
        console
            .write(
                &mut screen,
                b"\x1b[?1049h\x1b[2J\x1b[4;5Halternate \xe2\x96\x88\xe2\xa0\x81\x1b[1;31mred\x1b[0m",
            )
            .unwrap();
    }
    assert_eq!(
        golden_hash(&pixels),
        (0x57f2a9ccdd35fe05u64, 0xb754821e59567a05)
    );
    {
        let mut screen = ScreenBuffer {
            pixels: &mut pixels,
            width,
            height,
            pitch: width * 4,
            format: PixelFormat::Rgb888,
        };
        console.write(&mut screen, b"\x1b[?1049l").unwrap();
    }
    assert_eq!(console.cursor(), (20, 1));
    assert_eq!(
        golden_hash(&pixels),
        (0xba8895d9f0e63d5cu64, 0x74bf4b2dccd0a13a)
    );
    {
        let mut screen = ScreenBuffer {
            pixels: &mut pixels,
            width,
            height,
            pitch: width * 4,
            format: PixelFormat::Rgb888,
        };
        console
            .write(
                &mut screen,
                b"\x1b[?25h\x1b[2;1H\x1b[4@AB\x1b[2P\x1b[3L\x1b[1M",
            )
            .unwrap();
    }
    assert_eq!(console.cursor(), (2, 1));
    assert_eq!(
        golden_hash(&pixels),
        (0x35caaf6bd7fdce05u64, 0x0217bf6c82070205)
    );
}

#[test]
fn streamed_utf8_and_alternate_screen_keep_the_primary_image() {
    let mut pixels = [0; 32 * 32 * 4];
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width: 32,
        height: 32,
        pitch: 32 * 4,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).unwrap();
    console.clear(&mut screen).unwrap();
    console.write(&mut screen, b"\x1b[?25lA").unwrap();
    let primary = screen.pixels.to_vec();
    console.write(&mut screen, b"\x1b[?1049h").unwrap();
    for byte in "█⠁".bytes() {
        console.write(&mut screen, &[byte]).unwrap();
    }
    assert_eq!(console.cursor(), (2, 0));
    assert_eq!(
        &screen.pixels[..4],
        &screen.format.encode(Color::White).to_le_bytes()
    );
    console.write(&mut screen, b"\x1b[?1049l").unwrap();
    assert_eq!(console.cursor(), (1, 0));
    assert_eq!(screen.pixels, primary);
}

#[test]
fn bold_sgr_selects_the_native_bold_face_and_restores_the_regular_face() {
    let mut regular_pixels = screen32(16, 32);
    let mut bold_pixels = screen32(16, 32);
    fn screen_parts(pixels: &mut [u8]) -> ScreenBuffer<'_> {
        ScreenBuffer {
            pixels,
            width: 16,
            height: 32,
            pitch: 64,
            format: PixelFormat::Rgb888,
        }
    }
    let mut regular = TextConsole::new(&screen_parts(&mut regular_pixels)).unwrap();
    let mut bold = TextConsole::new(&screen_parts(&mut bold_pixels)).unwrap();
    {
        let mut screen = screen_parts(&mut regular_pixels);
        regular.clear(&mut screen).unwrap();
        regular.write(&mut screen, b"\x1b[?25l\x1b[1;1HA").unwrap();
    }
    {
        let mut screen = screen_parts(&mut bold_pixels);
        bold.clear(&mut screen).unwrap();
        bold.write(&mut screen, b"\x1b[?25l\x1b[1;1H\x1b[1mA")
            .unwrap();
    }
    assert_ne!(regular_pixels, bold_pixels);
    let font = crate::font::default_font();
    let regular_screen = screen_parts(&mut regular_pixels);
    let bold_screen = screen_parts(&mut bold_pixels);
    let mut differs = false;
    for y in 0..font.height() {
        let regular_bits = font.glyph_row('A', y, false);
        let bold_bits = font.glyph_row('A', y, true);
        differs |= regular_bits != bold_bits;
        for x in 0..font.width() {
            let x = x as u32;
            let y = y as u32;
            let expected_regular = if regular_bits & (1u32 << (font.width() - 1 - x as usize)) != 0
            {
                screen32_white()
            } else {
                0
            };
            let expected_bold = if bold_bits & (1u32 << (font.width() - 1 - x as usize)) != 0 {
                screen32_white()
            } else {
                0
            };
            assert_eq!(read_pixel(&regular_screen, x, y), expected_regular);
            assert_eq!(read_pixel(&bold_screen, x, y), expected_bold);
        }
    }
    assert!(differs, "regular and bold A bitmaps must differ");
}

fn screen32_white() -> u32 {
    PixelFormat::Rgb888.encode(Color::White)
}

#[test]
fn selected_native_font_drives_console_grid_damage_and_ui_fallback_pixels() {
    let layout = crate::present::ConsoleLayout::new(1280, 720).unwrap();
    assert_eq!((layout.font.width(), layout.font.height()), (12, 24));
    assert_eq!(layout.columns(), 106);
    assert_eq!(layout.rows(), 30);
    let mut pixels = vec![0u8; (layout.width * layout.height * 4) as usize];
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width: layout.width,
        height: layout.height,
        pitch: layout.width * 4,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::with_font(&screen, layout.font).unwrap();
    assert_eq!((console.columns(), console.rows()), (106, 30));
    console.clear(&mut screen).unwrap();
    console.write(&mut screen, b"\x1b[?25l").unwrap();
    let damage = console.write(&mut screen, b"\x1b[30;106HZ").unwrap();
    assert_eq!(damage.first, 29 * 24);
    assert_eq!(damage.last, 30 * 24 - 1);
    let empty_damage = console.write_damage(&mut screen, b"").unwrap();
    let mut bands = empty_damage.ranges();
    assert!(bands.next().is_none());

    let hidden_screen = ScreenBuffer {
        pixels: &mut pixels,
        width: layout.width,
        height: layout.height,
        pitch: layout.width * 4,
        format: PixelFormat::Rgb888,
    };
    let cell_x = 105 * 12;
    let cell_y = 29 * 24;
    for y in 0..layout.font.height() {
        let bits = layout.font.glyph_row('Z', y, false);
        for x in 0..layout.font.width() {
            let expected = if bits & (1u32 << (layout.font.width() - 1 - x)) != 0 {
                screen32_white()
            } else {
                0
            };
            assert_eq!(
                read_pixel(&hidden_screen, (cell_x + x) as u32, (cell_y + y) as u32),
                expected
            );
        }
    }

    let mut icon_pixels = vec![0u8; (layout.width * 32 * 4) as usize];
    let mut icon_screen = ScreenBuffer {
        pixels: &mut icon_pixels,
        width: layout.width,
        height: 32,
        pitch: layout.width * 4,
        format: PixelFormat::Rgb888,
    };
    let mut icon_console = TextConsole::with_font(&icon_screen, layout.font).unwrap();
    icon_console.clear(&mut icon_screen).unwrap();
    icon_console
        .write(
            &mut icon_screen,
            "\x1b[?25l\x1b[1;1H\u{256d}\u{2500}\u{256e}\u{25a3}\u{25b8}\u{2611}\u{2699}\u{2594}\u{2595}"
                .as_bytes(),
        )
        .unwrap();
    let icon_screen = ScreenBuffer {
        pixels: &mut icon_pixels,
        width: layout.width,
        height: 32,
        pitch: layout.width * 4,
        format: PixelFormat::Rgb888,
    };
    let characters = [
        '\u{256d}', '\u{2500}', '\u{256e}', '\u{25a3}', '\u{25b8}', '\u{2611}', '\u{2699}',
        '\u{2594}', '\u{2595}',
    ];
    for (column, character) in characters.iter().copied().enumerate() {
        for y in 0..layout.font.height() {
            let bits = layout.font.glyph_row(character, y, false);
            for x in 0..layout.font.width() {
                let expected = if bits & (1u32 << (layout.font.width() - 1 - x)) != 0 {
                    screen32_white()
                } else {
                    0
                };
                assert_eq!(
                    read_pixel(
                        &icon_screen,
                        (column * layout.font.width() + x) as u32,
                        y as u32
                    ),
                    expected,
                    "character U+{:04X} pixel {x},{y}",
                    character as u32
                );
            }
        }
    }
}

#[test]
fn repeated_cells_and_nonprinting_updates_do_not_damage_hidden_cursor_screen() {
    let mut pixels = [0; 32 * 32 * 4];
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width: 32,
        height: 32,
        pitch: 32 * 4,
        format: PixelFormat::Rgb888,
    };
    let mut console = TextConsole::new(&screen).unwrap();
    console.clear(&mut screen).unwrap();
    console.write(&mut screen, b"\x1b[?25l\x1b[2;3HA").unwrap();
    let dirty = console.write(&mut screen, b"\x1b[2;3HA\x1b[32m").unwrap();
    assert!(dirty.is_empty());
    let dirty = console.write(&mut screen, b"\x1b[2;3HA").unwrap();
    assert_eq!(
        dirty,
        DirtyRows {
            first: 16,
            last: 31
        }
    );
}
