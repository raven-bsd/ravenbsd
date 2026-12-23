// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `ShellUnix` flag tests.

use super::*;
use raven_libc_abi::socket::SOCK_STREAM;

#[test]
fn stream_pair_is_always_kernel_nonblocking() {
    assert_eq!(duplex_flags(SOCK_STREAM), DUPLEX_O_NONBLOCK);
}

#[test]
fn datagram_pair_sets_the_message_mode_bit() {
    assert_eq!(
        duplex_flags(SOCK_DGRAM),
        DUPLEX_DATAGRAM | DUPLEX_O_NONBLOCK
    );
}

#[test]
fn seqpacket_pair_sets_the_message_mode_bit() {
    assert_eq!(
        duplex_flags(SOCK_SEQPACKET),
        DUPLEX_DATAGRAM | DUPLEX_O_NONBLOCK
    );
}
