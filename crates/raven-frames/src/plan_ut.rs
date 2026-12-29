// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for runtime physical-memory planning.

use super::*;

const ORDERS: usize = 18;
const MIB: u64 = 1024 * 1024;

fn run(base_frame: u64, frame_count: u64, reserved: bool) -> Run {
    Run {
        base_frame,
        frame_count,
        reserved,
    }
}

fn single_memory(bytes_per_mib: u64) -> Run {
    run(0x100, bytes_per_mib * MIB / PAGE_SIZE, false)
}

fn check_metadata_range(runs: &[Run], start: u64, bytes: u64) -> (u64, u64) {
    let end = start.checked_add(bytes).expect("metadata range ends");
    let mut found = false;
    for run in runs {
        if run.reserved || run.frame_count <= 1 {
            continue;
        }
        let run_start = run.base_frame * PAGE_SIZE;
        let run_end = (run.base_frame + run.frame_count) * PAGE_SIZE;
        if run_start <= start && end <= run_end {
            found = true;
            break;
        }
    }
    assert!(
        found,
        "metadata range {start:#x}..{end:#x} outside usable runs"
    );
    (start, end)
}

fn verify_layout(runs: &[Run], planned: &Plan) {
    let max_zone = planned.zone_max_frames;
    assert!(max_zone.is_power_of_two());
    assert!(max_zone <= max_zone_frames::<ORDERS>());
    let mut metadata_ranges = Vec::new();
    let summary = walk_metadata_layout::<ORDERS>(
        runs,
        planned.metadata_frames,
        planned.zone_max_frames,
        |allocation| {
            metadata_ranges.push(check_metadata_range(
                runs,
                allocation.physical,
                allocation.bytes,
            ));
            true
        },
    )
    .expect("shared metadata placement");
    assert_eq!(summary.managed, planned.managed_frames);
    assert_eq!(summary.reserved, planned.reserved_frames);
    assert_eq!(summary.zones, planned.zone_count);
    assert_eq!(summary.header_bytes, planned.header_bytes);
    assert_eq!(summary.lowest, planned.lowest_managed_frame);
    assert_eq!(summary.highest, planned.highest_managed_frame);

    let mut managed = 0u64;
    let mut reserved = 0u64;
    let mut managed_ranges = Vec::new();
    let mut managed_byte_ranges = Vec::new();
    for (index, run) in runs.iter().enumerate() {
        let Some(managed_run) = managed_run(planned, runs, index) else {
            continue;
        };
        assert!(managed_run.frame_count > 0);
        if managed_run.reserved {
            assert!(!run.reserved || managed_run.frame_count == run.frame_count);
            reserved += managed_run.frame_count;
        }
        managed += managed_run.frame_count;
        managed_ranges.push((
            managed_run.base_frame,
            managed_run.base_frame + managed_run.frame_count,
        ));
        managed_byte_ranges.push((
            managed_run.base_frame * PAGE_SIZE,
            (managed_run.base_frame + managed_run.frame_count) * PAGE_SIZE,
        ));
    }
    assert_eq!(managed, planned.managed_frames);
    assert_eq!(reserved, planned.reserved_frames);
    assert_eq!(
        planned.eligible_frames,
        planned.managed_frames + planned.metadata_frames
    );
    assert_eq!(
        planned.lowest_managed_frame,
        managed_ranges.first().map(|range| range.0)
    );
    assert_eq!(
        planned.highest_managed_frame,
        managed_ranges.last().map(|range| range.1 - 1)
    );
    for window in managed_ranges.windows(2) {
        assert!(window[0].1 <= window[1].0);
    }
    for (metadata_start, metadata_end) in metadata_ranges {
        for (managed_start, managed_end) in &managed_byte_ranges {
            assert!(
                metadata_end <= *managed_start || *managed_end <= metadata_start,
                "allocator metadata {metadata_start:#x}..{metadata_end:#x} overlaps managed memory {managed_start:#x}..{managed_end:#x}"
            );
        }
    }
    for index in 0..runs.len() {
        if runs[index].reserved
            && let Some(managed_run) = managed_run(planned, runs, index)
        {
            assert_eq!(managed_run.frame_count, runs[index].frame_count);
            assert_eq!(
                backing_pages_for_run(runs, planned.metadata_frames, index),
                Some(0)
            );
        }
    }
}

#[test]
fn capacities_through_128_gib_use_exact_frames_without_padding() {
    for mib in [
        128u64, 256, 512, 948, 1024, 2048, 4096, 8192, 16384, 32768, 65536, 131072,
    ] {
        let runs = [single_memory(mib)];
        let planned = plan::<ORDERS>(&runs).expect("plan");
        assert_eq!(planned.eligible_frames, mib * MIB / PAGE_SIZE);
        verify_layout(&runs, &planned);
        // The per-frame table-ownership byte adds roughly one aligned metadata frame at 128 MiB;
        // keep the total descriptor/counter/state overhead below 0.33% of eligible frames.
        assert!(
            planned.metadata_frames * 10_000 <= planned.eligible_frames * 33,
            "{mib} MiB metadata unexpectedly large: {} frames",
            planned.metadata_frames
        );
    }
}

#[test]
fn large_non_power_of_two_capacities_manage_frames_beyond_the_old_ceiling() {
    for mib in [948u64, 1024] {
        let runs = [single_memory(mib)];
        let planned = plan::<ORDERS>(&runs).expect("plan");
        assert!(planned.managed_frames > 131_072);
        assert_eq!(
            planned.managed_frames,
            planned.eligible_frames - planned.metadata_frames
        );
        assert!(planned.highest_managed_frame.expect("highest") > 131_072);
        verify_layout(&runs, &planned);
    }
}

#[test]
fn sparse_banks_do_not_allocate_metadata_for_the_hole() {
    let first = run(0x100, 256 * MIB / PAGE_SIZE, false);
    let second = run(1 << 25, 256 * MIB / PAGE_SIZE, false);
    let runs = [first, second];
    let planned = plan::<ORDERS>(&runs).expect("sparse plan");
    assert_eq!(planned.eligible_frames, 512 * MIB / PAGE_SIZE);
    assert_eq!(
        planned.managed_frames + planned.metadata_frames,
        planned.eligible_frames
    );
    assert!(planned.metadata_frames < 1024);
    assert_eq!(planned.lowest_managed_frame, Some(0x100));
    assert!(planned.highest_managed_frame.expect("highest") >= 1 << 25);
    verify_layout(&runs, &planned);
}

#[test]
fn reserved_reclaimable_runs_never_supply_metadata_storage() {
    let free = run(0x100, 128 * MIB / PAGE_SIZE, false);
    let reclaim = run(0x100 + 128 * MIB / PAGE_SIZE, 16 * MIB / PAGE_SIZE, true);
    let runs = [free, reclaim];
    let planned = plan::<ORDERS>(&runs).expect("plan");
    let reserved_run = managed_run(&planned, &runs, 1).expect("reserved run");
    assert!(reserved_run.reserved);
    assert_eq!(planned.reserved_frames, reserved_run.frame_count);
    assert_eq!(
        backing_pages_for_run(&runs, planned.metadata_frames, 1),
        Some(0)
    );
    verify_layout(&runs, &planned);

    let mut cursor = MetadataCursor::new(&runs, planned.metadata_frames);
    let header = cursor.allocate(planned.header_bytes, 16).expect("header");
    let (_, header_end) = check_metadata_range(&runs, header, planned.header_bytes);
    let reserved_start = reclaim.base_frame * PAGE_SIZE;
    assert!(header_end <= reserved_start);
}

#[test]
fn gaps_between_runs_are_never_managed_and_tiny_runs_share_metadata() {
    let runs = [
        run(10, 1, false),
        run(64, 64, false),
        run(200, 64, false),
        run(400, 32, true),
    ];
    let planned = plan::<ORDERS>(&runs).expect("gapped plan");
    let mut ranges = Vec::new();
    let mut managed_frames = Vec::new();
    for index in 0..runs.len() {
        if let Some(managed_run) = managed_run(&planned, &runs, index) {
            ranges.push((
                managed_run.base_frame,
                managed_run.base_frame + managed_run.frame_count,
            ));
            for frame in managed_run.base_frame..managed_run.base_frame + managed_run.frame_count {
                managed_frames.push(frame);
            }
        }
    }
    assert!(
        managed_frames.contains(&10),
        "single-frame run shares backing"
    );
    assert!(!managed_frames.iter().any(|frame| (11..64).contains(frame)));
    assert!(
        !managed_frames
            .iter()
            .any(|frame| (128..200).contains(frame))
    );
    assert!(
        !managed_frames
            .iter()
            .any(|frame| (264..400).contains(frame))
    );
    assert!(ranges.iter().all(|(start, end)| {
        runs.iter()
            .any(|run| run.base_frame <= *start && *end <= run.base_frame + run.frame_count)
    }));
    verify_layout(&runs, &planned);
}

#[test]
fn allocator_metadata_is_removed_from_the_managed_prefix() {
    let run = single_memory(128);
    let runs = [run];
    let planned = plan::<ORDERS>(&runs).expect("plan");
    let managed_run = managed_run(&planned, &runs, 0).expect("managed run");
    assert_eq!(
        managed_run.frame_count + planned.metadata_frames,
        run.frame_count
    );
    let tail_frame = managed_run.base_frame + managed_run.frame_count;
    let tail_start = tail_frame * PAGE_SIZE;
    let tail_bytes = planned.metadata_frames * PAGE_SIZE;
    assert_eq!(
        tail_start + tail_bytes,
        (run.base_frame + run.frame_count) * PAGE_SIZE
    );

    let mut cursor = MetadataCursor::new(&runs, planned.metadata_frames);
    let header = cursor.allocate(planned.header_bytes, 16).expect("header");
    let (_, header_end) = check_metadata_range(&runs, header, planned.header_bytes);
    assert!(header >= tail_start && header_end <= tail_start + tail_bytes);
    verify_layout(&runs, &planned);
}

#[test]
fn tiny_and_invalid_runs_report_typed_errors() {
    assert_eq!(plan::<ORDERS>(&[]), Err(PlanError::Empty));
    assert_eq!(
        plan::<ORDERS>(&[run(4, 1, false)]),
        Err(PlanError::NoMetadataSpace)
    );
    assert_eq!(
        plan::<ORDERS>(&[run(u64::MAX - 4, 16, false)]),
        Err(PlanError::Overflow)
    );
    assert_eq!(
        plan::<ORDERS>(&[run(100, 16, false), run(108, 16, false)]),
        Err(PlanError::InvalidRuns)
    );
}

#[test]
fn interleaved_usable_reclaimable_acpi_and_reserved_regions_preserve_protection() {
    let usable_a = run(0x100, 96 * MIB / PAGE_SIZE, false);
    let loader = run(
        usable_a.base_frame + usable_a.frame_count,
        16 * MIB / PAGE_SIZE,
        true,
    );
    let acpi = run(
        loader.base_frame + loader.frame_count,
        8 * MIB / PAGE_SIZE,
        true,
    );
    let reserved_base = acpi.base_frame + acpi.frame_count;
    let reserved_frames = 32 * MIB / PAGE_SIZE;
    let usable_b = run(
        reserved_base + reserved_frames,
        128 * MIB / PAGE_SIZE,
        false,
    );

    let mut runs = [Run {
        base_frame: 0,
        frame_count: 0,
        reserved: false,
    }; 16];
    let mut count = 0usize;
    for (base, frames, class) in [
        (
            usable_a.base_frame,
            usable_a.frame_count,
            Some(RegionClass::Usable),
        ),
        (
            loader.base_frame,
            loader.frame_count,
            Some(RegionClass::Reclaimable),
        ),
        (
            acpi.base_frame,
            acpi.frame_count,
            Some(RegionClass::Reclaimable),
        ),
        (reserved_base, reserved_frames, None),
        (
            usable_b.base_frame,
            usable_b.frame_count,
            Some(RegionClass::Usable),
        ),
    ] {
        append_run(&mut runs, &mut count, base, frames, class).expect("append run");
    }
    let runs = &runs[..count];
    assert_eq!(count, 3);
    assert_eq!(
        runs[1],
        Run {
            base_frame: loader.base_frame,
            frame_count: loader.frame_count + acpi.frame_count,
            reserved: true,
        }
    );
    assert_eq!(runs[2], usable_b);

    let planned = plan::<ORDERS>(runs).expect("interleaved plan");
    assert_eq!(
        planned.eligible_frames,
        usable_a.frame_count + loader.frame_count + acpi.frame_count + usable_b.frame_count
    );
    assert_eq!(
        planned.reserved_frames,
        loader.frame_count + acpi.frame_count
    );
    verify_layout(runs, &planned);

    let mut cursor = MetadataCursor::new(runs, planned.metadata_frames);
    let header = cursor.allocate(planned.header_bytes, 16).expect("header");
    let mut metadata_ranges = vec![check_metadata_range(runs, header, planned.header_bytes)];
    for index in 0..runs.len() {
        let Some(managed) = managed_run(&planned, runs, index) else {
            continue;
        };
        let mut remaining = managed.frame_count;
        while remaining > 0 {
            let frames = chunk_frames_with_limit(remaining, planned.zone_max_frames);
            let descriptors = frames * core::mem::size_of::<Block>() as u64;
            let descriptor = cursor
                .allocate(descriptors, core::mem::align_of::<Block>() as u64)
                .expect("descriptor");
            metadata_ranges.push(check_metadata_range(runs, descriptor, descriptors));
            let holds = frames * 2 * core::mem::size_of::<u16>() as u64;
            let hold = cursor
                .allocate(holds, core::mem::align_of::<u16>() as u64)
                .expect("holds");
            metadata_ranges.push(check_metadata_range(runs, hold, holds));
            remaining -= frames;
        }
    }
    let protected_prefix = loader.base_frame * PAGE_SIZE;
    let protected_end = usable_b.base_frame * PAGE_SIZE;
    for (start, end) in metadata_ranges {
        assert!(
            end <= protected_prefix || start >= protected_end,
            "metadata used a protected or reclaimable range: {start:#x}..{end:#x}"
        );
    }
    assert_eq!(
        managed_run(&planned, runs, 1)
            .expect("loader and ACPI run")
            .frame_count,
        loader.frame_count + acpi.frame_count
    );
    assert_eq!(
        backing_pages_for_run(runs, planned.metadata_frames, 1),
        Some(0)
    );
}

#[test]
fn fragmented_usable_memory_supports_a_large_reclaimable_run() {
    let mut runs = Vec::new();
    for index in 0..100u64 {
        runs.push(run(0x100 + index * 0x20, 16, false));
    }
    let reclaim = run(1 << 20, 512 * MIB / PAGE_SIZE, true);
    runs.push(reclaim);

    let planned = plan::<ORDERS>(&runs).expect("fragmented usable memory must host metadata");
    assert_eq!(planned.eligible_frames, 100 * 16 + reclaim.frame_count);
    assert_eq!(planned.reserved_frames, reclaim.frame_count);
    assert_eq!(
        planned.managed_frames + planned.metadata_frames,
        planned.eligible_frames
    );
    assert!(planned.metadata_frames <= 100 * 15);
    assert!(planned.zone_count > 100);
    assert!(planned.zone_max_frames < max_zone_frames::<ORDERS>());

    let reclaim_storage = managed_run(&planned, &runs, 100).expect("reclaim run");
    assert_eq!(reclaim_storage.frame_count, reclaim.frame_count);
    assert!(reclaim_storage.reserved);
    assert_eq!(
        backing_pages_for_run(&runs, planned.metadata_frames, 100),
        Some(0)
    );
    verify_layout(&runs, &planned);
}

#[test]
fn insufficient_usable_ram_fails_without_using_reclaimable_regions() {
    let tiny_usable = run(0x100, 1, false);
    let loader = run(0x200, 64 * MIB / PAGE_SIZE, true);
    let acpi = run(
        loader.base_frame + loader.frame_count,
        64 * MIB / PAGE_SIZE,
        true,
    );
    assert_eq!(
        plan::<ORDERS>(&[tiny_usable, loader, acpi]),
        Err(PlanError::NoMetadataSpace)
    );

    let small_usable = run(0x100, 128, false);
    let huge_loader = run(0x400, 512 * MIB / PAGE_SIZE, true);
    assert_eq!(
        plan::<ORDERS>(&[small_usable, huge_loader]),
        Err(PlanError::NoMetadataSpace)
    );

    let huge_acpi = run(
        huge_loader.base_frame + huge_loader.frame_count,
        64 * MIB / PAGE_SIZE,
        true,
    );
    let mut runs = [Run {
        base_frame: 0,
        frame_count: 0,
        reserved: false,
    }; 4];
    let mut count = 0usize;
    append_run(
        &mut runs,
        &mut count,
        huge_loader.base_frame,
        huge_loader.frame_count,
        Some(RegionClass::Reclaimable),
    )
    .expect("loader classification");
    assert_eq!(count, 1);
    assert_eq!(
        runs[0].base_frame + runs[0].frame_count,
        huge_acpi.base_frame,
        "loader end must meet ACPI base: {:?} {:?}",
        runs[0],
        huge_acpi
    );
    assert!(runs[0].reserved);
    append_run(
        &mut runs,
        &mut count,
        huge_acpi.base_frame,
        huge_acpi.frame_count,
        Some(RegionClass::Reclaimable),
    )
    .expect("acpi classification");
    assert_eq!(
        count, 1,
        "adjacent reclaimable kinds merge into one reserved run"
    );
    assert!(runs[0].reserved);
    assert_eq!(
        runs[0].frame_count,
        huge_loader.frame_count + huge_acpi.frame_count
    );
    assert_eq!(
        plan::<ORDERS>(&runs[..count]),
        Err(PlanError::NoMetadataSpace)
    );
}

#[test]
fn chunk_helpers_cover_exact_power_boundaries() {
    let max = max_zone_frames::<ORDERS>();
    assert_eq!(max, 131_072);
    assert_eq!(chunk_count(0, max), 0);
    assert_eq!(chunk_count(max, max), 1);
    assert_eq!(chunk_count(max + 1, max), 2);
    assert_eq!(chunk_count(2 * max + 0x8000, max), 3);
    assert_eq!(chunk_frames::<ORDERS>(max), max);
    assert_eq!(chunk_frames::<ORDERS>(max - 1), 0x10000);
    assert_eq!(chunk_frames::<ORDERS>(1), 1);
    assert_eq!(chunk_frames_with_limit(100, 16), 16);
    assert_eq!(chunk_frames_with_limit(15, 16), 8);
    assert_eq!(chunk_frames_with_limit(0, 16), 0);
    assert_eq!(align_up(1, 1), Some(1));
    assert_eq!(align_up(1, 4), Some(4));
    assert_eq!(align_up(u64::MAX, 4), None);
    assert_eq!(align_up(4, 3), None);
}

#[test]
fn fragmented_map_plan_guarantees_actual_five_byte_metadata_placement() {
    let runs = [
        run(4096, 59, false),
        run(8192, 59, false),
        run(16384, 32768, true),
    ];
    let planned = plan::<ORDERS>(&runs).expect("fragmented plan");
    assert_eq!(planned.eligible_frames, 32886);
    assert!(planned.zone_max_frames <= 4096);
    assert_eq!(
        planned.managed_frames + planned.metadata_frames,
        planned.eligible_frames
    );
    let summary = walk_metadata_layout::<ORDERS>(
        &runs,
        planned.metadata_frames,
        planned.zone_max_frames,
        |_| true,
    )
    .expect("shared layout must fit the planned backing");
    assert_eq!(summary.managed, planned.managed_frames);
    assert_eq!(summary.reserved, planned.reserved_frames);
    assert_eq!(summary.zones, planned.zone_count);
    assert_eq!(summary.header_bytes, planned.header_bytes);

    // Replay the bootstrap sequence exactly: header, descriptor array per zone, then one combined
    // allocation holding both u16 counter arrays and the per-frame table-state byte (5 bytes/frame).
    let mut cursor = MetadataCursor::new(&runs, planned.metadata_frames);
    cursor
        .allocate(planned.header_bytes, 16)
        .expect("header placement");
    for index in 0..runs.len() {
        let Some(managed) = managed_run(&planned, &runs, index) else {
            continue;
        };
        let mut remaining = managed.frame_count;
        while remaining > 0 {
            let chunk = chunk_frames_with_limit(remaining, planned.zone_max_frames);
            let descriptors = chunk * core::mem::size_of::<Block>() as u64;
            cursor
                .allocate(descriptors, core::mem::align_of::<Block>() as u64)
                .expect("descriptor placement");
            let holds = chunk
                * (2 * core::mem::size_of::<u16>() as u64 + core::mem::size_of::<u8>() as u64);
            cursor
                .allocate(holds, core::mem::align_of::<u16>() as u64)
                .expect("combined hold/table-state placement");
            remaining -= chunk;
        }
    }
}
