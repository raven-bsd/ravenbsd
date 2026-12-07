// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `login_cap` tests over a real temporary `/etc/login.conf`.
//!
//! The donor's allowed and denied host/time cases run against the record the
//! real parser fetches, so a hardcoded allow/default or a skipped class lookup
//! is observable.

#![allow(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::byte_char_slices,
    clippy::field_reassign_with_default,
    clippy::unreachable,
    clippy::todo,
    clippy::unimplemented
)]

use alloc::vec::Vec;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use raven_libc_abi::errno::{ENOENT, Errno};

use super::*;
use crate::seams::{READ_FILE_CAP, ReadFile};

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

const LOGIN_CONF_TEXT: &[u8] = b"default:\\\n\
\t:welcome=/etc/motd:ignorenologin:maxtime=10m:maxproc#42:\\\n\
\t:host.allow=*.example.com,192.0.2.*:\\\n\
\t:host.deny=bad.example.com:\\\n\
\t:times.allow=Wk0800-1700:\\\n\
\t:times.deny=Wk1200-1300:\n\
restricted:\\\n\
\t:host.deny=*.example.com:\n";

struct TempFiles {
    dir: PathBuf,
}

impl TempFiles {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "raven-login-cap-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("login.conf"), LOGIN_CONF_TEXT).unwrap();
        Self { dir }
    }

    fn path(&self) -> Vec<u8> {
        self.dir
            .join("login.conf")
            .to_string_lossy()
            .into_owned()
            .into_bytes()
    }
}

impl Drop for TempFiles {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl ReadFile for TempFiles {
    fn read_all(&mut self, path: &[u8], out: &mut Vec<u8>) -> Result<(), Errno> {
        out.clear();
        let text = std::str::from_utf8(path).map_err(|_| Errno(ENOENT as u16))?;
        let data = std::fs::read(text).map_err(|_| Errno(ENOENT as u16))?;
        if data.len() > READ_FILE_CAP {
            return Err(Errno(raven_libc_abi::errno::ERANGE as u16));
        }
        out.extend_from_slice(&data);
        Ok(())
    }
}

fn loaded(class: &[u8]) -> (LoginCap, TempFiles) {
    let mut files = TempFiles::new();
    let path = files.path();
    let cap = LoginCap::load(&mut files, &path, class).unwrap();
    (cap, files)
}

#[test]
fn loads_the_named_class_and_its_capabilities() {
    let (cap, _files) = loaded(b"default");
    assert_eq!(cap.class(), b"default");
    assert!(cap.cap_bool(b"ignorenologin"));
    assert!(!cap.cap_bool(b"nosuchcap"));
    assert_eq!(cap.cap_string(b"welcome").unwrap(), b"/etc/motd");
    assert_eq!(cap.cap_time(b"maxtime").unwrap(), 600);
    assert_eq!(cap.cap_number(b"maxproc").unwrap(), 42);
    assert_eq!(cap.cap_number(b"maxtime"), Err(CgetError::Syntax));
}

#[test]
fn missing_class_falls_back_to_default_and_missing_file_is_an_error() {
    let (cap, _files) = loaded(b"nosuchclass");
    assert_eq!(cap.class(), b"default");

    let mut files = TempFiles::new();
    let path = files.path();
    assert_eq!(
        LoginCap::load(&mut files, b"/no/such/login.conf", b"default"),
        Err(CgetError::Errno(Errno(ENOENT as u16)))
    );
    let _ = path;
}

#[test]
fn auth_hostok_follows_the_allow_and_deny_lists() {
    let (cap, _files) = loaded(b"default");
    assert!(cap.auth_hostok(b"host.example.com", b""));
    assert!(cap.auth_hostok(b"", b"192.0.2.10"));
    assert!(!cap.auth_hostok(b"evil.test", b"198.51.100.1"));
    assert!(!cap.auth_hostok(b"bad.example.com", b""));
    assert!(cap.auth_hostok(b"", b""));

    let (cap, _files) = loaded(b"restricted");
    assert!(!cap.auth_hostok(b"host.example.com", b""));
    assert!(cap.auth_hostok(b"other.test", b""));
    assert!(!cap.auth_hostok(b"HOST.EXAMPLE.COM", b""));
}

#[test]
fn auth_timeok_follows_the_allow_and_deny_periods() {
    let (cap, _files) = loaded(b"default");
    // Wednesday 09:00 local: inside Wk0800-1700.
    assert!(cap.auth_timeok_tm(3, 9, 0, 0));
    // Wednesday 12:30 local: inside the deny period.
    assert!(!cap.auth_timeok_tm(3, 12, 30, 0));
    // Sunday 09:00 local: the allow list exists and does not contain Sunday.
    assert!(!cap.auth_timeok_tm(0, 9, 0, 0));
    // Before the window.
    assert!(!cap.auth_timeok_tm(3, 7, 59, 0));
}

#[test]
fn auth_timeok_uses_the_local_broken_down_fields() {
    let (cap, _files) = loaded(b"default");
    // 2026-12-09 09:00 UTC is Wednesday 04:00 in EST. The donor reads localtime;
    // the same instant is allowed at 09:00 and denied at the real 04:00.
    assert!(cap.auth_timeok_tm(3, 9, 0, 0));
    assert!(!cap.auth_timeok_tm(3, 4, 0, 0));
}

#[test]
fn absent_class_uses_the_caller_default() {
    assert_eq!(login_getcapbool(None, b"ignorenologin", 7), 7);
    assert!(getcapstr(None, b"welcome").is_none());
    assert!(getcapnum(None, b"maxproc").is_none());
    assert!(getcaptime(None, b"maxtime").is_none());
}

#[test]
fn duration_and_number_parsers_match_the_donor_syntax() {
    assert_eq!(parse_duration(b"10m"), Some(600));
    assert_eq!(parse_duration(b"1h2m3s"), Some(3_723));
    assert_eq!(parse_duration(b"2d"), Some(172_800));
    assert_eq!(parse_duration(b"infinity"), Some(u64::MAX));
    assert_eq!(parse_duration(b"10x"), None);
    assert_eq!(parse_number(b"42"), Some(42));
    assert_eq!(parse_number(b"0x1f"), Some(31));
    assert_eq!(parse_number(b"010"), Some(8));
    assert_eq!(parse_number(b"-5"), Some(-5));
    assert_eq!(parse_number(b"5m"), None);
}

#[test]
fn period_parser_matches_the_donor_fields() {
    let time = parse_lt(b"Wk0800-1700");
    assert_eq!(time.days, LTM_WK);
    assert_eq!(time.start, 480);
    assert_eq!(time.end, 1020);
    let time = parse_lt(b"sa");
    assert_eq!(time.days, 0x40);
    assert_eq!(time.start, 0);
    assert_eq!(time.end, 1440);
    let time = parse_lt(b"any");
    assert_eq!(time.days, LTM_ANY);
}
