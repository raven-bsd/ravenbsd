// SPDX-License-Identifier: MIT
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Replay the actual shell renderer, not hand-written lookalike escape sequences.

use super::VtRenderer;
use raven_fb::{PixelFormat, ScreenBuffer, TextConsole, glyph};

#[test]
#[allow(clippy::panic_in_result_fn, reason = "assertions in tests")]
fn actual_editor_redraws_preserve_glyphs_cursor_and_transport_splits()
-> Result<(), Box<dyn std::error::Error>> {
    let columns = 100;
    let rows = 30;
    let long = "x".repeat(280);
    // Typing, left/right, deletion, history recall, completion and multi-row edits.
    let edits = [
        ("", 0),
        ("e", 1),
        ("ec", 2),
        ("echo", 4),
        ("echo", 2),
        ("eco", 2),
        ("echo", 3),
        ("echo", 4),
        ("echo hello", 10),
        ("uname -a", 8),
        ("/bin/uname", 10),
        (long.as_str(), 280),
        (long.as_str(), 101),
        ("echo done", 9),
    ];
    for split in [1, 7, 256, 4096] {
        let mut pixels = vec![0; columns * 8 * rows * 16 * 4];
        let mut screen = ScreenBuffer {
            pixels: &mut pixels,
            width: u32::try_from(columns * 8)?,
            height: u32::try_from(rows * 16)?,
            pitch: u32::try_from(columns * 8 * 4)?,
            format: PixelFormat::Rgb888,
        };
        let mut console = TextConsole::new(&screen).map_err(text_error)?;
        console.clear(&mut screen).map_err(text_error)?;
        let mut renderer = VtRenderer::default();
        let mut reference = vt100::Parser::new(
            std::num::NonZeroU16::new(u16::try_from(rows)?).ok_or("zero rows")?,
            std::num::NonZeroU16::new(u16::try_from(columns)?).ok_or("zero columns")?,
            0,
        );
        for (text, cursor) in edits {
            let mut output = Vec::new();
            renderer.draw(&mut output, "raven$ ", text, cursor, columns, None)?;
            assert!(output.starts_with(b"\x1b[?2026h"));
            assert!(output.ends_with(b"\x1b[?2026l"));
            for chunk in output.chunks(split) {
                console.write(&mut screen, chunk).map_err(text_error)?;
            }
            assert!(console.presentation_ready());
            reference.process(&output);
            let (row, column) = reference.screen().cursor_position();
            assert_eq!(
                console.cursor(),
                (u32::from(column), u32::from(row)),
                "cursor split={split} text={text:?}"
            );
            // Hide only the Raven cursor while checking every pixel, then restore it. This
            // catches glyph damage when moving over text, not just cursor-coordinate errors.
            console
                .write(&mut screen, b"\x1b[?25l")
                .map_err(text_error)?;
            for y in 0..rows {
                for x in 0..columns {
                    let cell = reference
                        .screen()
                        .cell(u16::try_from(y)?, u16::try_from(x)?)
                        .ok_or("missing VT cell")?;
                    let contents = cell.contents();
                    let byte = contents.as_bytes().first().copied().unwrap_or(b' ');
                    for (dy, bits) in glyph(byte).data.iter().enumerate() {
                        for dx in 0..8 {
                            let offset = ((y * 16 + dy) * columns * 8 + x * 8 + dx) * 4;
                            let expected = if bits & (0x80 >> dx) == 0 { 0 } else { 0xff };
                            assert_eq!(
                                screen.pixels[offset], expected,
                                "glyph split={split} cell={x},{y} text={text:?}"
                            );
                        }
                    }
                }
            }
            console
                .write(&mut screen, b"\x1b[?25h")
                .map_err(text_error)?;
        }
    }
    Ok(())
}

fn text_error(error: raven_fb::TextError) -> std::io::Error {
    std::io::Error::other(format!("{error:?}"))
}
