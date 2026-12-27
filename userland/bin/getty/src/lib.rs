// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host-testable getty session policy: one banner, a retried login prompt and the shell handoff.
//!
//! The target binary owns the console handle and the `spawn` path; this module owns the loop that
//! decides what to print and when to start the session shell. A failed `login` never ends the
//! session: getty prints `Login incorrect` (or a clear spawn error) and prompts again.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        clippy::arithmetic_side_effects
    )
)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use login::{Profile, normalize_username};

/// Root's shell is fixed by the service policy, never a mutable passwd field.
/// Only the local recovery manifest requests the archive's diagnostic shell.
#[must_use]
pub fn session_accounts(passwd: &str, recovery: bool) -> Vec<login::PasswdEntry> {
    let mut accounts = login::parse_passwd(passwd);
    for entry in &mut accounts {
        if entry.name == login::ROOT_USER {
            entry.shell = String::from(if recovery {
                "/usr/bin/rsh"
            } else {
                login::DEFAULT_SHELL
            });
        }
    }
    accounts
}

/// Printed once before the first prompt.
///
/// The boot orchestrator now prints the styled title, rules, timed table and `Welcome` line;
/// getty only owns the `login: ` prompt, so its own banner is empty.
pub const BANNER: &str = "";
/// The username prompt; printed again after every failed attempt.
pub const PROMPT: &[u8] = b"login: ";
/// A rejected user name that getty answers without spawning `login`.
pub const INCORRECT: &[u8] = b"Login incorrect\n";
/// `login` could not be started; the prompt is retried instead of ending the session.
pub const LOGIN_ERROR: &[u8] = b"login: unable to start login\n";
/// The session shell could not be started.
pub const SHELL_ERROR: &[u8] = b"login: unable to start the session shell\n";
/// Final prompt markers emitted by the interactive brush prompt.
pub const SESSION_PROMPT_ROOT: &[u8] = b"raven# ";
/// Non-root prompt marker.
pub const SESSION_PROMPT_USER: &[u8] = b"raven$ ";

/// Runtime marker for the console-session milestone.
///
/// `getty` creates it once the authenticated session shell has drawn its prompt. `svcd` starts
/// the optional services after it appears instead of after a fixed delay, so the shell startup
/// cannot race their root reads on a single vCPU. This is the Raven form of the NetBSD rc.d
/// `LOGIN` pseudo-service: services that run after the console is up are background work. The
/// init constant must match this path.
pub const CONSOLE_READY_PATH: &str = "/tmp/console-session-ready";

/// Standard descriptors attached to the authenticated session's controlling PTY.
///
/// NetBSD/FreeBSD `login_tty` duplicates the terminal onto all three standard
/// descriptors. The output relay must see the shell's stdout/stderr prompt in
/// order to publish the real console-session milestone.
pub fn session_terminal_fds() -> &'static [i32] {
    &[0, 1, 2]
}

/// Whether the output tail contains a session prompt marker.
#[must_use]
pub fn prompt_drawn(tail: &[u8]) -> bool {
    [SESSION_PROMPT_ROOT, SESSION_PROMPT_USER]
        .iter()
        .any(|marker| tail.windows(marker.len()).any(|window| window == *marker))
}

/// A console or spawn operation failed; getty only needs success/failure, not a reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionError;

impl core::fmt::Display for SessionError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("session operation failed")
    }
}

/// One account's console session fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    /// Numeric user id.
    pub uid: u32,
    /// Numeric primary group id.
    pub gid: u32,
    /// Home directory.
    pub home: String,
    /// Login shell.
    pub shell: String,
}

/// Result of reading one username line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LineRead {
    /// A complete canonical line without its terminator.
    Line(String),
    /// `Ctrl-C` discarded the pending input; the caller re-prompts without an error message.
    Cancelled,
}

/// Console and spawn operations the loop needs.
pub trait Session {
    /// Prepare the console for a fresh `login:` prompt.
    ///
    /// The real session restores sane canonical/echo termios and drops any latched interrupt or
    /// unread bytes from the previous login attempt. The default is a no-op for test sessions.
    fn prepare_prompt(&mut self) -> Result<(), SessionError> {
        Ok(())
    }
    /// Write bytes to the console.
    fn write(&mut self, bytes: &[u8]) -> Result<(), SessionError>;
    /// Read one canonical line without its terminator.
    fn read_line(&mut self) -> Result<LineRead, SessionError>;
    /// Run `/usr/bin/login` for `username` and return its exit status.
    fn run_login(&mut self, username: &str) -> Result<i32, SessionError>;
    /// Switch the session process to the authenticated account before spawning the shell.
    fn enter_session(&mut self, account: &Account) -> Result<(), SessionError>;
    /// Run the session shell with `args`, the profile `env`, and the account home as cwd.
    fn run_shell(
        &mut self,
        shell: &str,
        args: &[&str],
        env: &[&str],
        home: &str,
    ) -> Result<i32, SessionError>;
    /// The session fields for an authenticated account.
    fn account(&mut self, username: &str) -> Option<Account>;
}

/// The environment handed to the session shell.
///
/// `LOGNAME` is part of the login contract; the flat `/etc/profile` parser does not carry it, so
/// getty derives it from the account that authenticated.
#[must_use]
pub fn profile_env(profile: &Profile, user: &str, home: &str, shell: &str) -> Vec<String> {
    let mut env = Vec::with_capacity(7);
    env.push(format!("PATH={}", profile.path));
    env.push(format!("HOME={home}"));
    env.push(format!("TERM={}", profile.term));
    env.push(format!("USER={user}"));
    env.push(format!("LOGNAME={user}"));
    env.push(format!("SHELL={shell}"));
    env.push(format!("PWD={home}"));
    env
}

/// The session shell argument vector.
///
/// Brush is forced interactive and treated as a login shell so it loads `/etc/profile`; other
/// shells keep their default argv.
#[must_use]
pub fn shell_args(shell: &str) -> &'static [&'static str] {
    if shell.rsplit('/').next() == Some("brush") {
        &["brush", "-i", "-l"]
    } else {
        &[]
    }
}

/// Run the banner, the retried login attempt and the session shell.
///
/// An enabled console autologin starts its account's shell immediately, without a password. A
/// bad user name, a rejected password or a failed `login` spawn loops back to the prompt. Only a
/// zero status from `login` reaches the shell; the shell's status is getty's exit status. The
/// passwd home/shell are used for a non-root account; `default_shell` covers a missing field.
pub fn run_session<S: Session + ?Sized>(
    session: &mut S,
    profile: &Profile,
    default_shell: &str,
    autologin: Option<&str>,
) -> i32 {
    if session.write(BANNER.as_bytes()).is_err() {
        return 1;
    }
    if let Some(user) = autologin
        && let Some(account) = session.account(user)
    {
        return run_user(session, profile, user, &account, default_shell);
    }
    let username = loop {
        if session.prepare_prompt().is_err() {
            return 1;
        }
        if session.write(PROMPT).is_err() {
            return 1;
        }
        let line = match session.read_line() {
            Ok(LineRead::Line(line)) => line,
            Ok(LineRead::Cancelled) => continue,
            Err(_) => return 1,
        };
        let Some(username) = normalize_username(&line) else {
            if session.write(INCORRECT).is_err() {
                return 1;
            }
            continue;
        };
        match session.run_login(username) {
            Ok(0) => break String::from(username),
            Ok(_) => continue,
            Err(_) => {
                if session.write(LOGIN_ERROR).is_err() {
                    return 1;
                }
                continue;
            }
        }
    };
    let account = session.account(&username).unwrap_or_else(|| Account {
        uid: 0,
        gid: 0,
        home: profile.home.clone(),
        shell: String::from(default_shell),
    });
    run_user(session, profile, &username, &account, default_shell)
}

fn run_user<S: Session + ?Sized>(
    session: &mut S,
    profile: &Profile,
    user: &str,
    account: &Account,
    default_shell: &str,
) -> i32 {
    let shell = if account.shell.is_empty() {
        default_shell
    } else {
        account.shell.as_str()
    };
    let home = if account.home.is_empty() {
        profile.home.as_str()
    } else {
        account.home.as_str()
    };
    if session.enter_session(account).is_err() {
        let _ = session.write(SHELL_ERROR);
        return 1;
    }
    let env = profile_env(profile, user, home, shell);
    let env: Vec<&str> = env.iter().map(String::as_str).collect();
    match session.run_shell(shell, shell_args(shell), &env, home) {
        Ok(status) => status,
        Err(_) => {
            let _ = session.write(SHELL_ERROR);
            1
        }
    }
}

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;
