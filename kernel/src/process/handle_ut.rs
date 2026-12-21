// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! C17: the revocation lineage across a derived handle in another process.

use raven_abi::errno::Errno;
use raven_abi::types::Rights;
use raven_handles::HandleTable;

#[test]
fn revoked_mask_is_removed_from_a_derived_handle_in_another_process() {
    // Process A: a root capability and a duplicate.
    let mut first: HandleTable<u8> = HandleTable::new();
    let rights = Rights::READ.union(Rights::WRITE);
    let root = first.insert(0, rights.union(Rights::DUP)).expect("root");
    let derived = first.dup(root, rights).expect("dup");
    let lineage = first.lineage_node(derived).expect("lineage");

    // Process B: a handle derived through the transfer/attachment path, which uses
    // `insert_derived` exactly like handle_xfer/router/duplex/linux do.
    let mut second: HandleTable<u8> = HandleTable::new();
    let child = second.insert_derived(1, rights, &lineage).expect("derived");

    // Revoking on A must reach B (C17 transitivity).
    first
        .revoke_target(root, Rights::WRITE)
        .expect("revoke target");

    // The parent chain is the linearization point.
    assert_eq!(
        second.get(child, Rights::WRITE).err(),
        Some(Errno::EPERM),
        "C17: the parent chain must expose A's revoke in B"
    );

    first.close(root).unwrap();
    first.close(derived).unwrap();
    drop(lineage);
    assert_eq!(
        second.get(child, Rights::WRITE).err(),
        Some(Errno::EPERM),
        "C17: HANDLE_REVOKE must remove WRITE from the derived handle in another process"
    );
}
