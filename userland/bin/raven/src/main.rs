// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The thin `raven` host binary. All command logic lives in `raven-cli`.
//!
//! K74 is a host-only prototype. The target entry point is a compile-time stub that reports the
//! missing target wiring and exits 1; K78 replaces it together with the profile/initfs wiring.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]
// `target_os = "ravenbsd"` is only listed by the ravenbsd toolchain; host builds see it as unknown.
#![allow(unexpected_cfgs)]

#[cfg(any(test, target_os = "ravenbsd"))]
mod admin;

#[cfg(not(target_os = "none"))]
mod tui;

#[cfg(not(target_os = "none"))]
fn main() {
    use std::io::IsTerminal;

    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    // The login console is the interactive stream on the target; the scheme-backed console can
    // report `isatty(0) == false` even though the interactive login profile is active, so the
    // profile marker is the fallback. `brush -c` does not load the profile, which keeps scripts
    // on the non-TTY usage path.
    let is_tty = std::io::stdin().is_terminal()
        || std::io::stdout().is_terminal()
        || (cfg!(target_os = "ravenbsd") && std::env::var_os("RAVEN_PROFILE").is_some())
        || std::env::var_os("RAVEN_TUI").is_some();
    #[cfg(target_os = "ravenbsd")]
    let mirror = mirror_enabled();
    if let Some(request) = tui::request(&args, is_tty) {
        #[cfg(target_os = "ravenbsd")]
        {
            let mut output = ConsoleMirror::new(std::io::stdout(), mirror);
            std::process::exit(tui::run(&mut output, &request));
        }
        #[cfg(not(target_os = "ravenbsd"))]
        {
            let mut output = std::io::stdout();
            std::process::exit(tui::run(&mut output, &request));
        }
    }

    #[cfg(target_os = "ravenbsd")]
    {
        let mut stdout = ConsoleMirror::new(std::io::stdout(), mirror);
        let mut stderr = ConsoleMirror::new(std::io::stderr(), mirror);
        if let Some(code) = admin::dispatch(&args, &mut stdout, &mut stderr) {
            std::process::exit(code);
        }
        let mut io = raven_cli::Io {
            stdout: &mut stdout,
            stderr: &mut stderr,
            is_tty,
            no_color: true,
        };
        let exit = raven_cli::run(args, &mut io);
        std::process::exit(exit.code());
    }

    #[cfg(not(target_os = "ravenbsd"))]
    {
        let mut stdout = std::io::stdout();
        let mut stderr = std::io::stderr();
        let mut io = raven_cli::Io {
            stdout: &mut stdout,
            stderr: &mut stderr,
            is_tty,
            no_color: std::env::var_os("NO_COLOR").is_some(),
        };
        let exit = raven_cli::run(args, &mut io);
        std::process::exit(exit.code());
    }
}

/// Opt-in mirror of a standard stream to the kernel debug console for boot debugging.
#[cfg(target_os = "ravenbsd")]
fn mirror_enabled() -> bool {
    std::env::var_os("RAVEN_CONSOLE_MIRROR").is_some_and(|value| value == "1")
}

/// A standard stream that remains the real output and optionally mirrors bytes to the console.
#[cfg(target_os = "ravenbsd")]
struct ConsoleMirror<W> {
    inner: W,
    mirror: bool,
}

#[cfg(target_os = "ravenbsd")]
impl<W> ConsoleMirror<W> {
    fn new(inner: W, mirror: bool) -> Self {
        Self { inner, mirror }
    }
}

#[cfg(target_os = "ravenbsd")]
impl<W: std::io::Write> std::io::Write for ConsoleMirror<W> {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        let written = self.inner.write(buffer)?;
        if self.mirror && written != 0 {
            let _ = raven_libc_sys::sys::debug_write(&buffer[..written]);
        }
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(target_os = "none")]
mod target {
    use raven_rt::entry;

    entry!(main);

    fn main(_args: raven_rt::Args) -> i32 {
        raven_rt::eprintln!("raven: target wiring arrives in K78");
        1
    }
}
