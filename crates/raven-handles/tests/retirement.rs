// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Closing an arbitrarily deep chain on a bounded kernel stack.

use raven_abi::{errno::Errno, types::Rights};
use raven_handles::{HandleTable, LineageNode, live_lineage_nodes};

#[test]
fn closed_intermediates_preserve_revocation_and_retire_iteratively() {
    std::thread::Builder::new()
        .stack_size(64 * 1024)
        .spawn(|| {
            let baseline = live_lineage_nodes();
            let root = LineageNode::root(Rights::ALL).unwrap();
            let mut node = root.clone();
            for _ in 0..65536 {
                node = LineageNode::child(Rights::ALL, &node).unwrap();
            }
            let mut handles = HandleTable::new();
            let child = handles.insert_derived(7, Rights::READ, &node).unwrap();
            drop(node);
            root.revoke(Rights::READ.union(Rights::WRITE));
            drop(root);
            assert_eq!(handles.get(child, Rights::READ), Err(Errno::EPERM));
            assert_eq!(handles.get(child, Rights::WRITE), Err(Errno::EACCES));
            handles.close(child).unwrap();
            assert_eq!(live_lineage_nodes(), baseline);
        })
        .unwrap()
        .join()
        .unwrap();
}
