// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

//! Installed locale data parser tests.

use super::*;

fn numeric_file() -> &'static [u8] {
    b"# RavLocale 1 LC_NUMERIC en_US.UTF-8\n\
      #\n\
      .\n\
      ,\n\
      #\n\
      3\n\
      # EOF\n"
}

#[test]
fn a_validated_numeric_file_is_parsed() {
    let data = parse_category(LC_NUMERIC, b"en_US.UTF-8", numeric_file()).expect("numeric");
    match data {
        CategoryData::Numeric(value) => {
            assert_eq!(value.decimal_point, b".\0");
            assert_eq!(value.thousands_sep, b",\0");
            assert_eq!(value.grouping, b"3\0");
        }
        _ => panic!("wrong category"),
    }
}

#[test]
fn a_missing_header_is_rejected() {
    assert_eq!(
        parse_category(LC_NUMERIC, b"en_US.UTF-8", b".\n,\n3\n# EOF\n").err(),
        Some(DataError::Header)
    );
}

#[test]
fn a_stale_or_foreign_header_is_rejected() {
    let other_category = b"# RavLocale 1 LC_TIME en_US.UTF-8\n.\n,\n3\n# EOF\n".as_slice();
    assert_eq!(
        parse_category(LC_NUMERIC, b"en_US.UTF-8", other_category).err(),
        Some(DataError::Header)
    );
    let other_locale = b"# RavLocale 1 LC_NUMERIC de_DE.UTF-8\n.\n,\n3\n# EOF\n".as_slice();
    assert_eq!(
        parse_category(LC_NUMERIC, b"en_US.UTF-8", other_locale).err(),
        Some(DataError::Header)
    );
}

#[test]
fn wrong_field_counts_are_rejected() {
    let short = b"# RavLocale 1 LC_NUMERIC en_US.UTF-8\n.\n# EOF\n".as_slice();
    assert_eq!(
        parse_category(LC_NUMERIC, b"en_US.UTF-8", short).err(),
        Some(DataError::FieldCount)
    );
}

#[test]
fn non_numeric_monetary_flags_are_rejected() {
    let mut values = alloc::vec![b"x".as_slice(); 21];
    values[7] = b"z";
    let mut bytes = b"# RavLocale 1 LC_MONETARY en_US.UTF-8\n".to_vec();
    for value in values {
        bytes.extend_from_slice(value);
        bytes.push(b'\n');
    }
    bytes.extend_from_slice(b"# EOF\n");
    assert_eq!(
        parse_category(LC_MONETARY, b"en_US.UTF-8", &bytes).err(),
        Some(DataError::Field)
    );
}

#[test]
fn a_collation_order_must_list_every_letter() {
    let short = b"# RavLocale 1 LC_COLLATE en_US.UTF-8\nabc\n# EOF\n".as_slice();
    assert_eq!(
        parse_category(LC_COLLATE, b"en_US.UTF-8", short).err(),
        Some(DataError::Field)
    );
    let order: &[u8] = b"aAbBcCdDeEfFgGhHiIjJkKlLmMnNoOpPqQrRsStTuUvVwWxXyYzZ";
    let mut bytes = b"# RavLocale 1 LC_COLLATE en_US.UTF-8\n".to_vec();
    bytes.extend_from_slice(order);
    bytes.extend_from_slice(b"\n# EOF\n");
    assert!(parse_category(LC_COLLATE, b"en_US.UTF-8", &bytes).is_ok());
}

#[test]
fn the_builtin_c_locale_is_complete() {
    for category in 0..6 {
        let _ = builtin(category, false);
    }
    match builtin(LC_CTYPE, true) {
        CategoryData::Ctype(data) => {
            assert_eq!(data.codeset, b"UTF-8\0");
            assert_eq!(data.mb_cur_max, 4);
        }
        _ => panic!("wrong category"),
    }
}

#[test]
fn a_time_file_needs_all_44_values() {
    let mut bytes = b"# RavLocale 1 LC_TIME en_US.UTF-8\n".to_vec();
    for _ in 0..43 {
        bytes.extend_from_slice(b"x\n");
    }
    bytes.extend_from_slice(b"# EOF\n");
    assert_eq!(
        parse_category(LC_TIME, b"en_US.UTF-8", &bytes).err(),
        Some(DataError::FieldCount)
    );
}

macro_rules! installed {
    ($file:literal) => {
        include_bytes!(concat!("../../raven-libc-locale/data/en_US.UTF-8/", $file)).as_slice()
    };
}

fn installed_category(category: usize) -> CategoryData {
    let name: &[u8] = match category {
        LC_CTYPE => installed!("LC_CTYPE"),
        LC_NUMERIC => installed!("LC_NUMERIC"),
        LC_TIME => installed!("LC_TIME"),
        LC_COLLATE => installed!("LC_COLLATE"),
        LC_MONETARY => installed!("LC_MONETARY"),
        _ => installed!("LC_MESSAGES"),
    };
    parse_category(category, b"en_US.UTF-8", name).expect("installed file")
}

#[test]
fn the_installed_en_us_files_parse() {
    for category in 0..6 {
        let _ = installed_category(category);
    }
    match installed_category(LC_CTYPE) {
        CategoryData::Ctype(data) => {
            assert_eq!(data.codeset, b"UTF-8\0");
            assert_eq!(data.mb_cur_max, 4);
        }
        _ => panic!("wrong category"),
    }
    match installed_category(LC_NUMERIC) {
        CategoryData::Numeric(data) => {
            assert_eq!(data.decimal_point, b".\0");
            assert_eq!(data.thousands_sep, b",\0");
        }
        _ => panic!("wrong category"),
    }
}

struct InstalledSource {
    ctype: &'static CtypeData,
    numeric: &'static NumericData,
    time: &'static TimeData,
    messages: &'static MessagesData,
}

impl crate::langinfo::CategorySource for InstalledSource {
    fn ctype(&self) -> Option<&'static CtypeData> {
        Some(self.ctype)
    }
    fn numeric(&self) -> Option<&'static NumericData> {
        Some(self.numeric)
    }
    fn time(&self) -> Option<&'static TimeData> {
        Some(self.time)
    }
    fn messages(&self) -> Option<&'static MessagesData> {
        Some(self.messages)
    }
}

fn source() -> InstalledSource {
    let CategoryData::Ctype(ctype) = installed_category(LC_CTYPE) else {
        panic!("ctype");
    };
    let CategoryData::Numeric(numeric) = installed_category(LC_NUMERIC) else {
        panic!("numeric");
    };
    let CategoryData::Time(time) = installed_category(LC_TIME) else {
        panic!("time");
    };
    let CategoryData::Messages(messages) = installed_category(LC_MESSAGES) else {
        panic!("messages");
    };
    InstalledSource {
        ctype: alloc::boxed::Box::leak(alloc::boxed::Box::new(ctype)),
        numeric: alloc::boxed::Box::leak(alloc::boxed::Box::new(numeric)),
        time: alloc::boxed::Box::leak(alloc::boxed::Box::new(time)),
        messages: alloc::boxed::Box::leak(alloc::boxed::Box::new(messages)),
    }
}

#[test]
fn nl_langinfo_reads_the_loaded_categories() {
    let source = source();
    assert_eq!(
        crate::langinfo::nl_langinfo_loaded(crate::langinfo::CODESET, &source),
        b"UTF-8\0"
    );
    assert_eq!(
        crate::langinfo::nl_langinfo_loaded(crate::langinfo::RADIXCHAR, &source),
        b".\0"
    );
    assert_eq!(
        crate::langinfo::nl_langinfo_loaded(crate::langinfo::THOUSEP, &source),
        b",\0"
    );
    assert_eq!(
        crate::langinfo::nl_langinfo_loaded(crate::langinfo::ABDAY_1, &source),
        b"Sun\0"
    );
    assert_eq!(
        crate::langinfo::nl_langinfo_loaded(crate::langinfo::YESEXPR, &source),
        b"^(([yY]([eE][sS])?)|([yY]))\0"
    );
}

#[test]
fn localeconv_reads_the_loaded_monetary_and_numeric_data() {
    let CategoryData::Numeric(numeric) = installed_category(LC_NUMERIC) else {
        panic!("numeric");
    };
    let CategoryData::Monetary(monetary) = installed_category(LC_MONETARY) else {
        panic!("monetary");
    };
    let numeric: &'static NumericData = alloc::boxed::Box::leak(alloc::boxed::Box::new(numeric));
    let monetary: &'static MonetaryData = alloc::boxed::Box::leak(alloc::boxed::Box::new(monetary));
    let data = monetary.lconv(numeric);
    assert_eq!(data.decimal_point, b".\0");
    assert_eq!(data.thousands_sep, b",\0");
    assert_eq!(data.currency_symbol, b"$\0");
    assert_eq!(data.int_curr_symbol, b"USD \0");
}

#[test]
fn the_installed_collation_orders_a_before_b() {
    let CategoryData::Collate(table) = installed_category(LC_COLLATE) else {
        panic!("collate");
    };
    assert!(table.compare(b"a", b"B") < 0);
    assert!(table.compare(b"apple", b"Banana") < 0);
    assert!(table.compare(b"abc", b"ABD") < 0);
}
