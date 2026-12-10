// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
use super::*;

use raven_libc_abi::signal::{SIGEV_NONE, SIGEV_SIGNAL, SIGEV_THREAD_ID};

#[test]
fn notify_accepts_none_and_a_valid_signal_and_refuses_the_rest() {
    assert!(validate_notify(SIGEV_NONE, 0).is_ok());
    assert!(validate_notify(SIGEV_SIGNAL, 30).is_ok());
    assert!(validate_notify(SIGEV_SIGNAL, 64).is_ok());
    assert_eq!(validate_notify(SIGEV_SIGNAL, 0), Err(EINVAL));
    assert_eq!(validate_notify(SIGEV_SIGNAL, 65), Err(EINVAL));
    assert_eq!(validate_notify(SIGEV_SIGNAL, 32), Err(EINVAL));
    assert_eq!(validate_notify(SIGEV_THREAD_ID, 30), Err(EINVAL));
    assert_eq!(validate_notify(99, 30), Err(EINVAL));
}

#[test]
fn valid_names_are_accepted() {
    assert!(validate_name(b"/work").is_ok());
    assert!(validate_name(b"/a-b_c.1").is_ok());
    let longest = [b'a'; NAME_MAX];
    let mut name = [b'/'; NAME_MAX + 1];
    name[1..].copy_from_slice(&longest);
    assert!(validate_name(&name).is_ok());
}

#[test]
fn malformed_names_are_rejected() {
    assert_eq!(validate_name(b""), Err(EINVAL));
    assert_eq!(validate_name(b"work"), Err(EINVAL));
    assert_eq!(validate_name(b"/"), Err(EINVAL));
    assert_eq!(validate_name(b"/."), Err(EINVAL));
    assert_eq!(validate_name(b"/.."), Err(EINVAL));
    assert_eq!(validate_name(b"/a/b"), Err(EINVAL));
    let too_long = [b'a'; NAME_MAX + 1];
    let mut name = [b'/'; NAME_MAX + 2];
    name[1..].copy_from_slice(&too_long);
    assert_eq!(validate_name(&name), Err(ENAMETOOLONG));
}

#[test]
fn flags_are_bounded_to_nonblock() {
    assert_eq!(O_NONBLOCK, 0x4);
    assert!(validate_flags(0).is_ok());
    assert!(validate_flags(O_NONBLOCK).is_ok());
    assert_eq!(validate_flags(1), Err(EINVAL));
    assert_eq!(validate_flags(O_NONBLOCK | 2), Err(EINVAL));
}

#[test]
fn creation_attributes_use_the_donor_bounds() {
    assert!(validate_create_attr(1, 1).is_ok());
    assert!(validate_create_attr(DEFAULT_MAXMSG, DEFAULT_MSGSIZE).is_ok());
    assert!(validate_create_attr(MQ_MAXMSG, MQ_MSGSIZE).is_ok());
    assert_eq!(validate_create_attr(0, 64), Err(EINVAL));
    assert_eq!(validate_create_attr(-1, 64), Err(EINVAL));
    assert_eq!(validate_create_attr(MQ_MAXMSG + 1, 64), Err(EINVAL));
    assert_eq!(validate_create_attr(4, 0), Err(EINVAL));
    assert_eq!(validate_create_attr(4, -1), Err(EINVAL));
    assert_eq!(validate_create_attr(4, MQ_MSGSIZE + 1), Err(EINVAL));
}

#[test]
fn send_checks_priority_before_size() {
    assert!(validate_send(0, 8, 8).is_ok());
    assert!(validate_send(MQ_PRIO_MAX - 1, 0, 8).is_ok());
    assert_eq!(validate_send(MQ_PRIO_MAX, 8, 8), Err(EINVAL));
    assert_eq!(validate_send(MQ_PRIO_MAX, 9, 8), Err(EINVAL));
    assert_eq!(validate_send(1, 9, 8), Err(EMSGSIZE));
}

#[test]
fn receive_needs_a_full_message_buffer() {
    assert!(validate_receive_length(8, 8).is_ok());
    assert!(validate_receive_length(9, 8).is_ok());
    assert_eq!(validate_receive_length(7, 8), Err(EMSGSIZE));
    assert_eq!(validate_receive_length(0, 1), Err(EMSGSIZE));
}
