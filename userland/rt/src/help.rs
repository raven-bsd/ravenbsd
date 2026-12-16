// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! First-party extended `--help` interception for static RavenBSD commands.
//!
//! The catalog contains only commands built from RavenBSD first-party sources. An unknown
//! invocation (including every third-party uutils/OpenSSH/doas/brush command) returns `None`
//! and leaves the program's own parser untouched.

use alloc_crate::vec::Vec;

use raven_help::{Depth, color_enabled, color_policy, invocation, palette_from_env, render};

use crate::Args;

/// Return the exit code when `args` requests extended `--help` for a catalogued first-party
/// command, otherwise `None`.
pub fn maybe_help(args: Args) -> Option<i32> {
    let argv: Vec<&str> = args.iter().skip(1).collect();
    let raw_name = args.get(0)?;
    let name = raw_name.rsplit('/').next().unwrap_or(raw_name);
    let spec = invocation(name, &argv)?;
    let policy = color_policy(&argv);
    let no_color = args.env_get("NO_COLOR").is_some();
    let term = args.env_get("TERM");
    let term_dumb = term == Some("dumb");
    let enabled = color_enabled(policy, crate::stdio::is_tty(1), no_color, term_dumb);
    let palette = palette_from_env(args.env_get("RAVEN_PALETTE"));
    let depth = Depth::detect(args.env_get("COLORTERM"), term);
    let output = render(&spec, &palette, depth, enabled);
    match crate::stdio::write_stdout(output.as_bytes()) {
        Ok(()) => Some(0),
        Err(_) => Some(1),
    }
}
