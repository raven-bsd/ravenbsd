// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! C locale time-string tests.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use super::*;

#[test]
fn concrete_posix_fallback_matches_all_c_strings_and_bounds() {
    let table = LoadedTimeLocale::posix();
    for index in 0..14 {
        assert_eq!(table.day(index), CLocale.day(index));
        assert_eq!(table.abday(index), CLocale.abday(index));
        assert_eq!(table.mon(index), CLocale.mon(index));
        assert_eq!(table.abmon(index), CLocale.abmon(index));
        assert_eq!(table.am_pm(index), CLocale.am_pm(index));
    }
    assert_eq!(table.d_t_fmt(), CLocale.d_t_fmt());
    assert_eq!(table.d_fmt(), CLocale.d_fmt());
    assert_eq!(table.t_fmt(), CLocale.t_fmt());
    assert_eq!(table.t_fmt_ampm(), CLocale.t_fmt_ampm());
}

use crate::strftime::{StrftimeCtx, strftime};
use crate::strptime::StrptimeCtx;
use crate::tz::{NO_ZONE, Tm, TzState};
use crate::wcsftime::wcsftime;

/// The installed `en_US.UTF-8` `LC_TIME` values.
const EN_US: LoadedTimeLocale<'static> = LoadedTimeLocale {
    abday: ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"],
    day: [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ],
    abmon: [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ],
    mon: [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ],
    am_pm: ["AM", "PM"],
    d_t_fmt: "%B %e, %Y at %I:%M:%S %p %Z",
    d_fmt: "%m/%e/%y",
    t_fmt: "%I:%M:%S %p",
    t_fmt_ampm: "%I:%M:%S %p",
};

fn december() -> Tm {
    Tm {
        tm_sec: 4,
        tm_min: 3,
        tm_hour: 14,
        tm_mday: 10,
        tm_mon: 11,
        tm_year: 126,
        tm_wday: 4,
        tm_yday: 343,
        tm_isdst: 0,
        tm_gmtoff: 0,
        tm_zone: NO_ZONE,
    }
}

fn ctx() -> StrftimeCtx<'static> {
    StrftimeCtx {
        tzname: [b"UTC", b"UTC"],
        localtime: None,
    }
}

#[test]
fn strftime_uses_the_loaded_time_locale() {
    let state = TzState::utc();
    let tm = december();
    let mut out = [0u8; 128];
    let loaded = strftime(&state, &EN_US, &mut out, b"%c", &tm, &ctx());
    assert_eq!(
        out.get(..loaded).unwrap_or(b""),
        b"December 10, 2026 at 02:03:04 PM UTC",
        "the loaded %c recipe was not used"
    );
    let c = strftime(&state, &CLocale, &mut out, b"%c", &tm, &ctx());
    assert_eq!(
        out.get(..c).unwrap_or(b""),
        b"Thu Dec 10 14:03:04 2026",
        "the C %c recipe changed"
    );
}

#[test]
fn strptime_uses_the_loaded_time_locale() {
    let state = TzState::utc();
    let mut tm = Tm::default();
    let rest = crate::strptime::strptime(
        &state,
        &EN_US,
        b"December 10, 2026 at 02:03:04 PM UTC",
        b"%c",
        &mut tm,
        &StrptimeCtx {
            tzname: [b"UTC", b"UTC"],
            localtime: None,
        },
    );
    assert_eq!(rest, Some(&b""[..]), "the loaded %c string was not parsed");
    assert_eq!((tm.tm_year, tm.tm_mon, tm.tm_mday), (126, 11, 10));
    assert_eq!((tm.tm_hour, tm.tm_min, tm.tm_sec), (14, 3, 4));
}

#[test]
fn wcsftime_uses_the_loaded_time_locale() {
    let state = TzState::utc();
    let tm = december();
    let mut out = [0u32; 64];
    let length = wcsftime(&state, &EN_US, &mut out, &[0x25, 0x63], &tm, &ctx());
    let expected: Vec<u32> = "December 10, 2026 at 02:03:04 PM UTC"
        .chars()
        .map(|ch| ch as u32)
        .collect();
    assert_eq!(out.get(..length).unwrap_or(&[]), expected.as_slice());
}

#[test]
fn the_c_locale_has_the_posix_strings() {
    let locale = CLocale;
    assert_eq!(locale.day(0), "Sunday");
    assert_eq!(locale.day(6), "Saturday");
    assert_eq!(locale.abday(0), "Sun");
    assert_eq!(locale.mon(0), "January");
    assert_eq!(locale.mon(11), "December");
    assert_eq!(locale.abmon(0), "Jan");
    assert_eq!(locale.am_pm(0), "AM");
    assert_eq!(locale.am_pm(1), "PM");
    assert_eq!(locale.d_t_fmt(), "%a %b %e %H:%M:%S %Y");
    assert_eq!(locale.d_fmt(), "%m/%d/%y");
    assert_eq!(locale.t_fmt(), "%H:%M:%S");
    assert_eq!(locale.t_fmt_ampm(), "%I:%M:%S %p");
}

#[test]
fn out_of_range_indexes_are_empty() {
    let locale = CLocale;
    assert_eq!(locale.day(7), "");
    assert_eq!(locale.mon(12), "");
    assert_eq!(locale.am_pm(2), "");
}
