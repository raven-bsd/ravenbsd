// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

// The public link_map pointer fields are compared through the table's stable storage.
#![allow(unsafe_code)]

use super::*;

#[test]
fn an_empty_table_has_no_entries() {
    assert_eq!(LinkMapTable::new().len(), 0);
    assert!(LinkMapTable::new().is_empty());
}

#[test]
fn add_and_get_round_trip() {
    let mut table = LinkMapTable::new();
    let index = table.add(ObjId(3), 0x1000, 0x2000, 0x3000).expect("add");
    let entry = table.get(index).expect("get");
    assert_eq!(entry.id, 3);
    assert_eq!(entry.l_addr, 0x1000);
    assert_eq!(entry.l_ld, 0x2000);
    assert_eq!(entry.l_name, 0x3000);
    assert_eq!(table.len(), 1);
}

#[test]
fn delete_removes_the_entry() {
    let mut table = LinkMapTable::new();
    let index = table.add(ObjId(1), 0, 0, 0).expect("add");
    assert!(table.delete(index));
    assert!(table.get(index).is_none());
    assert_eq!(table.len(), 0);
}

#[test]
fn add_uses_a_free_slot_after_delete() {
    let mut table = LinkMapTable::new();
    let first = table.add(ObjId(1), 0, 0, 0).expect("first");
    assert!(table.delete(first));
    let again = table.add(ObjId(2), 0, 0, 0).expect("second");
    assert_eq!(again, first);
}

#[test]
fn delete_id_removes_the_matching_object() {
    let mut table = LinkMapTable::new();
    let first = table.add(ObjId(4), 0, 0, 0).expect("first");
    let second = table.add(ObjId(9), 0, 0, 0).expect("second");
    assert!(table.delete_id(ObjId(4)));
    assert!(table.get(first).is_none());
    assert!(table.get(second).is_some());
    assert!(!table.delete_id(ObjId(4)));
}

#[test]
fn sync_fills_the_public_record_and_live_links() {
    let mut table = LinkMapTable::new();
    table.sync(&[
        LinkRecord {
            id: 0,
            addr: 0x400000,
            ld: 0x401000,
            name: 0x5000,
        },
        LinkRecord {
            id: 2,
            addr: 0x700000,
            ld: 0x701000,
            name: 0x6000,
        },
    ]);
    assert_eq!(table.len(), 2);
    let first = table.get(0).expect("first");
    assert_eq!(first.id, 0);
    assert_eq!(first.l_addr, 0x400000);
    assert_eq!(first.l_ld, 0x401000);
    assert_eq!(first.l_name, 0x5000);
    let first_ptr = table.find(ObjId(0)).expect("first pointer");
    let second_ptr = table.find(ObjId(2)).expect("second pointer");
    // SAFETY: both pointers address live entries of this table, and the table is not moved
    // while the test reads them.
    unsafe {
        assert!((*first_ptr).l_next == second_ptr);
        assert!((*first_ptr).l_prev.is_null());
        assert!((*second_ptr).l_prev == first_ptr);
        assert!((*second_ptr).l_next.is_null());
        assert_eq!((*first_ptr).l_next, second_ptr);
    }
}

#[test]
fn sync_drops_an_object_that_is_no_longer_live() {
    let mut table = LinkMapTable::new();
    table.sync(&[
        LinkRecord {
            id: 0,
            addr: 1,
            ld: 2,
            name: 3,
        },
        LinkRecord {
            id: 5,
            addr: 4,
            ld: 5,
            name: 6,
        },
    ]);
    assert!(table.find(ObjId(5)).is_some());
    table.sync(&[LinkRecord {
        id: 0,
        addr: 1,
        ld: 2,
        name: 3,
    }]);
    assert!(table.find(ObjId(5)).is_none());
    assert_eq!(table.len(), 1);
}
