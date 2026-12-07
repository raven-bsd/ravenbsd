// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `auth_timeok` local-time tests: the same instant changes answer with `TZ`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::undocumented_unsafe_blocks
)]

use std::sync::Mutex;

use super::*;
use raven_libc_compat::login_cap::LoginCap;

static TZ_LOCK: Mutex<()> = Mutex::new(());

unsafe extern "C" {
    fn tzset();
}

fn set_tz(value: &str) {
    // SAFETY: the test holds TZ_LOCK, so no other test in this binary changes
    // the process environment concurrently.
    unsafe {
        std::env::set_var("TZ", value);
        tzset();
    }
}

#[test]
fn a_non_utc_zone_changes_the_auth_timeok_answer() {
    let _guard = TZ_LOCK.lock().unwrap();
    let previous = std::env::var("TZ").ok();
    let class = LoginCap::from_record(b"default", b"default:times.allow=Wk0900-1700:");
    let handle = Box::into_raw(Box::new(class)).cast::<c_void>();

    // 2026-12-09 09:00 UTC is Wednesday 09:00 UTC and 04:00 in EST5.
    set_tz("UTC");
    assert_eq!(unsafe { auth_timeok(handle, 1_796_806_800) }, 1);
    set_tz("EST5");
    assert_eq!(unsafe { auth_timeok(handle, 1_796_806_800) }, 0);

    // SAFETY: the handle came from `Box::into_raw` above and is released once.
    unsafe { crate::compat::login_close::login_close(handle) };
    match previous {
        Some(value) => set_tz(&value),
        None => {
            // SAFETY: the test still holds TZ_LOCK.
            unsafe { std::env::remove_var("TZ") };
        }
    }
}

#[test]
fn the_donor_zero_and_minus_one_are_no_check() {
    let _guard = TZ_LOCK.lock().unwrap();
    let class = LoginCap::from_record(b"default", b"default:times.allow=Wk0900-1700:");
    let handle = Box::into_raw(Box::new(class)).cast::<c_void>();
    assert_eq!(unsafe { auth_timeok(handle, 0) }, 1);
    assert_eq!(unsafe { auth_timeok(handle, -1) }, 1);
    // SAFETY: the handle came from `Box::into_raw` above and is released once.
    unsafe { crate::compat::login_close::login_close(handle) };
}
