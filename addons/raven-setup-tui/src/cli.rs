// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Command-line options for the generic setup TUI.

use std::path::PathBuf;

use crate::theme::ColorMode;

/// Parsed command-line options.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    pub demo: bool,
    pub color: ColorMode,
    pub ascii: bool,
    pub journal_dir: PathBuf,
    pub theme_path: PathBuf,
    pub modules_dir: Option<PathBuf>,
    pub snapshot: Option<(u16, u16)>,
    pub page: Option<(String, String)>,
    pub help: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            demo: false,
            color: ColorMode::Auto,
            ascii: false,
            journal_dir: PathBuf::from("/var/db/raven/setup/journal"),
            theme_path: PathBuf::from("/etc/raven/theme.toml"),
            modules_dir: None,
            snapshot: None,
            page: None,
            help: false,
        }
    }
}

/// Stable usage text.
pub fn usage() -> &'static str {
    "\
raven-setup-tui — generic terminal frontend for Raven Setup

usage: raven-setup-tui [OPTIONS]

options:
  --demo                  register sample classes across the navigation tree
  --journal-dir DIR       journal directory (default /var/db/raven/setup/journal)
  --theme PATH            theme file managed by the appearance module
  --modules-dir DIR       installed module manifest directory
  --color MODE            auto | always | never
  --ascii                 use ASCII glyph fallbacks
  --unicode               force Unicode glyphs even with TERM=dumb
  --page CLASS/PAGE       open a class page at startup
  --snapshot [WxH]        render one frame and exit (default 100x30)
  -h, --help              show this help

keys:
  navigation: ↑↓ navigate (j/k) · Enter open · / search · a / Ctrl+A review & apply all ·
              t transactions · o operations · ? help · r refresh · q quit
  page:       Tab move focus · Enter commit/activate · type to edit ·
              Ctrl+P / p preview plan · Ctrl+A / a review & apply all ·
              Ctrl+F / f capabilities · Esc back (dirty page stays remembered)
  overlays:   Enter/a apply previewed plan · Ctrl+A / a apply all changes ·
              Esc cancel · c confirm · r rollback · x cancel operation ·
              Ctrl+S submit schema form
"
}

/// Parse arguments (without argv[0]).
pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Options, String> {
    let args: Vec<String> = args.into_iter().collect();
    let mut options = Options::default();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let next = |index: &mut usize, flag: &str| -> Result<String, String> {
            *index += 1;
            args.get(*index)
                .cloned()
                .ok_or_else(|| format!("{flag} requires a value"))
        };
        match arg.as_str() {
            "-h" | "--help" => options.help = true,
            "--demo" => options.demo = true,
            "--ascii" => options.ascii = true,
            "--unicode" => options.ascii = false,
            "--color" => {
                let value = next(&mut index, "--color")?;
                options.color = ColorMode::parse(&value)
                    .ok_or_else(|| format!("unknown colour mode `{value}`"))?;
            }
            "--journal-dir" => {
                options.journal_dir = PathBuf::from(next(&mut index, "--journal-dir")?);
            }
            "--theme" => {
                options.theme_path = PathBuf::from(next(&mut index, "--theme")?);
            }
            "--modules-dir" => {
                options.modules_dir = Some(PathBuf::from(next(&mut index, "--modules-dir")?));
            }
            "--page" => {
                let value = next(&mut index, "--page")?;
                let (class, page) = value
                    .split_once('/')
                    .filter(|(class, page)| !class.is_empty() && !page.is_empty())
                    .ok_or_else(|| format!("--page expects CLASS/PAGE, got `{value}`"))?;
                options.page = Some((class.to_owned(), page.to_owned()));
            }
            "--snapshot" => {
                let mut size = (100u16, 30u16);
                if let Some(value) = args.get(index + 1)
                    && !value.starts_with('-')
                    && let Some(parsed) = parse_size(value)?
                {
                    size = parsed;
                    index += 1;
                }
                options.snapshot = Some(size);
            }
            other if other.starts_with("--color=") => {
                let value = &other["--color=".len()..];
                options.color = ColorMode::parse(value)
                    .ok_or_else(|| format!("unknown colour mode `{value}`"))?;
            }
            other if other.starts_with("--snapshot=") => {
                let value = &other["--snapshot=".len()..];
                let size =
                    parse_size(value)?.ok_or_else(|| format!("invalid snapshot size `{value}`"))?;
                options.snapshot = Some(size);
            }
            other if other.starts_with("--journal-dir=") => {
                options.journal_dir = PathBuf::from(&other["--journal-dir=".len()..]);
            }
            other if other.starts_with("--theme=") => {
                options.theme_path = PathBuf::from(&other["--theme=".len()..]);
            }
            other if other.starts_with("--modules-dir=") => {
                options.modules_dir = Some(PathBuf::from(&other["--modules-dir=".len()..]));
            }
            other => return Err(format!("unknown argument `{other}`")),
        }
        index += 1;
    }
    Ok(options)
}

fn parse_size(value: &str) -> Result<Option<(u16, u16)>, String> {
    if !value.contains('x') && !value.contains('X') {
        return Ok(None);
    }
    let (width, height) = value
        .split_once(['x', 'X'])
        .ok_or_else(|| format!("invalid snapshot size `{value}`"))?;
    let width = width
        .parse::<u16>()
        .map_err(|_| format!("invalid snapshot size `{value}`"))?;
    let height = height
        .parse::<u16>()
        .map_err(|_| format!("invalid snapshot size `{value}`"))?;
    if width == 0 || height == 0 {
        return Err(format!("invalid snapshot size `{value}`"));
    }
    Ok(Some((width, height)))
}

#[cfg(test)]
#[path = "cli_ut.rs"]
mod tests;
