// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
use super::*;

#[test]
fn counts_only_the_open_descriptors() {
    let open = [0, 2, 4];
    assert_eq!(count_open(6, |fd| open.contains(&fd)), 3);
}

#[test]
fn a_negative_limit_counts_nothing() {
    assert_eq!(count_open(-1, |_| true), 0);
}
