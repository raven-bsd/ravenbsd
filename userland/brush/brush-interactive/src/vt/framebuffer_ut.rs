// SPDX-License-Identifier: MIT
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Replay the actual shell renderer, not hand-written lookalike escape sequences.

use super::VtRenderer;
use raven_fb::{PixelFormat, ScreenBuffer, TextConsole, glyph};

#[test]
fn actual_editor_redraws_preserve_glyphs_cursor_and_transport_splits() -> std::io::Result<()> {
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
            width: (columns * 8) as u32,
            height: (rows * 16) as u32,
            pitch: (columns * 8 * 4) as u32,
            format: PixelFormat::Rgb888,
        };
        let mut console = TextConsole::new(&screen).unwrap();
        console.clear(&mut screen).unwrap();
        let mut renderer = VtRenderer::default();
        let mut reference = vt100::Parser::new(
            std::num::NonZeroU16::new(rows as u16).unwrap(),
            std::num::NonZeroU16::new(columns as u16).unwrap(),
            0,
        );
        for (text, cursor) in edits {
            let mut output = Vec::new();
            renderer.draw(&mut output, "raven$ ", text, cursor, columns, None)?;
            assert!(output.starts_with(b"\x1b[?2026h"));
            assert!(output.ends_with(b"\x1b[?2026l"));
            for chunk in output.chunks(split) {
                console.write(&mut screen, chunk).unwrap();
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
            console.write(&mut screen, b"\x1b[?25l").unwrap();
            for y in 0..rows {
                for x in 0..columns {
                    let cell = reference.screen().cell(y as u16, x as u16).unwrap();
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
            console.write(&mut screen, b"\x1b[?25h").unwrap();
        }
    }
    Ok(())
}
