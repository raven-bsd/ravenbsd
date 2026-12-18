// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pure paging model for RavenBSD `less`.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use raven_tty_core::{ONLCR, OPOST, Termios, VMIN, VTIME};

/// Terminal settings used while accepting pager commands.
#[must_use]
pub fn terminal_settings(mut settings: Termios) -> Termios {
    settings.make_raw();
    // NetBSD less's set_termio_flags keeps newline translation for the screen.
    settings.oflag |= OPOST | ONLCR;
    settings.cc[VMIN] = 1;
    settings.cc[VTIME] = 0;
    settings
}

#[cfg(test)]
#[path = "terminal_ut.rs"]
mod terminal_tests;

/// Parsed command line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    /// Files to page; empty means standard input.
    pub files: Vec<String>,
}

/// The command line was not a valid `less` invocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsageError;

/// Parse `less [file ...]`.
///
/// # Errors
/// Unknown options are rejected; `--help` is handled by the shared Raven help layer.
pub fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Options, UsageError> {
    let mut files = Vec::new();
    let mut options = true;
    for argument in args {
        if options && argument == "--" {
            options = false;
            continue;
        }
        if options && argument.starts_with('-') && argument.len() > 1 {
            return Err(UsageError);
        }
        files.push(argument);
    }
    Ok(Options { files })
}

/// One pager command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Advance one page.
    PageDown,
    /// Move back one page.
    PageUp,
    /// Advance one line.
    Down,
    /// Move back one line.
    Up,
    /// Go to the beginning.
    Home,
    /// Go to the end.
    End,
    /// Search forward for a pattern.
    Search(String),
    /// Repeat the last search.
    Next,
    /// Quit.
    Quit,
}

/// Output/input seam for a pager session.
pub trait Pager {
    /// Terminal height in rows.
    fn rows(&self) -> usize;
    /// True when output is a terminal.
    fn is_tty(&self) -> bool;
    /// Write raw output.
    fn write(&mut self, text: &str);
    /// Read one command.
    fn read_command(&mut self) -> Option<Command>;
}

/// View state for one document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    lines: Vec<String>,
    top: usize,
    last_search: Option<String>,
}

impl View {
    /// Build a view from text.
    #[must_use]
    pub fn new(text: &str) -> Self {
        let mut lines: Vec<String> = text.split_inclusive('\n').map(String::from).collect();
        if lines.is_empty() {
            lines.push(String::new());
        }
        Self {
            lines,
            top: 0,
            last_search: None,
        }
    }

    /// Number of lines.
    #[must_use]
    pub fn len(&self) -> usize {
        self.lines.len()
    }

    /// True when empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Current first visible line.
    #[must_use]
    pub fn top(&self) -> usize {
        self.top
    }

    /// Apply one command; returns false when the session should end.
    pub fn apply(&mut self, command: Command, rows: usize) -> bool {
        let page = rows.saturating_sub(1).max(1);
        match command {
            Command::PageDown => {
                self.top = self
                    .top
                    .saturating_add(page)
                    .min(self.lines.len().saturating_sub(1));
            }
            Command::PageUp => self.top = self.top.saturating_sub(page),
            Command::Down => {
                self.top = self
                    .top
                    .saturating_add(1)
                    .min(self.lines.len().saturating_sub(1));
            }
            Command::Up => self.top = self.top.saturating_sub(1),
            Command::Home => self.top = 0,
            Command::End => self.top = self.lines.len().saturating_sub(page),
            Command::Quit => return false,
            Command::Search(pattern) => {
                self.search(&pattern);
                self.last_search = Some(pattern);
            }
            Command::Next => {
                if let Some(pattern) = self.last_search.clone() {
                    self.search(&pattern);
                }
            }
        }
        true
    }

    fn search(&mut self, pattern: &str) {
        if pattern.is_empty() {
            return;
        }
        let start = self.top.saturating_add(1).min(self.lines.len());
        for (index, line) in self.lines.iter().enumerate().skip(start) {
            if contains(line, pattern) {
                self.top = index;
                return;
            }
        }
        for (index, line) in self.lines.iter().enumerate().take(start) {
            if contains(line, pattern) {
                self.top = index;
                return;
            }
        }
    }

    /// Render the current screen with an optional status line.
    #[must_use]
    pub fn screen(&self, rows: usize) -> String {
        let page = rows.saturating_sub(1).max(1);
        let mut out = String::from("\x1b[2J\x1b[H");
        for line in self.lines.iter().skip(self.top).take(page) {
            out.push_str(line);
            if !line.ends_with('\n') {
                out.push('\n');
            }
        }
        out
    }
}

fn contains(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let hay = haystack.as_bytes();
    let needle = needle.as_bytes();
    hay.windows(needle.len()).any(|window| window == needle)
}

/// Run a complete pager session over `text`.
pub fn run(text: &str, pager: &mut dyn Pager) {
    if !pager.is_tty() {
        pager.write(text);
        return;
    }
    let mut view = View::new(text);
    loop {
        let rows = pager.rows().max(4);
        pager.write(&view.screen(rows));
        let prompt = alloc::format!("-- less {} --", view.top().saturating_add(1));
        pager.write(&prompt);
        let Some(command) = pager.read_command() else {
            break;
        };
        if !view.apply(command, rows) {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_allows_files_and_stdin() {
        assert_eq!(parse_args(Vec::<String>::new()).unwrap().files.len(), 0);
        assert_eq!(
            parse_args([String::from("/tmp/a")]).unwrap().files,
            vec![String::from("/tmp/a")]
        );
        assert!(parse_args([String::from("-x")]).is_err());
    }

    #[test]
    fn navigation_is_bounded() {
        let mut view = View::new("1\n2\n3\n4\n5\n");
        assert!(view.apply(Command::PageDown, 3));
        assert_eq!(view.top(), 2);
        assert!(view.apply(Command::End, 3));
        assert_eq!(view.top(), 3);
        assert!(view.apply(Command::Home, 3));
        assert_eq!(view.top(), 0);
        assert!(!view.apply(Command::Quit, 3));
    }

    #[test]
    fn search_wraps_and_repeats() {
        let mut view = View::new("alpha\nbeta\ngamma\nbeta\n");
        view.apply(Command::Search(String::from("beta")), 4);
        assert_eq!(view.top(), 1);
        view.apply(Command::Next, 4);
        assert_eq!(view.top(), 3);
        view.apply(Command::Next, 4);
        assert_eq!(view.top(), 1);
    }
}
