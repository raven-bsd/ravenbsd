// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{CaptureCpuStats, CaptureInfo, CaptureRecord, INFO_BYTES, RECORD_BYTES};
use crate::ring::{Record, Ring};

const GOLDEN: [u8; RECORD_BYTES] = [
    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26,
    27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 0, 0, 0, 0, 0, 0, 0, 0, 49, 50, 51, 52,
    53, 54, 55, 56, 0, 0, 0, 0, 0, 0, 0, 0, 65, 66, 67, 68, 0, 0, 0, 0, 73, 74, 75, 76, 17, 0, 0,
    0, 5, 0, 2, 0, 2, 1, 0, 0,
];

fn syscall_return() -> CaptureRecord {
    CaptureRecord {
        seq: 0x0807_0605_0403_0201,
        ns: 0x100f_0e0d_0c0b_0a09,
        root: 0x1817_1615_1413_1211,
        id: 0x201f_1e1d_1c1b_1a19,
        parent: 0x2827_2625_2423_2221,
        pid: 0x3837_3635_3433_3231,
        tid: 0x4443_4241,
        op: 0x4c4b_4a49,
        status: 17,
        cpu: 5,
        kind: 2,
        parent_kind: 2,
        role: 1,
        ..CaptureRecord::default()
    }
}

#[test]
fn v1_layout_matches_the_independent_golden_bytes() {
    assert_eq!(syscall_return().encode(), GOLDEN);
    assert_eq!(CaptureRecord::decode(&GOLDEN), Some(syscall_return()));
}

#[test]
fn known_record_does_not_make_invalid_encodings_acceptable() {
    assert!(CaptureRecord::decode(&GOLDEN).is_some());
    assert!(CaptureRecord::decode(&GOLDEN[..87]).is_none());
    let mut bad = GOLDEN;
    bad[82] = 20;
    assert!(CaptureRecord::decode(&bad).is_none());
    bad = GOLDEN;
    bad[84] = 0;
    assert!(CaptureRecord::decode(&bad).is_none());
    bad = GOLDEN;
    bad[87] = 1;
    assert!(CaptureRecord::decode(&bad).is_none());
}

#[test]
fn v1_reuses_the_same_fifo_slots_and_preserves_every_field() {
    let event = syscall_return();
    let ring = Ring::<2>::new();
    let second = CaptureRecord {
        ns: 123,
        seq: event.seq + 1,
        ..event
    };
    assert_eq!(core::mem::size_of::<Record>(), 136);
    assert!(ring.push(event.pack_slot()));
    assert!(ring.push(second.pack_slot()));
    assert!(!ring.push(second.pack_slot()));
    assert_eq!(ring.pop().and_then(CaptureRecord::unpack_slot), Some(event));
    assert_eq!(
        ring.pop().and_then(CaptureRecord::unpack_slot),
        Some(second)
    );
    assert_eq!(ring.stats().dropped, 1);
}

fn sealed_status() -> CaptureInfo {
    let mut cpus = [CaptureCpuStats::default(); 8];
    cpus[0] = CaptureCpuStats {
        pushed: 7,
        popped: 5,
        dropped_full: 2,
    };
    cpus[7] = CaptureCpuStats {
        pushed: 3,
        popped: 3,
        dropped_full: 1,
    };
    CaptureInfo {
        state: 2,
        generation: 3,
        start_ns: 5,
        deadline_ns: 7,
        cut_ns: 6,
        sample_ns: 9,
        attempts: 17,
        unsupported_cpu: 4,
        copy_lost: 1,
        coverage_miss: 11,
        pending: 2,
        cpus,
    }
}

#[test]
fn sealed_info_wire_offsets_and_counter_accounting() {
    let info = sealed_status();
    let mut golden = [0; INFO_BYTES];
    for (offset, value) in [
        (0, 0x0000_0002_0000_0001_u64),
        (8, 3),
        (16, 5),
        (24, 7),
        (32, 6),
        (40, 9),
        (48, 17),
        (56, 4),
        (64, 1),
        (72, 11),
        (80, 2),
        (88, 7),
        (96, 5),
        (104, 2),
        (256, 3),
        (264, 3),
        (272, 1),
    ] {
        golden[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }
    assert_eq!(info.encode(), golden);
    assert_eq!(CaptureInfo::decode(&golden), Some(info));
    assert!(CaptureInfo::decode(&golden[..279]).is_none());
    for offset in [0, 4, 15, 32, 48, 64, 80, 96] {
        let mut bad = golden;
        bad[offset] = 0xff;
        assert!(CaptureInfo::decode(&bad).is_none(), "{offset}");
    }
}

#[test]
fn armed_info_counters_are_provisional() {
    let info = CaptureInfo {
        state: 1,
        cut_ns: 0,
        attempts: 18,
        ..sealed_status()
    };
    assert_eq!(CaptureInfo::decode(&info.encode()), Some(info));
}
