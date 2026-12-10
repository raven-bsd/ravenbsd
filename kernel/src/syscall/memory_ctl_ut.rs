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
fn mapping_permission_uses_the_backing_open_rights() {
    let write = prot::WRITE as u8;
    let read = prot::READ as u8;
    // FreeBSD `vn_mmap`: a shared writable view is admitted only when the backing open carries
    // `FWRITE`, which the pager object represents as its WRITE right.
    assert!(
        memory_mapping_rights(read | write, true).contains(Rights::WRITE),
        "shared writable mapping requires WRITE on the backing object"
    );
    // A private writable view is copy-on-write: it must not need WRITE on the backing object.
    let private = memory_mapping_rights(read | write, false);
    assert!(
        !private.contains(Rights::WRITE),
        "private copy-on-write does not require WRITE on the backing object"
    );
    assert!(private.contains(Rights::MAP));
    assert!(
        !memory_mapping_rights(read, true).contains(Rights::WRITE),
        "a read-only shared mapping never requires WRITE"
    );
    assert!(
        memory_mapping_rights(read | prot::EXEC as u8, false).contains(Rights::EXEC),
        "EXEC stays a capability of the mapped object"
    );
    // Later protection follows the same split: a shared read-only view of a writable open may
    // gain WRITE, a read-only open may not, and a private view is always copy-on-write writable.
    assert_eq!(
        mapping_ceiling(read, true, false) & write,
        write,
        "shared mapping of a writable open can later gain WRITE"
    );
    assert_eq!(
        mapping_ceiling(read, false, false) & write,
        0,
        "shared mapping of a read-only open can never gain WRITE"
    );
    assert_eq!(
        mapping_ceiling(read, true, false) & write,
        write,
        "private copy-on-write can always gain WRITE"
    );
    assert_eq!(
        mapping_ceiling(read, false, true) & (prot::EXEC as u8),
        prot::EXEC as u8,
        "EXEC stays a capability of the mapped object"
    );
}

#[test]
fn replace_requires_a_page_range() {
    assert_eq!(validate_range(0x1000, 1), Err(Errno::EINVAL));
    assert_eq!(validate_range(0x1000, PAGE_SIZE), Ok(()));
}
