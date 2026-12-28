// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

extern crate std;

use super::*;
use std::string::String;

fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut escape = false;
    for ch in text.chars() {
        if ch == '\x1b' {
            escape = true;
        } else if escape {
            if ch == 'm' {
                escape = false;
            }
        } else {
            out.push(ch);
        }
    }
    out
}

#[test]
fn heading_starts_with_title_and_exactly_eighty_unicode_columns() {
    let mut out = String::new();
    heading(&mut out, false).unwrap();
    assert_eq!(
        plain(&out),
        std::format!("R A V E N   B S D\r\n{}\r\n", "─".repeat(80))
    );
}

#[test]
fn ascii_is_explicit_and_never_uses_cp437() {
    let mut out = String::new();
    heading(&mut out, true).unwrap();
    assert_eq!(plain(&out).lines().nth(1).unwrap(), "-".repeat(80));
    assert!(out.is_ascii());
}

#[test]
fn serial_preserves_records_and_sanitizes_without_inserting_prefixes() {
    let mut out = String::new();
    let body = std::format!("genet0: {}\r\x1b\npaging: long record\n", "a".repeat(220));
    let mut console = Console::serial();
    console.diagnostic(&mut out, 1234, body.as_bytes()).unwrap();
    let text = plain(&out);
    assert_eq!(text.lines().count(), 2);
    assert!(text.contains(&"a".repeat(220)));
    assert!(!text.replace("\r\n", "\n").contains('\r'));
    assert!(!text.contains('\x1b'));
    console.finish(&mut out).unwrap();
    let finished = out.clone();
    console.diagnostic(&mut out, 1235, b"late").unwrap();
    assert_eq!(finished, out);
}

#[test]
fn diagnostic_rows_have_elapsed_component_and_message() {
    let mut out = String::new();
    Console::new()
        .diagnostic(&mut out, 1234, b"netd: interface eth0 10.0.2.15/24\n")
        .unwrap();
    assert_eq!(
        plain(&out),
        "001.23  netd                interface eth0 10.0.2.15/24\r\n"
    );
    assert!(out.contains("\x1b["));
}

#[test]
fn diagnostic_fits_the_visible_grid_without_splitting_the_final_value() {
    let message = "BMCR=1000 GTCR-write=0300 resets=2 starts=1 AUX=ff3c(current) GTSR=3800(current) idle-errors=0";
    let body = std::format!("genet0: {message}");
    for columns in [80, 102, 108, 119, 120, 121, 122, 128] {
        let mut out = String::new();
        Console::with_columns(columns)
            .diagnostic(&mut out, 3430, body.as_bytes())
            .unwrap();
        let text = plain(&out);
        assert!(text.lines().all(|l| l.len() <= columns));
        assert!(text.ends_with("idle-errors=0\r\n"), "{columns}: {text:?}");
        if columns >= 110 {
            assert_eq!(text.lines().count(), 1);
            assert!(text.contains(message));
        }
    }
}

#[test]
fn long_messages_wrap_without_exceeding_eighty_columns() {
    let mut out = String::new();
    Console::new()
        .diagnostic(
            &mut out,
            u64::MAX,
            std::format!("heap-grow: {}", "x".repeat(200)).as_bytes(),
        )
        .unwrap();
    let out = plain(&out);
    assert_eq!(out.lines().count(), 4);
    assert!(out.lines().all(|line| line.chars().count() <= 80));
    assert_eq!(out.chars().filter(|ch| *ch == 'x').count(), 200);
}

#[test]
fn detected_width_controls_message_wrap_and_both_enclosure_rules() {
    for columns in [29, 40, 80, 108, 144] {
        for ascii in [false, true] {
            let mut console = Console::with_columns(columns);
            console.ascii = ascii;
            let mut output = String::new();
            console.heading(&mut output).unwrap();
            let body = std::format!("devd: {}", "x".repeat(240));
            console
                .diagnostic(&mut output, 1234, body.as_bytes())
                .unwrap();
            console.finish(&mut output).unwrap();
            let output = plain(&output);
            let lines: std::vec::Vec<_> = output.lines().collect();
            let rule = if ascii { "-" } else { "─" }.repeat(columns);
            assert_eq!(lines[1], rule);
            assert_eq!(*lines.last().unwrap(), rule);
            let messages = &lines[2..lines.len() - 1];
            assert_eq!(messages.len(), 240usize.div_ceil(columns - 28));
            assert!(messages.iter().all(|line| line.chars().count() <= columns));
            assert_eq!(messages[0].chars().count(), columns);
            assert_eq!(
                messages
                    .iter()
                    .flat_map(|line| line.chars())
                    .filter(|ch| *ch == 'x')
                    .count(),
                240
            );
        }
    }
}

#[test]
fn unknown_or_unusable_width_retains_the_eighty_column_fallback() {
    for columns in [0, 1, 28] {
        let mut console = Console::with_columns(columns);
        let mut output = String::new();
        console.finish(&mut output).unwrap();
        assert_eq!(plain(&output), std::format!("{}\r\n", "─".repeat(80)));
    }
}

#[test]
fn control_sequences_cannot_escape_the_enclosure() {
    let mut out = String::new();
    Console::new()
        .diagnostic(&mut out, 0, b"netd: \x1b[2J\rboom\tend")
        .unwrap();
    assert!(!plain(&out).replace("\r\n", "\n").contains('\r'));
    assert!(!out.contains("\x1b[2J"));
    assert!(out.is_ascii());
}

#[test]
fn handoff_is_idempotent_and_silences_all_routine_diagnostics() {
    let mut console = Console::new();
    let mut out = String::new();
    console.finish(&mut out).unwrap();
    let finished = out.clone();
    console.finish(&mut out).unwrap();
    console.diagnostic(&mut out, 999, b"netd: ready\n").unwrap();
    assert_eq!(out, finished);
    assert_eq!(plain(&out), std::format!("{}\r\n", "─".repeat(80)));
}

#[test]
fn explicit_debug_destination_survives_handoff() {
    let mut console = Console::new();
    console.debug = true;
    let mut out = String::new();
    console.finish(&mut out).unwrap();
    console.diagnostic(&mut out, 999, b"netd: ready\n").unwrap();
    assert!(out.ends_with("netd: ready\n"));
}

#[test]
fn diagnostic_color_uses_only_the_level_and_does_not_print_it() {
    use raven_cmdline::LogLevel;

    for console in [Console::new(), Console::serial()] {
        for (level, body, color, expected) in [
            (
                LogLevel::Info,
                b"genet0: idle-errors=0".as_slice(),
                None,
                "002.50  genet0              idle-errors=0\r\n",
            ),
            (
                LogLevel::Warn,
                b"genet0: link is down".as_slice(),
                Some("\x1b[33m"),
                "002.50  genet0              link is down\r\n",
            ),
            (
                LogLevel::Error,
                b"genet0: device removed".as_slice(),
                Some("\x1b[31m"),
                "002.50  genet0              device removed\r\n",
            ),
        ] {
            let mut output = String::new();
            console
                .diagnostic_at(&mut output, 2500, level, body)
                .unwrap();
            assert_eq!(output.contains("\x1b[31m"), color == Some("\x1b[31m"));
            assert_eq!(output.contains("\x1b[33m"), color == Some("\x1b[33m"));
            assert_eq!(plain(&output), expected);
        }
    }
}
