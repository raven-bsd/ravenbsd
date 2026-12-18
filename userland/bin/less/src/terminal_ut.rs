// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use raven_tty_core::{Discipline, ECHO, ICANON, VMIN, VTIME};

#[test]
fn pager_accepts_single_keys_and_starts_each_line_at_column_zero() {
    let mut original = Termios::sane();
    original.oflag = 0;
    let settings = terminal_settings(original);
    assert_eq!(settings.lflag & (ICANON | ECHO), 0);
    assert_eq!((settings.cc(VMIN), settings.cc(VTIME)), (1, 0));
    let mut discipline = Discipline::default();
    discipline.set_termios(settings);
    let mut output = Vec::new();
    discipline.process_output(b"first\nsecond\n", &mut output);
    assert_eq!(output, b"first\r\nsecond\r\n");
}
