// SPDX-License-Identifier: LicenseRef-FreeBSD-login-cap
// Copyright (c) 1996 by
// Sean Eric Fagan <sef@kithrup.com>
// David Nugent <davidn@blaze.net.au>
// All rights reserved.
//
// Portions copyright (c) 1995,1997
// Berkeley Software Design, Inc.
// All rights reserved.
//
// RavenBSD: transpiled from the permissive FreeBSD donor
//   freebsd:lib/libutil/login_cap.c, login_ok.c, login_times.c, login_class.c
//   @ 133344405f532bd54ff3629a77d4c4e062f01fdb
// The donor parses `/etc/login.conf` through `cgetent`; Raven already ships
// that parser in `raven-libc-compat::getcap`, so the class record is fetched
// through it and the donor capability, host and time rules run over the record.
//
// Redistribution and use in source and binary forms, with or without
// modification, is permitted provided that the following conditions are met:
// 1. Redistributions of source code must retain the above copyright
//    notice immediately at the beginning of the file, without modification,
//    this list of conditions, and the following disclaimer.
// 2. Redistributions in binary form must reproduce the above copyright notice,
//    this list of conditions, and the following disclaimer in the documentation
//    and/or other materials provided with the distribution.
// 3. This work was done expressly for inclusion into FreeBSD.  Other use is
//    permitted provided this notation is included.
// 4. Absolutely no warranty of function or purpose is made by the authors.
// 5. Modifications may be freely made to this file providing the above
//    conditions are met.
//
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
// LicenseRef-FreeBSD-login-cap denotes the five conditions reproduced above;
// this is not BSD-3-Clause or SPDX BSD-Source-Code.

//! `login_cap` and `auth_*`: the donor class/capability database.
//!
//! A [`LoginCap`] owns one class record fetched from `/etc/login.conf` through
//! [`crate::getcap::CapDb`]. The donor's absent-database results are kept: a
//! class lookup that cannot find the class or the `default` fallback is an
//! error, and a null class handle makes every getter return its caller default.

#![allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)] // direct donor transliteration

use alloc::vec::Vec;

use crate::getcap::{CapDb, CgetError, cap, num as cap_num, str_ as cap_str};
use crate::seams::ReadFile;

/// `_PATH_LOGIN_CONF`.
pub const LOGIN_CONF: &[u8] = b"/etc/login.conf";
/// `LOGIN_DEFCLASS`.
pub const LOGIN_DEFCLASS: &[u8] = b"default";
/// `LOGIN_DEFROOTCLASS`.
pub const LOGIN_DEFROOTCLASS: &[u8] = b"root";
/// `LTM_NONE`.
const LTM_NONE: u8 = 0x00;
/// `LTM_ANY`.
const LTM_ANY: u8 = 0x7f;
/// `LTM_WK` (Monday to Friday).
const LTM_WK: u8 = 0x3e;
/// `LTM_WD` (Saturday and Sunday).
const LTM_WD: u8 = 0x41;

/// One `login_cap_t` class record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoginCap {
    class: Vec<u8>,
    record: Vec<u8>,
}

impl LoginCap {
    /// The class name.
    #[must_use]
    pub fn class(&self) -> &[u8] {
        &self.class
    }

    /// The expanded capability record.
    #[must_use]
    pub fn record(&self) -> &[u8] {
        &self.record
    }

    /// Build a class from an already expanded capability record.
    #[must_use]
    pub fn from_record(class: &[u8], record: &[u8]) -> Self {
        Self {
            class: class.to_vec(),
            record: record.to_vec(),
        }
    }

    /// Fetch `class` from `path`, falling back to `default` like the donor.
    pub fn load<R: ReadFile>(files: &mut R, path: &[u8], class: &[u8]) -> Result<Self, CgetError> {
        let wanted = if class.is_empty() {
            LOGIN_DEFCLASS
        } else {
            class
        };
        let mut database = CapDb::new();
        match database.ent(files, &[path], wanted) {
            Ok(record) => Ok(Self {
                class: wanted.to_vec(),
                record,
            }),
            Err(CgetError::NotFound) if wanted != LOGIN_DEFCLASS => {
                let mut fallback = CapDb::new();
                let record = fallback.ent(files, &[path], LOGIN_DEFCLASS)?;
                Ok(Self {
                    class: LOGIN_DEFCLASS.to_vec(),
                    record,
                })
            }
            Err(error) => Err(error),
        }
    }

    /// `login_getcapbool`: the capability exists in the record.
    #[must_use]
    pub fn cap_bool(&self, capability: &[u8]) -> bool {
        cap(&self.record, capability, b':').is_some()
    }

    /// `login_getcapstr`: the string value, or the donor error.
    pub fn cap_string(&self, capability: &[u8]) -> Result<Vec<u8>, CgetError> {
        cap_str(&self.record, capability)
    }

    /// `login_getcapnum`: the numeric value (string or `#` form).
    pub fn cap_number(&self, capability: &[u8]) -> Result<i64, CgetError> {
        match cap_str(&self.record, capability) {
            Ok(value) => parse_number(&value).ok_or(CgetError::Syntax),
            Err(CgetError::NotFound) => cap_num(&self.record, capability),
            Err(error) => Err(error),
        }
    }

    /// `login_getcaptime`: the duration value (for example `10h3m2s`).
    pub fn cap_time(&self, capability: &[u8]) -> Result<u64, CgetError> {
        let value = cap_str(&self.record, capability)?;
        parse_duration(&value).ok_or(CgetError::Syntax)
    }

    /// `auth_hostok`: the `host.allow`/`host.deny` rules of the donor.
    #[must_use]
    pub fn auth_hostok(&self, host: &[u8], ip: &[u8]) -> bool {
        login_hostok(self, host, ip, b"host.allow", b"host.deny")
    }

    /// `auth_timeok`: the `times.allow`/`times.deny` rules of the donor.
    ///
    /// The caller passes the broken-down **local** time from `localtime_r`; the
    /// donor calls `localtime` and keeps the same zero/`-1` no-check rule and the
    /// `tm_sec > 30` minute rounding.
    #[must_use]
    pub fn auth_timeok_tm(&self, wday: i32, hour: i32, minute: i32, second: i32) -> bool {
        let Ok(wday) = u8::try_from(wday) else {
            return true;
        };
        if wday >= 7 {
            return true;
        }
        let bit = 1u8 << wday;
        let mut now = u16::try_from(hour.max(0))
            .unwrap_or(0)
            .saturating_mul(60)
            .saturating_add(u16::try_from(minute.max(0)).unwrap_or(0));
        if second > 30 {
            now = now.saturating_add(1);
        }
        let allow = self.cap_string(b"times.allow").ok();
        if let Some(list) = allow {
            let periods = parse_list(&list);
            if !periods.is_empty() && !periods.iter().any(|text| in_lt(parse_lt(text), bit, now)) {
                return false;
            }
        }
        let deny = self.cap_string(b"times.deny").ok();
        if let Some(list) = deny {
            let periods = parse_list(&list);
            if periods.iter().any(|text| in_lt(parse_lt(text), bit, now)) {
                return false;
            }
        }
        true
    }
}

/// `login_getcapstr` over an optional class handle.
#[must_use]
pub fn getcapstr(class: Option<&LoginCap>, capability: &[u8]) -> Option<Vec<u8>> {
    class.and_then(|class| class.cap_string(capability).ok())
}

/// `login_getcapnum` over an optional class handle.
#[must_use]
pub fn getcapnum(class: Option<&LoginCap>, capability: &[u8]) -> Option<i64> {
    class.and_then(|class| class.cap_number(capability).ok())
}

/// `login_getcaptime` over an optional class handle.
#[must_use]
pub fn getcaptime(class: Option<&LoginCap>, capability: &[u8]) -> Option<u64> {
    class.and_then(|class| class.cap_time(capability).ok())
}

/// `login_getcapbool`: the donor default when the class is absent.
#[must_use]
pub fn login_getcapbool(class: Option<&LoginCap>, capability: &[u8], default: i32) -> i32 {
    match class {
        Some(class) => i32::from(class.cap_bool(capability)),
        None => default,
    }
}

/// `login_hostok` with the donor allow/deny list order.
#[must_use]
pub fn login_hostok(
    class: &LoginCap,
    host: &[u8],
    ip: &[u8],
    allowcap: &[u8],
    denycap: &[u8],
) -> bool {
    if host.is_empty() && ip.is_empty() {
        return true;
    }
    if let Ok(list) = class.cap_string(allowcap) {
        let entries = parse_list(&list);
        if !entries.is_empty() && !str2inlist(&entries, host, ip) {
            return false;
        }
    }
    if let Ok(list) = class.cap_string(denycap) {
        let entries = parse_list(&list);
        if str2inlist(&entries, host, ip) {
            return false;
        }
    }
    true
}

fn str2inlist(list: &[&[u8]], first: &[u8], second: &[u8]) -> bool {
    strinlist(list, first) || strinlist(list, second)
}

fn strinlist(list: &[&[u8]], value: &[u8]) -> bool {
    if value.is_empty() {
        return false;
    }
    list.iter().any(|pattern| glob_match(pattern, value, true))
}

/// The donor `login_getcaplist` separator set (comma, space, tab).
fn parse_list(value: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut start = 0usize;
    for (index, byte) in value.iter().enumerate() {
        if *byte == b',' || *byte == b' ' || *byte == b'\t' {
            if index > start {
                out.push(&value[start..index]);
            }
            start = index + 1;
        }
    }
    if start < value.len() {
        out.push(&value[start..]);
    }
    out
}

/// A case-folded `fnmatch` for the host rules (`*`, `?` and bracket classes).
fn glob_match(pattern: &[u8], text: &[u8], casefold: bool) -> bool {
    fn fold(byte: u8, casefold: bool) -> u8 {
        if casefold && byte.is_ascii_uppercase() {
            byte + 32
        } else {
            byte
        }
    }
    let mut p = 0usize;
    let mut t = 0usize;
    while p < pattern.len() {
        match pattern[p] {
            b'*' => {
                p += 1;
                if p == pattern.len() {
                    return true;
                }
                while t <= text.len() {
                    if glob_match(&pattern[p..], &text[t..], casefold) {
                        return true;
                    }
                    t += 1;
                }
                return false;
            }
            b'?' => {
                if t >= text.len() {
                    return false;
                }
                p += 1;
                t += 1;
            }
            b'[' => {
                if t >= text.len() {
                    return false;
                }
                let mut index = p + 1;
                let negate = pattern.get(index) == Some(&b'!');
                if negate {
                    index += 1;
                }
                let mut matched = false;
                let mut first = true;
                while index < pattern.len() && (first || pattern[index] != b']') {
                    first = false;
                    let start = pattern[index];
                    if pattern.get(index + 1) == Some(&b'-')
                        && pattern.get(index + 2).is_some()
                        && pattern[index + 2] != b']'
                    {
                        let end = pattern[index + 2];
                        let value = fold(text[t], casefold);
                        if fold(start, casefold) <= value && value <= fold(end, casefold) {
                            matched = true;
                        }
                        index += 3;
                    } else {
                        if fold(start, casefold) == fold(text[t], casefold) {
                            matched = true;
                        }
                        index += 1;
                    }
                }
                if index >= pattern.len() || matched == negate {
                    return false;
                }
                p = index + 1;
                t += 1;
            }
            byte => {
                if t >= text.len() || fold(byte, casefold) != fold(text[t], casefold) {
                    return false;
                }
                p += 1;
                t += 1;
            }
        }
    }
    t == text.len()
}

/// One parsed `times.*` period (`login_time_t`).
#[derive(Clone, Copy, Debug, Default)]
struct LoginTime {
    days: u8,
    start: u16,
    end: u16,
}

const DOW: [(&[u8], u8); 11] = [
    (b"su", 0x01),
    (b"mo", 0x02),
    (b"tu", 0x04),
    (b"we", 0x08),
    (b"th", 0x10),
    (b"fr", 0x20),
    (b"sa", 0x40),
    (b"any", LTM_ANY),
    (b"all", LTM_ANY),
    (b"wk", LTM_WK),
    (b"wd", LTM_WD),
];

fn parse_lt(text: &[u8]) -> LoginTime {
    let mut lower = Vec::with_capacity(text.len());
    for byte in text {
        lower.push(byte.to_ascii_lowercase());
    }
    let mut time = LoginTime::default();
    if lower.is_empty() || lower == b"never" || lower == b"none" {
        return time;
    }
    let mut at = 0usize;
    let mut days = LTM_NONE;
    loop {
        let mut matched = None;
        for (name, bits) in DOW {
            if lower.len() >= at + name.len() && &lower[at..at + name.len()] == name {
                matched = Some((name.len(), bits));
                break;
            }
        }
        match matched {
            Some((length, bits)) => {
                days |= bits;
                at += length;
            }
            None => break,
        }
    }
    if days == LTM_NONE {
        days = LTM_ANY;
    }
    let mut start = 0u16;
    let mut end = 1440u16;
    if at < lower.len() && lower[at].is_ascii_digit() {
        let (value, next) = parse_hhmm(&lower, at);
        start = value;
        at = next;
    }
    if lower.get(at) == Some(&b'-') {
        let (value, _) = parse_hhmm(&lower, at + 1);
        end = value;
    }
    time.days = days;
    time.start = start;
    time.end = end;
    time
}

fn parse_hhmm(text: &[u8], mut at: usize) -> (u16, usize) {
    let mut value = 0u16;
    while at < text.len() && text[at].is_ascii_digit() {
        value = value
            .saturating_mul(10)
            .saturating_add(u16::from(text[at] - b'0'));
        at += 1;
    }
    ((value / 100) * 60 + (value % 100), at)
}

fn in_lt(time: LoginTime, bit: u8, now: u16) -> bool {
    if time.days & bit == 0 {
        return false;
    }
    now >= time.start && now < time.end
}

/// The donor `parse_lt` list is bounded by `LC_MAXTIMES`.
fn parse_duration(value: &[u8]) -> Option<u64> {
    if value.eq_ignore_ascii_case(b"inf") || value.eq_ignore_ascii_case(b"infinity") {
        return Some(u64::MAX);
    }
    let mut at = 0usize;
    let mut total = 0u64;
    while at < value.len() {
        let start = at;
        let mut number = 0u64;
        while at < value.len() && value[at].is_ascii_digit() {
            number = number
                .checked_mul(10)?
                .checked_add(u64::from(value[at] - b'0'))?;
            at += 1;
        }
        if at == start {
            return None;
        }
        let multiplier = match value.get(at).copied() {
            None => 1,
            Some(b's') | Some(b'S') => {
                at += 1;
                1
            }
            Some(b'm') | Some(b'M') => {
                at += 1;
                60
            }
            Some(b'h') | Some(b'H') => {
                at += 1;
                3_600
            }
            Some(b'd') | Some(b'D') => {
                at += 1;
                86_400
            }
            Some(b'w') | Some(b'W') => {
                at += 1;
                604_800
            }
            Some(b'y') | Some(b'Y') => {
                at += 1;
                31_536_000
            }
            Some(_) => return None,
        };
        total = total.checked_add(number.checked_mul(multiplier)?)?;
    }
    Some(total)
}

/// Parse the donor `login_getcapnum` integer (decimal, `0x` hex or `0` octal).
fn parse_number(value: &[u8]) -> Option<i64> {
    let mut at = 0usize;
    let mut negative = false;
    match value.first().copied() {
        Some(b'-') => {
            negative = true;
            at += 1;
        }
        Some(b'+') => at += 1,
        _ => {}
    }
    let mut base = 10i64;
    if value.get(at) == Some(&b'0') {
        if matches!(value.get(at + 1), Some(b'x') | Some(b'X')) {
            base = 16;
            at += 2;
        } else {
            base = 8;
            at += 1;
        }
    }
    let mut number = 0i64;
    let mut digits = 0usize;
    while at < value.len() {
        let digit = match value[at] {
            c @ b'0'..=b'9' => i64::from(c - b'0'),
            c @ b'a'..=b'f' => i64::from(c - b'a') + 10,
            c @ b'A'..=b'F' => i64::from(c - b'A') + 10,
            _ => break,
        };
        if digit >= base {
            return None;
        }
        number = number.checked_mul(base)?.checked_add(digit)?;
        digits += 1;
        at += 1;
    }
    if digits == 0 || at != value.len() {
        return None;
    }
    if negative {
        number.checked_neg()
    } else {
        Some(number)
    }
}

#[cfg(test)]
#[path = "login_cap_ut.rs"]
mod tests;
