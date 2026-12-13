// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The locale seam used by `strftime`, `strptime` and `wcsftime`.
#![allow(clippy::arithmetic_side_effects)] // RavenBSD: the table lookups are index-checked.
//!
//! C48 (locale) is a later ticket; until then this crate owns the trait and the
//! constant C/POSIX table. `C.UTF-8` uses the same time strings, so one table is
//! enough for both.

/// The time strings the formatters read.
pub trait TimeLocale {
    /// Full weekday name, Sunday is 0.
    fn day(&self, index: usize) -> &str;
    /// Abbreviated weekday name, Sunday is 0.
    fn abday(&self, index: usize) -> &str;
    /// Full month name, January is 0.
    fn mon(&self, index: usize) -> &str;
    /// Abbreviated month name, January is 0.
    fn abmon(&self, index: usize) -> &str;
    /// `AM` or `PM`.
    fn am_pm(&self, index: usize) -> &str;
    /// `%c` format.
    fn d_t_fmt(&self) -> &str;
    /// `%x` format.
    fn d_fmt(&self) -> &str;
    /// `%X` format.
    fn t_fmt(&self) -> &str;
    /// `%r` format.
    fn t_fmt_ampm(&self) -> &str;
}

/// The POSIX C locale.
#[derive(Clone, Copy, Debug, Default)]
pub struct CLocale;

const DAY: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const ABDAY: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MON: [&str; 12] = [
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
];
const ABMON: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// A time-locale table built from loaded `LC_TIME` strings.
///
/// The fields borrow the installed category data (or the C table), so the table never owns
/// storage. The shell resolves the strings for the effective or explicit locale; this type
/// only maps them to the engine's seam.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadedTimeLocale<'a> {
    /// Abbreviated weekday names, Sunday is 0.
    pub abday: [&'a str; 7],
    /// Full weekday names, Sunday is 0.
    pub day: [&'a str; 7],
    /// Abbreviated month names, January is 0.
    pub abmon: [&'a str; 12],
    /// Full month names, January is 0.
    pub mon: [&'a str; 12],
    /// `AM` and `PM`.
    pub am_pm: [&'a str; 2],
    /// `%c` format.
    pub d_t_fmt: &'a str,
    /// `%x` format.
    pub d_fmt: &'a str,
    /// `%X` format.
    pub t_fmt: &'a str,
    /// `%r` format.
    pub t_fmt_ampm: &'a str,
}

impl LoadedTimeLocale<'static> {
    /// The C/POSIX fallback in the same concrete representation as loaded data.
    #[must_use]
    pub fn posix() -> Self {
        Self {
            abday: ABDAY,
            day: DAY,
            abmon: ABMON,
            mon: MON,
            am_pm: ["AM", "PM"],
            d_t_fmt: CLocale.d_t_fmt(),
            d_fmt: CLocale.d_fmt(),
            t_fmt: CLocale.t_fmt(),
            t_fmt_ampm: CLocale.t_fmt_ampm(),
        }
    }
}

impl TimeLocale for LoadedTimeLocale<'_> {
    fn day(&self, index: usize) -> &str {
        self.day.get(index).copied().unwrap_or("")
    }

    fn abday(&self, index: usize) -> &str {
        self.abday.get(index).copied().unwrap_or("")
    }

    fn mon(&self, index: usize) -> &str {
        self.mon.get(index).copied().unwrap_or("")
    }

    fn abmon(&self, index: usize) -> &str {
        self.abmon.get(index).copied().unwrap_or("")
    }

    fn am_pm(&self, index: usize) -> &str {
        self.am_pm.get(index).copied().unwrap_or("")
    }

    fn d_t_fmt(&self) -> &str {
        self.d_t_fmt
    }

    fn d_fmt(&self) -> &str {
        self.d_fmt
    }

    fn t_fmt(&self) -> &str {
        self.t_fmt
    }

    fn t_fmt_ampm(&self) -> &str {
        self.t_fmt_ampm
    }
}

impl TimeLocale for CLocale {
    fn day(&self, index: usize) -> &str {
        DAY.get(index).copied().unwrap_or("")
    }

    fn abday(&self, index: usize) -> &str {
        ABDAY.get(index).copied().unwrap_or("")
    }

    fn mon(&self, index: usize) -> &str {
        MON.get(index).copied().unwrap_or("")
    }

    fn abmon(&self, index: usize) -> &str {
        ABMON.get(index).copied().unwrap_or("")
    }

    fn am_pm(&self, index: usize) -> &str {
        match index {
            0 => "AM",
            1 => "PM",
            _ => "",
        }
    }

    fn d_t_fmt(&self) -> &str {
        "%a %b %e %H:%M:%S %Y"
    }

    fn d_fmt(&self) -> &str {
        "%m/%d/%y"
    }

    fn t_fmt(&self) -> &str {
        "%H:%M:%S"
    }

    fn t_fmt_ampm(&self) -> &str {
        "%I:%M:%S %p"
    }
}

#[cfg(test)]
#[path = "locale_ut.rs"]
mod tests;
