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
        std::format!("R A V E N   B S D\n{}\n", "─".repeat(80))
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
fn diagnostic_rows_have_elapsed_component_and_message() {
    let mut out = String::new();
    Console::new()
        .diagnostic(&mut out, 1234, b"netd: interface eth0 10.0.2.15/24\n")
        .unwrap();
    assert_eq!(
        plain(&out),
        "001.23  netd                interface eth0 10.0.2.15/24\n"
    );
    assert!(out.contains("\x1b["));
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
fn control_sequences_cannot_escape_the_enclosure() {
    let mut out = String::new();
    Console::new()
        .diagnostic(&mut out, 0, b"netd: \x1b[2J\rboom\tend")
        .unwrap();
    assert!(!plain(&out).contains('\r'));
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
    assert_eq!(plain(&out), std::format!("{}\n", "─".repeat(80)));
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
fn keyboard_milestones_use_status_colors_without_changing_plain_text() {
    for (body, color) in [
        ("keyboard: Apple 05ac:021d ready (2 hubs)\n", "\x1b[32m"),
        (
            "keyboard: unavailable; hotplug remains active\n",
            "\x1b[33m",
        ),
        ("keyboard: setup failed\n", "\x1b[31m"),
    ] {
        let mut output = String::new();
        Console::new()
            .diagnostic(&mut output, 2500, body.as_bytes())
            .unwrap();
        assert!(output.contains(color));
        assert!(plain(&output).starts_with("002.50  keyboard"));
        assert!(plain(&output).ends_with(body.split_once(": ").unwrap().1));
    }
}
