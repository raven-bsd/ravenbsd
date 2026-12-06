// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the bounded `fb:console` text model.

use super::*;

fn feed(screen: &mut TextScreen, bytes: &[u8]) -> Vec<u8> {
    let mut emit = Vec::new();
    let consumed = screen.apply(bytes, &mut emit);
    assert_eq!(consumed, bytes.len());
    emit
}

fn screen(columns: usize, rows: usize) -> TextScreen {
    TextScreen::with_geometry(columns, rows).expect("valid geometry")
}

#[test]
fn geometry_is_bounded_and_defaults_to_the_pi4_console() {
    let default = TextScreen::new();
    assert_eq!(default.columns(), DEFAULT_COLUMNS);
    assert_eq!(default.rows(), DEFAULT_ROWS);
    assert_eq!(DEFAULT_COLUMNS, 1024 / 8);
    assert_eq!(DEFAULT_ROWS, 768 / 16);
    assert_eq!(TextScreen::with_geometry(0, 1), Err(ScreenError::Empty));
    assert_eq!(TextScreen::with_geometry(1, 0), Err(ScreenError::Empty));
    assert_eq!(
        TextScreen::with_geometry(MAX_COLUMNS + 1, 1),
        Err(ScreenError::TooWide)
    );
    assert_eq!(
        TextScreen::with_geometry(1, MAX_ROWS + 1),
        Err(ScreenError::TooTall)
    );
}

#[test]
fn printable_bytes_advance_the_cursor_and_are_emitted() {
    let mut display = screen(8, 2);
    let emit = feed(&mut display, b"abc");
    assert_eq!(emit, b"abc");
    assert_eq!(display.cursor(), (3, 0));
    assert_eq!(display.line(0), Some(b"abc".as_slice()));
    assert_eq!(display.cell(0, 0), Some(b'a'));
}

#[test]
fn wrap_and_scroll_keep_the_last_rows() {
    let mut display = screen(4, 2);
    let emit = feed(&mut display, b"abcdefghij");
    assert_eq!(emit, b"abcdefghij");
    assert_eq!(display.line(0), Some(b"efgh".as_slice()));
    assert_eq!(display.line(1), Some(b"ij".as_slice()));
    assert_eq!(display.cursor(), (2, 1));
}

#[test]
fn carriage_return_overwrites_from_column_zero() {
    let mut display = screen(8, 2);
    feed(&mut display, b"abc\rxy");
    assert_eq!(display.line(0), Some(b"xyc".as_slice()));
    assert_eq!(display.cursor(), (2, 0));
}

#[test]
fn backspace_clears_the_previous_cell_and_is_emitted() {
    let mut display = screen(8, 1);
    let emit = feed(&mut display, b"ab\x08");
    assert_eq!(emit, b"ab\x08");
    assert_eq!(display.line(0), Some(b"a".as_slice()));
    assert_eq!(display.cursor(), (1, 0));
}

#[test]
fn tab_advances_to_the_kernel_tab_stops() {
    let mut display = screen(12, 1);
    let emit = feed(&mut display, b"a\tb");
    assert_eq!(emit, b"a   b");
    assert_eq!(display.line(0), Some(b"a   b".as_slice()));
    assert_eq!(display.cursor(), (5, 0));
}

#[test]
fn ansi_erase_line_handles_all_three_arguments() {
    let mut whole = screen(8, 1);
    feed(&mut whole, b"abcdef\x1b[1;3H\x1b[2K");
    assert_eq!(whole.line(0), Some(b"".as_slice()));

    let mut tail = screen(8, 1);
    feed(&mut tail, b"abcdef\x1b[1;3H\x1b[0K");
    assert_eq!(tail.line(0), Some(b"ab".as_slice()));

    let mut head = screen(8, 1);
    feed(&mut head, b"abcdef\x1b[1;3H\x1b[1K");
    assert_eq!(head.line(0), Some(b"   def".as_slice()));
}

#[test]
fn ansi_erase_display_handles_all_three_arguments() {
    let mut tail = screen(5, 3);
    feed(&mut tail, b"abcd\r\nefgh\r\nijkl");
    feed(&mut tail, b"\x1b[2;2H\x1b[0J");
    assert_eq!(tail.line(0), Some(b"abcd".as_slice()));
    assert_eq!(tail.line(1), Some(b"e".as_slice()));
    assert_eq!(tail.line(2), Some(b"".as_slice()));

    let mut head = screen(5, 3);
    feed(&mut head, b"abcd\r\nefgh\r\nijkl");
    feed(&mut head, b"\x1b[2;2H\x1b[1J");
    assert_eq!(head.line(0), Some(b"".as_slice()));
    assert_eq!(head.line(1), Some(b"  gh".as_slice()));

    let mut whole = screen(5, 3);
    feed(&mut whole, b"abcd\r\nefgh\r\nijkl");
    feed(&mut whole, b"\x1b[2J");
    assert_eq!(whole.line(0), Some(b"".as_slice()));
    assert_eq!(whole.line(1), Some(b"".as_slice()));
    assert_eq!(whole.line(2), Some(b"".as_slice()));
}

#[test]
fn ansi_cursor_position_and_movement_are_bounded() {
    let mut display = screen(10, 4);
    feed(&mut display, b"\x1b[3;4HZ");
    assert_eq!(display.cursor(), (4, 2));
    assert_eq!(display.cell(3, 2), Some(b'Z'));
    feed(&mut display, b"\x1b[99;99H");
    assert_eq!(display.cursor(), (9, 3));
    feed(&mut display, b"\x1b[99A\x1b[99D");
    assert_eq!(display.cursor(), (0, 0));
    feed(&mut display, b"\x1b[2B\x1b[3C");
    assert_eq!(display.cursor(), (3, 2));
}

#[test]
fn ansi_erase_character_does_not_move_the_cursor() {
    let mut display = screen(8, 1);
    feed(&mut display, b"abcdef\x1b[1;3H\x1b[2X");
    assert_eq!(display.cursor(), (2, 0));
    assert_eq!(display.line(0), Some(b"ab  ef".as_slice()));
}

#[test]
fn split_escape_sequences_are_parsed_across_writes() {
    let mut display = screen(8, 2);
    feed(&mut display, b"abcdef\x1b[");
    feed(&mut display, b"1;2");
    feed(&mut display, b"HX");
    assert_eq!(display.cursor(), (2, 0));
    assert_eq!(display.cell(1, 0), Some(b'X'));
}

#[test]
fn unknown_and_private_sequences_leave_the_screen_alone() {
    let mut display = screen(8, 2);
    let emit = feed(&mut display, b"ok\x1b[?25labc\x1b[99z");
    assert_eq!(emit, b"okabc");
    assert_eq!(display.line(0), Some(b"okabc".as_slice()));
}

#[test]
fn ansi_bytes_are_not_emitted_to_the_plain_console() {
    let mut display = screen(8, 2);
    let emit = feed(&mut display, b"a\x1b[2Kb\x1b[1;1Hc");
    assert_eq!(emit, b"abc");
}

#[test]
fn overlong_parameters_saturate_without_panicking() {
    let mut display = screen(8, 2);
    feed(
        &mut display,
        b"\x1b[99999999999999999999;99999999999999999999H",
    );
    assert_eq!(display.cursor(), (7, 1));
    feed(&mut display, b"\x1b[1;1H");
    assert_eq!(display.cursor(), (0, 0));
}

#[test]
fn control_bytes_other_than_cr_lf_bs_tab_are_ignored() {
    let mut display = screen(8, 1);
    let emit = feed(&mut display, b"a\x00\x01b");
    assert_eq!(emit, b"ab");
    assert_eq!(display.line(0), Some(b"ab".as_slice()));
}

#[test]
fn login_transcript_renders_on_the_text_screen() {
    let mut display = screen(80, 24);
    feed(
        &mut display,
        b"\r\nWelcome to RavenBSD 0.1\r\nlogin: root\r\nPassword: \r\n",
    );
    assert_eq!(display.line(0), Some(b"".as_slice()));
    assert_eq!(display.line(1), Some(b"Welcome to RavenBSD 0.1".as_slice()));
    assert_eq!(display.line(2), Some(b"login: root".as_slice()));
    assert_eq!(display.line(3), Some(b"Password:".as_slice()));
    assert_eq!(display.cursor(), (0, 4));
}
