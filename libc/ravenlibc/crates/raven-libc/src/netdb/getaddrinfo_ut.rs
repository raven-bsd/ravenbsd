// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Tests for the fallible addrinfo node+address block size.

use super::*;

#[test]
fn a_node_block_holds_the_node_and_one_sockaddr() {
    let length = 28usize;
    let size = node_size(length).expect("fits");
    assert_eq!(size, core::mem::size_of::<AddrInfo>() + length);
    assert!(size > core::mem::size_of::<AddrInfo>());
}

#[test]
fn a_node_block_rejects_a_size_overflow() {
    assert_eq!(node_size(usize::MAX), None);
}

#[test]
fn the_public_node_layout_starts_with_the_addrinfo_record() {
    assert_eq!(core::mem::size_of::<AddrInfo>(), 48);
    assert_eq!(core::mem::align_of::<AddrInfo>(), 8);
}
