// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `getipnodebyname`/`freehostent` literal-address cases (FreeBSD `name6.c`).

#![allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]

use super::*;

#[test]
fn a_literal_ipv4_address_is_copied_and_freed() {
    let mut error = 0;
    let name = b"127.0.0.1\0";
    // SAFETY: the name is NUL terminated and `error` is writable.
    let record = unsafe { getipnodebyname(name.as_ptr().cast(), AF_INET, 0, &mut error) };
    assert!(!record.is_null());
    // SAFETY: the returned record is the single allocation.
    let host = unsafe { &*record };
    assert_eq!(host.h_addrtype, AF_INET);
    assert_eq!(host.h_length, 4);
    // SAFETY: `h_addr_list` points at the copied address list.
    let address = unsafe { *host.h_addr_list };
    assert!(!address.is_null());
    // SAFETY: the IPv4 address is four bytes.
    let bytes = unsafe { core::slice::from_raw_parts(address.cast::<u8>(), 4) };
    assert_eq!(bytes, &[127, 0, 0, 1]);
    // SAFETY: the record came from `getipnodebyname`.
    unsafe { crate::netdb::freehostent::freehostent(record) };
}

#[test]
fn an_unknown_family_is_no_recovery_and_null() {
    let mut error = 0;
    let name = b"127.0.0.1\0";
    // SAFETY: the name is NUL terminated and `error` is writable.
    let record = unsafe { getipnodebyname(name.as_ptr().cast(), 999, 0, &mut error) };
    assert!(record.is_null());
    assert_eq!(error, NO_RECOVERY);
}

#[test]
fn a_literal_ipv6_address_is_copied() {
    let mut error = 0;
    let name = b"::1\0";
    // SAFETY: the name is NUL terminated and `error` is writable.
    let record = unsafe { getipnodebyname(name.as_ptr().cast(), AF_INET6, 0, &mut error) };
    assert!(!record.is_null());
    // SAFETY: the returned record is the single allocation.
    let host = unsafe { &*record };
    assert_eq!(host.h_addrtype, AF_INET6);
    assert_eq!(host.h_length, 16);
    // SAFETY: the record came from `getipnodebyname`.
    unsafe { crate::netdb::freehostent::freehostent(record) };
}
