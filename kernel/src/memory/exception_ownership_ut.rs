// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host source-contract regressions for KM01-AR-07 exceptional ownership disposition.
//!
//! The executable fault-injection model lives in `raven-rmm` and `raven-frame-ownership`; these
//! checks pin the production wiring that connects those ownership primitives to the kernel
//! page-table walker, quarantine ledger and allocation-before-mutation retirement paths.

#[test]
fn frame_allocator_reports_rejected_identities_and_dispositions() {
    let frame = include_str!("frame.rs");
    let hold = include_str!("../../../crates/raven-frames/src/hold.rs");
    assert!(hold.contains("TABLE_QUARANTINED"));
    assert!(frame.contains("FrameRejectionKind"));
    assert!(frame.contains("Retained"));
    assert!(frame.contains("NotDetached"));
    assert!(frame.contains("NotAllocated"));
    assert!(frame.contains("ReleasedUnnormalized"));
    assert!(frame.contains("pub struct RejectedFrameBatch"));
    assert!(frame.contains("pub struct FreeBatchResult"));
    assert!(frame.contains("pub fn free_batch(frames: &[PhysAddr]) -> FreeBatchResult"));
    assert!(!frame.contains("pub fn free_batch(frames: &[PhysAddr]) -> usize"));
    assert!(frame.contains("pub(crate) fn quarantine_table_frame"));
    assert!(frame.contains("pub(crate) fn test_arm_unlinked_release_rejection"));
    assert!(frame.contains("release_table_frames"));
}

#[test]
fn kernel_allocator_retains_failed_unlinked_and_exceptional_frames() {
    let backend = include_str!("paging_backend.rs");
    assert!(backend.contains("TEST_TABLE_READ_FAILURE"));
    assert!(backend.contains("test_arm_table_read_failure"));
    assert!(backend.contains("quarantine_exceptional_table"));
    assert!(backend.contains("fn quarantine_table"));
    assert!(backend.contains("free_unlinked_table_frame"));

    let paging = include_str!("paging.rs");
    assert!(paging.contains("test_arm_table_read_failure"));
    assert!(paging.contains("test_arm_detach_unlink_failure"));

    let table_retire = include_str!("table_retire.rs");
    assert!(table_retire.contains("pub(crate) fn quarantine_exceptional_table"));
    assert!(table_retire.contains("pub(crate) fn quarantine_rejected_tables"));
    assert!(table_retire.contains("pub(crate) fn quarantine_rejected_frames"));
    assert!(table_retire.contains("rejected_table_identities"));
    assert!(table_retire.contains("batch.retained_len()"));
    assert!(table_retire.contains("count.complete"));
}

#[test]
fn destruction_walk_is_conservative_and_has_no_post_unlink_restore_dependency() {
    let paging = include_str!("paging.rs");
    assert!(paging.contains("pub(crate) struct TableTreeCount"));
    assert!(paging.contains("pub(crate) complete: bool"));
    assert!(paging.contains("DetachStep::Incomplete"));
    assert!(!paging.contains("DetachStep::Rollback"));
    let walker_start = paging
        .find("fn detach_user_subtree_inner")
        .expect("detach walker");
    let walker_end = paging[walker_start..]
        .find("pub(crate) fn detach_user_subtree")
        .map(|offset| walker_start + offset)
        .expect("detach wrapper");
    let walker = &paging[walker_start..walker_end];
    assert!(
        !walker.contains("set_entry_release"),
        "incomplete walks must not depend on a post-unlink restoration write"
    );
    let recurse = walker
        .find("detach_user_subtree_inner::<E>(")
        .expect("child recursion");
    let unlink = walker
        .find("table.set_entry(")
        .expect("parent unlink after child walk");
    assert!(
        recurse < unlink,
        "the child must be walked before its parent link is cleared"
    );
    assert!(walker.contains("complete = false"));
    let count_start = paging
        .find("fn count_table_tree")
        .expect("conservative counter");
    let count_end = paging[count_start..]
        .find("pub(crate) struct TableTreeCount")
        .map_or(paging.len(), |offset| count_start + offset);
    let counter = &paging[count_start..count_end];
    assert!(counter.contains("complete = false"));
}

#[test]
fn unmap_and_revocation_reserve_storage_before_any_page_table_mutation() {
    let uspace = include_str!("uspace.rs");
    let unmap_start = uspace
        .find("pub fn unmap(&mut self, start: u64, len: u64)")
        .expect("unmap entry");
    let unmap_end = uspace[unmap_start..]
        .find("pub fn protect(")
        .map(|offset| unmap_start + offset)
        .expect("protect boundary");
    let unmap = &uspace[unmap_start..unmap_end];
    let unmap_reserve = unmap
        .find("reserve_unmap_storage")
        .expect("unmap reservation helper call");
    let unmap_mutation = unmap
        .find("owner.unmap_page")
        .expect("unmap page-table mutation");
    assert!(
        unmap_reserve < unmap_mutation,
        "unmap must reserve all retirement storage before detaching tables"
    );
    let helper_start = uspace
        .find("fn reserve_unmap_storage(")
        .expect("unmap reservation helper");
    let helper_end = uspace[helper_start..]
        .find("pub fn unmap(")
        .map(|offset| helper_start + offset)
        .expect("unmap helper boundary");
    let helper = &uspace[helper_start..helper_end];
    assert!(helper.contains("try_reserve_exact(slots)"));
    assert!(helper.contains("prepare_remove"));
    assert!(helper.contains("test_retirement_reservation_failed"));

    let revoke_start = uspace
        .find("fn revoke_object_beyond(")
        .expect("revocation entry");
    let revoke_end = uspace[revoke_start..]
        .find("fn remove_object_range")
        .map(|offset| revoke_start + offset)
        .expect("revocation boundary");
    let revoke = &uspace[revoke_start..revoke_end];
    let frames_reserve = revoke
        .find("try_reserve_exact(max_pages)")
        .expect("frame vector reservation");
    let mappings_reserve = revoke
        .find("try_reserve_exact(mapping_count)")
        .expect("mapping vector reservation");
    let tails_reserve = revoke
        .find("try_reserve_exact(mapping_count)")
        .expect("tail vector reservation");
    let revoke_mutation = revoke
        .find("owner_ref.unmap_page")
        .expect("revocation page-table mutation");
    assert!(frames_reserve < revoke_mutation);
    assert!(mappings_reserve < revoke_mutation);
    assert!(tails_reserve < revoke_mutation);
    assert!(uspace.contains("test_arm_retirement_reservation_failure"));
}

#[test]
fn vma_remove_and_root_construction_use_fallible_ownership_dispositions() {
    let vma = include_str!("../../../crates/raven-vma/src/lib.rs");
    assert!(vma.contains("OutOfMemory"));
    assert!(vma.contains("pub fn prepare_remove"));
    let remove_start = vma.find("pub fn remove(").expect("vma remove");
    let remove_end = vma[remove_start..]
        .find("pub fn check_protect")
        .map(|offset| remove_start + offset)
        .expect("vma boundary");
    let remove = &vma[remove_start..remove_end];
    assert!(remove.contains("self.prepare_remove(start, len)?"));
    let prepare = remove.find("prepare_remove").expect("preparation call");
    let splice = remove.find(".splice(").expect("vma splice");
    assert!(prepare < splice);

    let aspace = include_str!("aspace.rs");
    assert!(aspace.contains("quarantine_exceptional_table"));
    let mapper = include_str!("../../../crates/raven-rmm/src/page/mapper.rs");
    assert!(mapper.contains("quarantine_table"));
    let prune_start = mapper.find("fn prune_unflushed(").expect("prune function");
    let prune_end = mapper[prune_start..]
        .find("fn free_unlinked(")
        .map(|offset| prune_start + offset)
        .expect("prune boundary");
    let prune = &mapper[prune_start..prune_end];
    assert!(prune.contains("quarantine_table"));
    assert!(prune.contains("mark_failed"));
}
