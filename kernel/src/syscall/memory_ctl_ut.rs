// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the memory-control replacement admission contract.

use super::*;

#[test]
fn replace_validates_before_commit() {
    let page = PAGE_SIZE;
    // A same-size replacement releases the range it overwrites: admission is against the net
    // footprint, so the old reservation is not counted together with the new mapping.
    assert_eq!(
        replacement_admission(true, 2 * page, 2 * page, 2 * page),
        Ok(())
    );
    // Growth beyond the limit is refused before the commit.
    assert_eq!(
        replacement_admission(true, 2 * page, 2 * page, 3 * page),
        Err(Errno::ENOMEM)
    );
    // A real or partial target is refused with EEXIST before any unmap.
    assert_eq!(
        replacement_admission(false, u64::MAX, 0, page),
        Err(Errno::EEXIST)
    );
}

#[test]
fn replace_requires_a_page_range() {
    assert_eq!(validate_range(0x1000, 1), Err(Errno::EINVAL));
    assert_eq!(validate_range(0x1000, PAGE_SIZE), Ok(()));
}
