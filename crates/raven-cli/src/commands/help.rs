// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `raven help` and the `-h`/`--help` flags.

use std::ffi::OsString;

use raven_output::Exit;

use crate::Context;
use crate::commands::{Command, CommandMeta};

static HELP_META: CommandMeta = CommandMeta {
    name: "help",
    summary: "show this help or help for a command",
    usage: "raven help [<command>]",
    reserved: false,
};

pub(crate) static HELP_COMMAND: Help = Help;

/// The `help` command.
pub(crate) struct Help;

impl Command for Help {
    fn meta(&self) -> &'static CommandMeta {
        &HELP_META
    }

    fn run(&self, context: &mut Context<'_>, args: &[OsString]) -> Exit {
        match args {
            [] => show(context, None),
            [name] => {
                let name = name.to_string_lossy();
                show(context, Some(&name))
            }
            _ => context.usage("help accepts at most one command"),
        }
    }
}

/// Show general help or help for one command.
pub(crate) fn show(context: &mut Context<'_>, command: Option<&str>) -> Exit {
    let Some(command) = command else {
        let color = context.color;
        return context.write_stdout(&render_catalog("raven", color));
    };
    let Some(selected) = crate::command(command) else {
        let message = format!("unknown command `{command}`");
        return context.usage_context(&message, Some(("command", command)));
    };
    let key = format!("raven {}", selected.meta().name);
    let color = context.color;
    context.write_stdout(&render_catalog(&key, color))
}

fn render_catalog(key: &str, color: bool) -> String {
    if let Some(spec) = raven_help::lookup(key).or_else(|| raven_help::lookup("raven")) {
        let palette = raven_theme::Palette::current();
        let term = std::env::var("TERM").ok();
        let colorterm = std::env::var("COLORTERM").ok();
        let depth = raven_theme::Depth::detect(colorterm.as_deref(), term.as_deref());
        return raven_help::render(&spec, &palette, depth, color);
    }
    String::new()
}
