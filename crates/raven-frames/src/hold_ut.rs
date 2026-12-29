// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for segmented frame pin and sharing counters.

use super::*;

fn with_holds<R>(specs: &[(u64, u64)], test: impl FnOnce(&mut HoldTable<'static>) -> R) -> R {
    let segments: Vec<HoldSegment<'static>> = specs
        .iter()
        .map(|(base, frames)| {
            let count = *frames as usize;
            let pins = Box::leak(vec![0u16; count].into_boxed_slice());
            let shares = Box::leak(vec![0u16; count].into_boxed_slice());
            let tables = Box::leak(vec![0u8; count].into_boxed_slice());
            HoldSegment {
                base_frame: *base,
                frame_count: *frames,
                pins,
                shares,
                tables,
            }
        })
        .collect();
    let segments = Box::leak(segments.into_boxed_slice());
    let mut table = HoldTable::new(segments).expect("hold table");
    test(&mut table)
}

fn physical(frame: u64) -> u64 {
    frame * PAGE_SIZE
}

#[test]
fn pin_and_unpin_cross_segments_without_held_page_scans() {
    let bases = [100u64, 70_000];
    with_holds(&[(bases[0], 4), (bases[1], 4)], |table| {
        let frames = [
            physical(bases[0] + 1),
            physical(bases[1] + 1),
            physical(bases[0] + 2),
            physical(bases[0] + 1),
        ];
        let mut batch = PinBatch {
            locks: 1,
            ..PinBatch::default()
        };
        assert!(table.pin(&frames, |frame| *frame, &mut batch));
        assert_eq!(batch.holds, 4);
        assert_eq!(batch.lookups, 4);
        assert_eq!(batch.compares, 0);
        assert!(batch.range_compares > 0);
        assert_eq!(table.pin_state(frames[0]), (2, false));
        assert_eq!(table.pin_state(frames[1]), (1, false));

        assert!(table.defer(frames[0]));
        let mut unpin = [frames[0]];
        let mut batch = PinBatch::default();
        assert_eq!(table.unpin(&mut unpin, |frame| *frame, &mut batch), 0);
        assert_eq!(table.pin_state(frames[0]), (1, true));
        assert_eq!(batch.releases, 1);
        assert_eq!(batch.lookups, 1);
        assert_eq!(batch.compares, 0);

        let mut rest = [frames[0], frames[1], frames[0]];
        let mut batch = PinBatch::default();
        let released = table.unpin(&mut rest, |frame| *frame, &mut batch);
        // The final pin on frames[0] is deferred; frames[1] is not, and the alias is compacted.
        assert_eq!(released, 1);
        assert_eq!(batch.releases, 2);
        assert_eq!(rest[0], frames[0]);
        assert_eq!(table.pin_state(frames[0]), (0, false));
        assert_eq!(table.pin_state(frames[1]), (0, false));
    });
}

#[test]
fn deferred_frees_compact_final_aliases_across_segments() {
    with_holds(&[(20, 8), (60, 8)], |table| {
        let [a, b, c] = [physical(21), physical(61), physical(22)];
        let mut frames = [a, b, c, b, a];
        let mut pin = PinBatch::default();
        assert!(table.pin(&frames, |frame| *frame, &mut pin));
        assert!(table.defer(b));
        assert!(table.defer(c));
        let mut unpin = PinBatch::default();
        let released = table.unpin(&mut frames, |frame| *frame, &mut unpin);
        assert_eq!(released, 2);
        assert_eq!(&frames[..2], &[c, b]);
        for frame in [a, b, c] {
            assert_eq!(table.pin_state(frame), (0, false));
        }
    });
}

#[test]
fn sharing_uses_physical_identity_across_segments_and_ignores_gaps() {
    with_holds(&[(100, 4), (1000, 4)], |table| {
        let first = physical(101);
        let second = physical(1001);
        assert!(!table.is_shared(first));
        assert!(table.share(first));
        assert_eq!(table.share_count(first), 2);
        assert!(table.share(first));
        assert_eq!(table.share_count(first), 3);
        assert!(table.share(second));
        assert_eq!(table.share_count(second), 2);
        assert!(table.is_shared(first));
        assert!(table.is_shared(second));
        table.release_shared(first);
        assert_eq!(table.share_count(first), 2);
        table.release_shared(first);
        assert_eq!(table.share_count(first), 0);
        assert!(!table.is_shared(first));
        assert_eq!(table.share_count(second), 2);
        table.release_shared(second);
        assert_eq!(table.share_count(second), 0);

        let gap = physical(500);
        assert!(!table.share(gap));
        assert!(!table.is_shared(gap));
        assert_eq!(table.share_count(gap), 0);
        table.release_shared(gap);
    });
}

#[test]
fn pin_and_share_are_independent_and_outside_frames_fail_closed() {
    with_holds(&[(100, 4), (200, 4)], |table| {
        let frame = physical(201);
        assert!(table.share(frame));
        assert!(table.pin(&[frame], |f| *f, &mut PinBatch::default()));
        assert!(table.is_shared(frame));
        assert!(table.defer(frame));
        let mut unpin = [frame];
        let mut batch = PinBatch::default();
        assert_eq!(table.unpin(&mut unpin, |f| *f, &mut batch), 1);
        assert_eq!(batch.releases, 1);
        assert!(table.is_shared(frame));
        table.release_shared(frame);
        assert!(!table.is_shared(frame));

        let outside = physical(300);
        let mut batch = PinBatch::default();
        assert!(!table.pin(&[outside], |f| *f, &mut batch));
        assert_eq!(table.pin_state(outside), (0, false));
        assert!(!table.defer(outside));
        assert!(!table.share(outside));
    });
}

#[test]
fn failed_cross_segment_pin_batch_leaves_every_counter_unchanged() {
    with_holds(&[(100, 4), (200, 4)], |table| {
        let inside = physical(101);
        let outside = physical(300);
        let mut batch = PinBatch::default();
        assert!(!table.pin(&[inside, outside], |f| *f, &mut batch));
        assert_eq!(table.pin_state(inside), (0, false));
        assert_eq!(table.pin_state(outside), (0, false));
        assert_eq!(batch.holds, 0);

        let limit = u64::from(PIN_COUNT_MASK);
        let mut pinned = 0u64;
        while pinned < limit - 1 {
            assert!(table.pin(&[inside], |f| *f, &mut PinBatch::default()));
            pinned += 1;
        }
        let other = physical(201);
        assert!(!table.pin(&[inside, other, inside], |f| *f, &mut PinBatch::default()));
        assert_eq!(table.pin_state(other), (0, false));
        assert_eq!(table.pin_state(inside), (PIN_COUNT_MASK - 1, false));
        while table.pin_state(inside).0 > 0 {
            let mut one = [inside];
            let mut batch = PinBatch::default();
            assert_eq!(table.unpin(&mut one, |f| *f, &mut batch), 0);
        }
    });
}

#[test]
fn physical_segment_lookup_has_bounded_logarithmic_comparisons() {
    let specs = [
        (1_000u64, 4),
        (2_000, 4),
        (3_000, 4),
        (4_000, 4),
        (5_000, 4),
        (6_000, 4),
        (7_000, 4),
        (8_000, 4),
    ];
    with_holds(&specs, |table| {
        let frame = physical(8_002);
        let mut batch = PinBatch::default();
        assert!(table.pin(&[frame], |f| *f, &mut batch));
        assert_eq!(batch.lookups, 1);
        assert_eq!(batch.compares, 0);
        // Validation and application each perform at most ceil(log2(segments)) probes.
        assert!(
            batch.range_compares <= 6,
            "comparisons {}",
            batch.range_compares
        );
        let mut unpin = [frame];
        let mut batch = PinBatch::default();
        assert_eq!(table.unpin(&mut unpin, |f| *f, &mut batch), 0);
        assert!(batch.range_compares <= 3);
    });
}
