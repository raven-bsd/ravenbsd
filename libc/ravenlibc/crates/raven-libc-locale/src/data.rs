// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! Installed locale category data and its validated on-disk format.
//!
//! The format follows the NetBSD `share/locale` category layout: one file per category under
//! `/usr/share/locale/<name>/LC_*`, values in a fixed order, `#` comments, and `# EOF` ending the
//! values. RavenBSD adds a required `# RavLocale 1 <CATEGORY> <name>` header so a stale, empty or
//! foreign file is rejected instead of being used as a locale. The en_US.UTF-8 data is derived
//! from the permissively licensed NetBSD locale sources; see `data/README.md`.
//!
//! This module is the loader model only. File access, caching and the C symbols stay in
//! `raven-libc` so this crate keeps `#![forbid(unsafe_code)]`.

use alloc::vec::Vec;

use crate::collate::Collation;
use crate::locale::{LC_COLLATE, LC_CTYPE, LC_MESSAGES, LC_MONETARY, LC_NUMERIC, LC_TIME};
use crate::localeconv::LConvData;

/// The only accepted locale data format version.
pub const FORMAT_VERSION: u32 = 1;

/// The category files read for one installed locale.
pub const CATEGORY_FILES: [&[u8]; 6] = [
    b"LC_CTYPE",
    b"LC_NUMERIC",
    b"LC_TIME",
    b"LC_COLLATE",
    b"LC_MONETARY",
    b"LC_MESSAGES",
];

/// A malformed, stale or foreign category file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DataError {
    /// The `# RavLocale` header is missing, stale or names another category or locale.
    Header,
    /// The values are not the exact set the category requires.
    FieldCount,
    /// A value is empty or outside its documented range.
    Field,
}

/// The two values of a validated `LC_CTYPE` file.
pub struct CtypeData {
    /// The encoding name (`codeset`), NUL terminated.
    pub codeset: Vec<u8>,
    /// `MB_CUR_MAX`.
    pub mb_cur_max: usize,
}

/// The three values of a validated `LC_NUMERIC` file.
pub struct NumericData {
    /// Decimal point, NUL terminated.
    pub decimal_point: Vec<u8>,
    /// Thousands separator, NUL terminated.
    pub thousands_sep: Vec<u8>,
    /// Grouping, NUL terminated.
    pub grouping: Vec<u8>,
}

/// The 44 values of a validated `LC_TIME` file.
pub struct TimeData {
    values: Vec<Vec<u8>>,
}

/// The 21 values of a validated `LC_MONETARY` file.
pub struct MonetaryData {
    /// International currency symbol.
    pub int_curr_symbol: Vec<u8>,
    /// Local currency symbol.
    pub currency_symbol: Vec<u8>,
    /// Monetary decimal point.
    pub mon_decimal_point: Vec<u8>,
    /// Monetary thousands separator.
    pub mon_thousands_sep: Vec<u8>,
    /// Monetary grouping.
    pub mon_grouping: Vec<u8>,
    /// Positive sign.
    pub positive_sign: Vec<u8>,
    /// Negative sign.
    pub negative_sign: Vec<u8>,
    /// International fractional digits.
    pub int_frac_digits: i8,
    /// Local fractional digits.
    pub frac_digits: i8,
    /// Local currency symbol precedes a positive value.
    pub p_cs_precedes: i8,
    /// Space between the local symbol and a positive value.
    pub p_sep_by_space: i8,
    /// Local currency symbol precedes a negative value.
    pub n_cs_precedes: i8,
    /// Space between the local symbol and a negative value.
    pub n_sep_by_space: i8,
    /// Positive sign position.
    pub p_sign_posn: i8,
    /// Negative sign position.
    pub n_sign_posn: i8,
    /// International symbol precedes a positive value.
    pub int_p_cs_precedes: i8,
    /// Space between the international symbol and a positive value.
    pub int_p_sep_by_space: i8,
    /// International symbol precedes a negative value.
    pub int_n_cs_precedes: i8,
    /// Space between the international symbol and a negative value.
    pub int_n_sep_by_space: i8,
    /// International positive sign position.
    pub int_p_sign_posn: i8,
    /// International negative sign position.
    pub int_n_sign_posn: i8,
}

/// The four values of a validated `LC_MESSAGES` file.
pub struct MessagesData {
    values: Vec<Vec<u8>>,
}

/// One parsed and validated category.
#[allow(clippy::large_enum_variant)] // the largest variant is the fixed `LC_MONETARY` record
pub enum CategoryData {
    /// `LC_CTYPE`.
    Ctype(CtypeData),
    /// `LC_NUMERIC`.
    Numeric(NumericData),
    /// `LC_TIME`.
    Time(TimeData),
    /// `LC_COLLATE`.
    Collate(Collation),
    /// `LC_MONETARY`.
    Monetary(MonetaryData),
    /// `LC_MESSAGES`.
    Messages(MessagesData),
}

impl TimeData {
    /// `nl_langinfo` value `index` within `LC_TIME`; index is the item low half.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&[u8]> {
        self.values.get(index).map(Vec::as_slice)
    }
}

impl MessagesData {
    /// `nl_langinfo` value `index` within `LC_MESSAGES`.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&[u8]> {
        self.values.get(index).map(Vec::as_slice)
    }
}

impl MonetaryData {
    /// The `struct lconv` view over this monetary data and the current numeric data.
    #[must_use]
    pub fn lconv(&'static self, numeric: &'static NumericData) -> LConvData {
        LConvData {
            decimal_point: &numeric.decimal_point,
            thousands_sep: &numeric.thousands_sep,
            grouping: &numeric.grouping,
            int_curr_symbol: &self.int_curr_symbol,
            currency_symbol: &self.currency_symbol,
            mon_decimal_point: &self.mon_decimal_point,
            mon_thousands_sep: &self.mon_thousands_sep,
            mon_grouping: &self.mon_grouping,
            positive_sign: &self.positive_sign,
            negative_sign: &self.negative_sign,
            int_frac_digits: self.int_frac_digits,
            frac_digits: self.frac_digits,
            p_cs_precedes: self.p_cs_precedes,
            p_sep_by_space: self.p_sep_by_space,
            n_cs_precedes: self.n_cs_precedes,
            n_sep_by_space: self.n_sep_by_space,
            p_sign_posn: self.p_sign_posn,
            n_sign_posn: self.n_sign_posn,
            int_p_cs_precedes: self.int_p_cs_precedes,
            int_p_sep_by_space: self.int_p_sep_by_space,
            int_n_cs_precedes: self.int_n_cs_precedes,
            int_n_sep_by_space: self.int_n_sep_by_space,
            int_p_sign_posn: self.int_p_sign_posn,
            int_n_sign_posn: self.int_n_sign_posn,
        }
    }
}

/// Parse and validate one installed category file.
///
/// `name` is the locale name the caller asked for, not a name taken from the file: a file whose
/// header names another locale is rejected, so a renamed or stale tree cannot be used.
pub fn parse_category(
    category: usize,
    name: &[u8],
    bytes: &[u8],
) -> Result<CategoryData, DataError> {
    let values = values(category, name, bytes)?;
    match category {
        LC_CTYPE => parse_ctype(&values),
        LC_NUMERIC => parse_numeric(&values),
        LC_TIME => parse_time(values),
        LC_COLLATE => parse_collate(&values),
        LC_MONETARY => parse_monetary(&values),
        LC_MESSAGES => parse_messages(values),
        _ => Err(DataError::Header),
    }
}

fn values<'a>(category: usize, name: &[u8], bytes: &'a [u8]) -> Result<Vec<&'a [u8]>, DataError> {
    let file = CATEGORY_FILES.get(category).ok_or(DataError::Header)?;
    let mut header = None;
    let mut out = Vec::new();
    for raw in bytes.split(|byte| *byte == b'\n') {
        let line = raw.strip_suffix(b"\r").unwrap_or(raw);
        if header.is_none() {
            let expected = [
                b"# RavLocale ".as_slice(),
                b"1 ".as_slice(),
                file,
                b" ".as_slice(),
                name,
            ]
            .concat();
            if line != expected {
                return Err(DataError::Header);
            }
            header = Some(());
            continue;
        }
        if line.starts_with(b"#") {
            if line == b"# EOF" {
                return Ok(out);
            }
            continue;
        }
        if line.is_empty() && out.is_empty() {
            continue;
        }
        out.push(line);
    }
    Err(DataError::Header)
}

fn text(value: &[u8]) -> Result<Vec<u8>, DataError> {
    if value.is_empty() {
        return Err(DataError::Field);
    }
    let mut out = Vec::with_capacity(value.len().saturating_add(1));
    out.extend_from_slice(value);
    out.push(0);
    Ok(out)
}

/// A C string field that may be empty (the monetary signs in `en_US`).
fn text_optional(value: &[u8]) -> Result<Vec<u8>, DataError> {
    let mut out = Vec::with_capacity(value.len().saturating_add(1));
    out.extend_from_slice(value);
    out.push(0);
    Ok(out)
}

fn number(value: &[u8]) -> Result<i8, DataError> {
    let mut result = 0i16;
    if value.is_empty() {
        return Err(DataError::Field);
    }
    for byte in value {
        if !byte.is_ascii_digit() {
            return Err(DataError::Field);
        }
        result = result
            .checked_mul(10)
            .and_then(|current| current.checked_add(i16::from(*byte - b'0')))
            .ok_or(DataError::Field)?;
    }
    i8::try_from(result).map_err(|_| DataError::Field)
}

fn unsigned(value: &[u8]) -> Result<usize, DataError> {
    let mut result = 0usize;
    if value.is_empty() {
        return Err(DataError::Field);
    }
    for byte in value {
        if !byte.is_ascii_digit() {
            return Err(DataError::Field);
        }
        result = result
            .checked_mul(10)
            .and_then(|current| current.checked_add(usize::from(*byte - b'0')))
            .ok_or(DataError::Field)?;
    }
    Ok(result)
}

fn parse_ctype(values: &[&[u8]]) -> Result<CategoryData, DataError> {
    if values.len() != 2 {
        return Err(DataError::FieldCount);
    }
    let Some(codeset) = values.first() else {
        return Err(DataError::FieldCount);
    };
    let Some(raw) = values.get(1) else {
        return Err(DataError::FieldCount);
    };
    let mb_cur_max = unsigned(raw)?;
    if !(1..=4).contains(&mb_cur_max) {
        return Err(DataError::Field);
    }
    Ok(CategoryData::Ctype(CtypeData {
        codeset: text(codeset)?,
        mb_cur_max,
    }))
}

fn parse_numeric(values: &[&[u8]]) -> Result<CategoryData, DataError> {
    if values.len() != 3 {
        return Err(DataError::FieldCount);
    }
    let (Some(decimal), Some(thousands), Some(grouping)) =
        (values.first(), values.get(1), values.get(2))
    else {
        return Err(DataError::FieldCount);
    };
    if !grouping
        .iter()
        .all(|byte| byte.is_ascii_digit() || *byte == b';')
    {
        return Err(DataError::Field);
    }
    Ok(CategoryData::Numeric(NumericData {
        decimal_point: text(decimal)?,
        thousands_sep: text(thousands)?,
        grouping: text(grouping)?,
    }))
}

fn parse_time(values: Vec<&[u8]>) -> Result<CategoryData, DataError> {
    if values.len() != 44 {
        return Err(DataError::FieldCount);
    }
    let mut out = Vec::with_capacity(values.len());
    for value in values {
        out.push(text(value)?);
    }
    Ok(CategoryData::Time(TimeData { values: out }))
}

fn parse_collate(values: &[&[u8]]) -> Result<CategoryData, DataError> {
    if values.len() != 1 {
        return Err(DataError::FieldCount);
    }
    let order = values.first().copied().ok_or(DataError::FieldCount)?;
    Collation::from_order(order)
        .map(CategoryData::Collate)
        .ok_or(DataError::Field)
}

fn parse_monetary(values: &[&[u8]]) -> Result<CategoryData, DataError> {
    if values.len() != 21 {
        return Err(DataError::FieldCount);
    }
    let field = |index: usize| -> Result<Vec<u8>, DataError> {
        match values.get(index) {
            Some(value) => text(value),
            None => Err(DataError::FieldCount),
        }
    };
    let flag = |index: usize| -> Result<i8, DataError> {
        match values.get(index) {
            Some(value) => number(value),
            None => Err(DataError::FieldCount),
        }
    };
    Ok(CategoryData::Monetary(MonetaryData {
        int_curr_symbol: field(0)?,
        currency_symbol: field(1)?,
        mon_decimal_point: field(2)?,
        mon_thousands_sep: field(3)?,
        mon_grouping: field(4)?,
        positive_sign: text_optional(values.get(5).copied().unwrap_or(b""))?,
        negative_sign: text_optional(values.get(6).copied().unwrap_or(b""))?,
        int_frac_digits: flag(7)?,
        frac_digits: flag(8)?,
        p_cs_precedes: flag(9)?,
        p_sep_by_space: flag(10)?,
        n_cs_precedes: flag(11)?,
        n_sep_by_space: flag(12)?,
        p_sign_posn: flag(13)?,
        n_sign_posn: flag(14)?,
        int_p_cs_precedes: flag(15)?,
        int_p_sep_by_space: flag(16)?,
        int_n_cs_precedes: flag(17)?,
        int_n_sep_by_space: flag(18)?,
        int_p_sign_posn: flag(19)?,
        int_n_sign_posn: flag(20)?,
    }))
}

fn parse_messages(values: Vec<&[u8]>) -> Result<CategoryData, DataError> {
    if values.len() != 4 {
        return Err(DataError::FieldCount);
    }
    let mut out = Vec::with_capacity(values.len());
    for value in values {
        out.push(text(value)?);
    }
    Ok(CategoryData::Messages(MessagesData { values: out }))
}

/// The record the image installs with the 0.1.0-ufs profile.
pub const INSTALLED_LOCALES: [&[u8]; 1] = [b"en_US.UTF-8"];

/// The built-in `C`/`POSIX` data for one category. `utf8` selects `C.UTF-8`'s codeset.
#[must_use]
pub fn builtin(category: usize, utf8: bool) -> CategoryData {
    match category {
        LC_CTYPE => CategoryData::Ctype(CtypeData {
            codeset: if utf8 {
                b"UTF-8\0".to_vec()
            } else {
                b"ANSI_X3.4-1968\0".to_vec()
            },
            mb_cur_max: if utf8 { 4 } else { 1 },
        }),
        LC_NUMERIC => CategoryData::Numeric(NumericData {
            decimal_point: b".\0".to_vec(),
            thousands_sep: b"\0".to_vec(),
            grouping: b"\0".to_vec(),
        }),
        LC_TIME => CategoryData::Time(TimeData {
            values: crate::langinfo::C_TIME
                .iter()
                .map(|value| value.to_vec())
                .collect(),
        }),
        LC_COLLATE => CategoryData::Collate(Collation::byte_order()),
        LC_MONETARY => CategoryData::Monetary(MonetaryData {
            int_curr_symbol: b"\0".to_vec(),
            currency_symbol: b"\0".to_vec(),
            mon_decimal_point: b"\0".to_vec(),
            mon_thousands_sep: b"\0".to_vec(),
            mon_grouping: b"\0".to_vec(),
            positive_sign: b"\0".to_vec(),
            negative_sign: b"\0".to_vec(),
            int_frac_digits: i8::MAX,
            frac_digits: i8::MAX,
            p_cs_precedes: i8::MAX,
            p_sep_by_space: i8::MAX,
            n_cs_precedes: i8::MAX,
            n_sep_by_space: i8::MAX,
            p_sign_posn: i8::MAX,
            n_sign_posn: i8::MAX,
            int_p_cs_precedes: i8::MAX,
            int_p_sep_by_space: i8::MAX,
            int_n_cs_precedes: i8::MAX,
            int_n_sep_by_space: i8::MAX,
            int_p_sign_posn: i8::MAX,
            int_n_sign_posn: i8::MAX,
        }),
        _ => CategoryData::Messages(MessagesData {
            values: crate::langinfo::C_MESSAGES
                .iter()
                .map(|value| value.to_vec())
                .collect(),
        }),
    }
}

#[cfg(test)]
#[path = "data_ut.rs"]
mod tests;
