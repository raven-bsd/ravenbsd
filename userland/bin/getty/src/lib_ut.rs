// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the getty retry and shell-handoff policy.

use std::collections::VecDeque;

use super::*;

#[test]
fn recovery_manifest_alone_selects_the_fixed_root_rescue_shell() {
    let passwd = "root:x:0:0:root:/root:/usr/bin/untrusted\nraven:x:1000:1000:raven:/home/raven:/usr/bin/rsh\n";
    let normal = session_accounts(passwd, false);
    assert_eq!(normal[0].shell, "/usr/bin/brush");
    let recovery = session_accounts(passwd, true);
    assert_eq!(recovery[0].shell, "/usr/bin/rsh");
    assert_eq!(normal[1], recovery[1]);
}

#[test]
fn session_prompt_output_reaches_the_observed_controlling_terminal() {
    assert_eq!(
        session_terminal_fds(),
        &[0, 1, 2],
        "stdin-only PTY wiring leaves the prompt observer blind to stdout/stderr"
    );
}

struct MockSession {
    lines: VecDeque<Result<LineRead, SessionError>>,
    logins: VecDeque<Result<i32, SessionError>>,
    shell_status: Result<i32, SessionError>,
    console: Vec<u8>,
    login_users: Vec<String>,
    entered: Vec<Account>,
    enter_result: Result<(), SessionError>,
    shell: Option<(String, Vec<String>, Vec<String>)>,
    shell_cwd: Option<String>,
    accounts: Vec<(String, Account)>,
}

impl MockSession {
    fn new(
        lines: &[&str],
        logins: &[Result<i32, SessionError>],
        shell_status: Result<i32, SessionError>,
    ) -> Self {
        Self {
            lines: lines
                .iter()
                .map(|line| Ok(LineRead::Line(String::from(*line))))
                .collect(),
            logins: logins.iter().copied().collect(),
            shell_status,
            console: Vec::new(),
            login_users: Vec::new(),
            entered: Vec::new(),
            enter_result: Ok(()),
            shell: None,
            shell_cwd: None,
            accounts: vec![(
                String::from("root"),
                Account {
                    uid: 0,
                    gid: 0,
                    home: String::from("/root"),
                    shell: String::from("/usr/bin/brush"),
                },
            )],
        }
    }

    fn with_account(mut self, name: &str, uid: u32, gid: u32, home: &str, shell: &str) -> Self {
        self.accounts.push((
            String::from(name),
            Account {
                uid,
                gid,
                home: String::from(home),
                shell: String::from(shell),
            },
        ));
        self
    }

    fn with_enter_result(mut self, result: Result<(), SessionError>) -> Self {
        self.enter_result = result;
        self
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.console).into_owned()
    }
}

impl Session for MockSession {
    fn write(&mut self, bytes: &[u8]) -> Result<(), SessionError> {
        self.console.extend_from_slice(bytes);
        Ok(())
    }

    fn read_line(&mut self) -> Result<LineRead, SessionError> {
        self.lines.pop_front().unwrap_or(Err(SessionError))
    }

    fn run_login(&mut self, username: &str) -> Result<i32, SessionError> {
        self.login_users.push(String::from(username));
        self.logins.pop_front().unwrap_or(Ok(0))
    }

    fn enter_session(&mut self, account: &Account) -> Result<(), SessionError> {
        self.entered.push(account.clone());
        self.enter_result
    }

    fn run_shell(
        &mut self,
        shell: &str,
        args: &[&str],
        env: &[&str],
        home: &str,
    ) -> Result<i32, SessionError> {
        self.shell = Some((
            String::from(shell),
            args.iter().map(|arg| String::from(*arg)).collect(),
            env.iter().map(|value| String::from(*value)).collect(),
        ));
        self.shell_cwd = Some(String::from(home));
        self.shell_status
    }

    fn account(&mut self, username: &str) -> Option<Account> {
        self.accounts
            .iter()
            .find(|(name, _)| name == username)
            .map(|(_, account)| account.clone())
    }
}

fn profile() -> Profile {
    Profile {
        path: String::from("/usr/bin"),
        home: String::from("/root"),
        term: String::from("vt100"),
        user: String::from("root"),
        shell: String::from("/usr/bin/brush"),
    }
}

#[test]
fn a_wrong_password_re_prompts_and_only_a_success_starts_the_shell() {
    let mut session = MockSession::new(&["root", "root"], &[Ok(1), Ok(0)], Ok(0));
    let status = run_session(&mut session, &profile(), "/usr/bin/brush", None);

    assert_eq!(status, 0);
    assert_eq!(session.login_users, ["root", "root"]);
    assert_eq!(session.text().matches("login: ").count(), 2);
    let (shell, args, env) = session.shell.expect("shell started");
    assert_eq!(shell, "/usr/bin/brush");
    assert_eq!(args, ["brush", "-i", "-l"]);
    assert!(env.contains(&String::from("PATH=/usr/bin")));
    assert!(env.contains(&String::from("HOME=/root")));
    assert!(env.contains(&String::from("TERM=vt100")));
    assert!(env.contains(&String::from("USER=root")));
    assert!(env.contains(&String::from("LOGNAME=root")));
    assert!(env.contains(&String::from("SHELL=/usr/bin/brush")));
    assert!(env.contains(&String::from("PWD=/root")));
    assert_eq!(session.shell_cwd.as_deref(), Some("/root"));
    assert!(
        !env.iter().any(|value| value.starts_with("RAVEN_PROMPT=")),
        "the interactive session must not force plain mode"
    );
    assert_eq!(
        session.entered,
        vec![Account {
            uid: 0,
            gid: 0,
            home: String::from("/root"),
            shell: String::from("/usr/bin/brush"),
        }]
    );
}

#[test]
fn a_cancelled_username_re_prompts_without_login_incorrect() {
    let mut session = MockSession::new(&["root"], &[Ok(0)], Ok(0));
    session.lines.push_front(Ok(LineRead::Cancelled));
    let status = run_session(&mut session, &profile(), "/usr/bin/brush", None);

    assert_eq!(status, 0);
    assert_eq!(session.login_users, ["root"]);
    assert!(!session.text().contains("Login incorrect"));
    assert_eq!(session.text().matches("login: ").count(), 2);
    assert!(session.shell.is_some());
}

#[test]
fn an_invalid_user_name_is_answered_without_spawning_login() {
    let mut session = MockSession::new(&["root/", "root"], &[Ok(0)], Ok(0));
    let status = run_session(&mut session, &profile(), "/usr/bin/brush", None);

    assert_eq!(status, 0);
    assert_eq!(session.login_users, ["root"]);
    assert!(session.text().contains("Login incorrect"));
    assert_eq!(session.text().matches("login: ").count(), 2);
    assert!(session.shell.is_some());
}

#[test]
fn a_failed_login_spawn_retries_instead_of_exiting() {
    let mut session = MockSession::new(&["root", "root"], &[Err(SessionError), Ok(0)], Ok(0));
    let status = run_session(&mut session, &profile(), "/usr/bin/brush", None);

    assert_eq!(status, 0);
    assert_eq!(session.login_users, ["root", "root"]);
    assert!(session.text().contains("unable to start login"));
    assert_eq!(session.text().matches("unable to start login").count(), 1);
    assert!(session.shell.is_some());
}

#[test]
fn the_loop_does_not_start_a_shell_before_login_succeeds() {
    let mut session =
        MockSession::new(&["root", "root", "root", ""], &[Ok(1), Ok(1), Ok(1)], Ok(0));
    let status = run_session(&mut session, &profile(), "/usr/bin/brush", None);

    assert_eq!(status, 1);
    assert_eq!(session.login_users, ["root", "root", "root"]);
    assert!(session.shell.is_none());
    // Three rejected names, the empty line, then the prompt that sees end of input.
    assert_eq!(session.text().matches("login: ").count(), 5);
}

#[test]
fn autologin_skips_the_prompt_and_runs_the_account_shell() {
    let mut session = MockSession::new(&[], &[], Ok(0)).with_account(
        "musicbox",
        2000,
        2000,
        "/home/musicbox",
        "/usr/libexec/tui-demo",
    );
    let status = run_session(&mut session, &profile(), "/usr/bin/brush", Some("musicbox"));

    assert_eq!(status, 0);
    assert!(session.login_users.is_empty());
    assert_eq!(session.text().matches("login: ").count(), 0);
    assert_eq!(
        session.entered,
        vec![Account {
            uid: 2000,
            gid: 2000,
            home: String::from("/home/musicbox"),
            shell: String::from("/usr/libexec/tui-demo"),
        }]
    );
    let (shell, args, env) = session.shell.expect("shell started");
    assert_eq!(shell, "/usr/libexec/tui-demo");
    assert!(args.is_empty());
    assert!(env.contains(&String::from("HOME=/home/musicbox")));
    assert!(env.contains(&String::from("USER=musicbox")));
    assert!(env.contains(&String::from("LOGNAME=musicbox")));
    assert!(env.contains(&String::from("SHELL=/usr/libexec/tui-demo")));
    assert!(env.contains(&String::from("PWD=/home/musicbox")));
    assert_eq!(session.shell_cwd.as_deref(), Some("/home/musicbox"));
}

#[test]
fn an_authenticated_regular_account_uses_its_passwd_shell() {
    let mut session = MockSession::new(&["alice"], &[Ok(0)], Ok(0)).with_account(
        "alice",
        1001,
        1001,
        "/home/alice",
        "/usr/libexec/tui-demo",
    );
    let status = run_session(&mut session, &profile(), "/usr/bin/brush", None);

    assert_eq!(status, 0);
    assert_eq!(session.login_users, ["alice"]);
    assert_eq!(
        session.entered,
        vec![Account {
            uid: 1001,
            gid: 1001,
            home: String::from("/home/alice"),
            shell: String::from("/usr/libexec/tui-demo"),
        }]
    );
    let (shell, _, env) = session.shell.expect("shell started");
    assert_eq!(shell, "/usr/libexec/tui-demo");
    assert!(env.contains(&String::from("HOME=/home/alice")));
    assert!(env.contains(&String::from("USER=alice")));
    assert!(env.contains(&String::from("SHELL=/usr/libexec/tui-demo")));
    assert!(env.contains(&String::from("PWD=/home/alice")));
    assert_eq!(session.shell_cwd.as_deref(), Some("/home/alice"));
}

#[test]
fn a_failed_credential_switch_never_starts_the_shell() {
    let mut session = MockSession::new(&["alice"], &[Ok(0)], Ok(0))
        .with_account("alice", 1000, 1000, "/home/alice", "/usr/bin/brush")
        .with_enter_result(Err(SessionError));
    let status = run_session(&mut session, &profile(), "/usr/bin/brush", None);

    assert_eq!(status, 1);
    assert!(session.shell.is_none());
    assert!(session.text().contains("unable to start the session shell"));
}

#[test]
fn colored_prompt_markers_are_observed_after_theme_rendering() {
    assert!(prompt_drawn(b"\x1b[38;5;183mraven# \x1b[0m"));
    assert!(prompt_drawn(b"\x1b[38;5;183mraven$ \x1b[0m"));
    assert!(!prompt_drawn(b"\x1b[38;5;183mraven \x1b[0m"));
}

#[test]
fn an_unknown_autologin_account_falls_back_to_the_prompt() {
    let mut session = MockSession::new(&["root"], &[Ok(0)], Ok(0));
    let status = run_session(&mut session, &profile(), "/usr/bin/brush", Some("missing"));

    assert_eq!(status, 0);
    assert_eq!(session.login_users, ["root"]);
    assert_eq!(session.text().matches("login: ").count(), 1);
    let (shell, _, _) = session.shell.expect("shell started");
    assert_eq!(shell, "/usr/bin/brush");
}

#[test]
fn getty_does_not_repeat_the_init_boot_banner() {
    assert_eq!(BANNER, "", "init owns the styled boot screen");
}

#[test]
fn a_non_brush_shell_keeps_an_empty_argument_vector() {
    assert!(shell_args("/usr/bin/rsh").is_empty());
    assert_eq!(shell_args("/usr/bin/brush"), ["brush", "-i", "-l"]);
    assert_eq!(shell_args("brush"), ["brush", "-i", "-l"]);
}

#[test]
fn the_shell_status_and_a_spawn_failure_are_returned() {
    let mut session = MockSession::new(&["root"], &[Ok(0)], Ok(7));
    assert_eq!(
        run_session(&mut session, &profile(), "/usr/bin/brush", None),
        7
    );

    let mut session = MockSession::new(&["root"], &[Ok(0)], Err(SessionError));
    assert_eq!(
        run_session(&mut session, &profile(), "/usr/bin/brush", None),
        1
    );
    assert!(session.text().contains("unable to start the session shell"));
}
