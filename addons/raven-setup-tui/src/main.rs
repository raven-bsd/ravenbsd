// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::io::{IsTerminal, Write};
use std::process::ExitCode;
mod bluetooth;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use raven_setup::auth::{Caller, Grant, Permission};
use raven_setup::control::{ControlConfig, ControlPlane, SystemClock};
use raven_setup_tui::app::App;
use raven_setup_tui::cli;
use raven_setup_tui::demo;
use raven_setup_tui::dispatch::{self, Command};
use raven_setup_tui::render;
use raven_setup_tui::runtime;
use raven_setup_tui::theme::DashboardTheme;
use raven_setup_tui::view::ClientCapabilities;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match dispatch::parse(args) {
        Ok(Command::Bluetooth(args)) => match bluetooth::run(&args) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("raven bluetooth: {error}");
                ExitCode::FAILURE
            }
        },
        Ok(Command::Help) => {
            print!("{}", dispatch::usage());
            ExitCode::SUCCESS
        }
        Ok(Command::Setup(args)) => match run_setup(args) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("raven setup: {error}");
                ExitCode::from(2)
            }
        },
        Ok(Command::Service(args)) => match run_service(args) {
            Ok(code) => ExitCode::from(code),
            Err(error) => {
                eprintln!("raven service: {error}");
                ExitCode::from(5)
            }
        },
        Err(error) => {
            eprintln!("raven: {error}\n\n{}", dispatch::usage());
            ExitCode::from(2)
        }
    }
}

fn principal() -> String {
    std::env::var("USER")
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(|| {
            std::env::var("LOGNAME")
                .ok()
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_else(|| "root".to_owned())
}

fn run_service(args: Vec<String>) -> Result<u8, String> {
    let mut config = ControlConfig::new("/var/db/raven/setup/journal");
    config.modules_dir = Some(std::path::PathBuf::from("/usr/libexec/raven/modules"));
    let mut plane =
        ControlPlane::new(config).map_err(|error| format!("open control plane: {error}"))?;
    let principal = principal();
    plane
        .policy_mut()
        .grant(principal.clone(), Grant::class("*", Permission::ALL));
    let caller = Caller::new(principal);
    let mut command = Vec::with_capacity(args.len() + 1);
    command.push("service".to_owned());
    command.extend(args);
    let output = raven_setup::cli::run(&mut plane, &caller, &command);
    if !output.stdout.is_empty() {
        print!("{}", output.stdout);
    }
    if !output.stderr.is_empty() {
        eprint!("{}", output.stderr);
    }
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    Ok(output.exit)
}

fn run_setup(args: Vec<String>) -> Result<(), String> {
    let options = cli::parse(args).map_err(|error| format!("{error}\n\n{}", cli::usage()))?;
    if options.help {
        print!("{}", cli::usage());
        return Ok(());
    }
    let term = std::env::var("TERM").unwrap_or_default();
    let no_color = std::env::var_os("NO_COLOR").is_some();
    let color_enabled = DashboardTheme::enabled(
        options.color,
        std::io::stdout().is_terminal(),
        no_color,
        term == "dumb",
    );
    let theme = DashboardTheme::load_with_system(color_enabled, &options.theme_path);
    let ascii = options.ascii || term == "dumb";

    let mut config = ControlConfig::new(&options.journal_dir);
    config.theme_path = options.theme_path.clone();
    config.modules_dir = Some(
        options
            .modules_dir
            .clone()
            .unwrap_or_else(|| std::path::PathBuf::from("/usr/libexec/raven/modules")),
    );
    let mut plane = if options.demo {
        let mut plane = ControlPlane::open_unrecovered(config, Box::new(SystemClock))
            .map_err(|error| format!("open control plane: {error}"))?;
        demo::install_demo_modules(&mut plane);
        plane
            .recover()
            .map_err(|error| format!("recover control plane: {error}"))?;
        plane
    } else {
        ControlPlane::new(config).map_err(|error| format!("open control plane: {error}"))?
    };
    let principal = principal();
    plane
        .policy_mut()
        .grant(principal.clone(), Grant::class("*", Permission::ALL));
    let caller = Caller::new(principal);
    let mut app = App::new(plane, caller, ClientCapabilities::tui(), theme)
        .with_ascii(ascii)
        .with_theme_reload(options.theme_path.clone(), color_enabled);
    if let Some((class, page)) = &options.page {
        app.open_page(class, page).map_err(|error| {
            format!(
                "cannot open {class}/{page}: {}: {}",
                error.code, error.message
            )
        })?;
    }
    if let Some((width, height)) = options.snapshot {
        let width = width.max(20);
        let height = height.max(8);
        let buf = render::render_buffer(&mut app, width, height);
        if color_enabled {
            print!(
                "{}",
                ratatui_glamour::ansi::render_buffer(&buf, Rect::new(0, 0, width, height))
            );
        } else {
            print_plain(&buf, width, height);
        }
        return Ok(());
    }
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err("interactive mode requires a terminal (use ssh -t or --snapshot)".to_owned());
    }
    runtime::run(app).map_err(|error| format!("terminal error: {error}"))
}

fn print_plain(buf: &Buffer, width: u16, height: u16) {
    let mut out = String::new();
    for y in 0..height {
        let mut line = String::new();
        let mut x = 0;
        while x < width {
            let symbol = buf.cell((x, y)).map(|cell| cell.symbol()).unwrap_or(" ");
            let cell_width = unicode_width::UnicodeWidthStr::width(symbol).max(1) as u16;
            line.push_str(if symbol.is_empty() { " " } else { symbol });
            x = x.saturating_add(cell_width);
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    print!("{out}");
    let _ = std::io::stdout().flush();
}
