// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Engine-local checks for the operation encoding and the state words.

use super::*;

#[test]
fn operation_codes_fit_below_the_stream_flag() {
    for operation in [OP_READ, OP_WRITE, OP_SYNC, OP_DSYNC] {
        assert_eq!(operation & STREAM_FLAG, 0);
    }
    assert_eq!(OP_READ, 0);
    assert_eq!(OP_WRITE, 1);
    assert_eq!(OP_SYNC, 2);
    assert_eq!(OP_DSYNC, 3);
}

#[test]
fn state_words_are_distinct_and_do_not_alias_an_operation() {
    assert_ne!(STATE_QUEUED, STATE_RUNNING);
    assert_ne!(STATE_RUNNING, STATE_CANCEL);
    assert_ne!(STATE_QUEUED, STATE_CANCEL);
    for state in [STATE_QUEUED, STATE_RUNNING, STATE_CANCEL] {
        assert_eq!(state & STREAM_FLAG, 0);
    }
}

#[test]
fn errno_conversion_preserves_the_native_number() {
    assert_eq!(number(aio::EINPROGRESS), i32::from(aio::EINPROGRESS.0));
    assert_eq!(number(aio::ECANCELED), i32::from(aio::ECANCELED.0));
    assert_eq!(number(aio::EAGAIN), i32::from(aio::EAGAIN.0));
}
