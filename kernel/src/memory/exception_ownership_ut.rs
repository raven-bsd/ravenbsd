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
    assert!(frame.contains("RetainedInjected"));
    assert!(frame.contains("NotDetached"));
    assert!(frame.contains("NotAllocated"));
    assert!(frame.contains("ReleasedUnnormalized"));
    assert!(frame.contains("TableOwned"));
    assert!(frame.contains("Duplicate"));
    assert!(frame.contains("FaultInjection"));
    assert!(frame.contains("pub struct RejectedFrameBatch"));
    assert!(frame.contains("pub struct FreeBatchResult"));
    assert!(frame.contains("pub fn free_batch(frames: &[PhysAddr]) -> FreeBatchResult"));
    assert!(!frame.contains("pub fn free_batch(frames: &[PhysAddr]) -> usize"));
    assert!(frame.contains("pub(crate) fn quarantine_table_frame"));
    assert!(frame.contains("pub(crate) fn test_arm_unlinked_release_rejection"));
    assert!(frame.contains("pub(crate) fn test_arm_unlinked_allocator_rejection"));
    assert!(frame.contains("pub(crate) fn test_arm_release_allocator_rejection"));
    assert!(frame.contains("release_table_frames"));
}

#[test]
fn kernel_allocator_retains_failed_unlinked_and_exceptional_frames() {
    let backend = include_str!("paging_backend.rs");
    assert!(backend.contains("TEST_TABLE_READ_FAILURE"));
    assert!(backend.contains("test_arm_table_read_failure"));
    assert!(backend.contains("quarantine_exceptional_table"));
    assert!(backend.contains("quarantine_failed_unlinked"));
    assert!(backend.contains("fn quarantine_table"));
    assert!(backend.contains("free_unlinked_table_frame"));

    let paging = include_str!("paging.rs");
    assert!(paging.contains("test_arm_table_read_failure"));
    assert!(paging.contains("test_arm_detach_unlink_failure"));

    let table_retire = include_str!("table_retire.rs");
    assert!(table_retire.contains("pub(crate) fn quarantine_exceptional_table"));
    assert!(table_retire.contains("pub(crate) fn quarantine_failed_unlinked"));
    assert!(table_retire.contains("pub(crate) fn quarantine_rejected_tables"));
    assert!(table_retire.contains("pub(crate) fn quarantine_rejected_frames"));
    assert!(table_retire.contains("rejected_table_identities"));
    assert!(table_retire.contains("rejected_frame_identities"));
    assert!(table_retire.contains("rejected_table_disposition"));
    assert!(table_retire.contains("rejected_frame_disposition"));
    assert!(table_retire.contains("REJECTION_FALLBACK_SLOTS"));
    assert!(table_retire.contains("retain_rejection_fallback"));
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
    assert!(helper.contains("test_retirement_reservation_failure"));
    assert!(uspace.contains("test_arm_retirement_reservation_failure_at"));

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
    assert!(uspace.contains("test_arm_post_mutation_allocation_guard"));
    assert!(uspace.contains("test_last_post_mutation_allocations"));
    assert!(uspace.contains("replace_side_table_range"));
    assert!(!uspace.contains(".splice("));
}

#[test]
fn unreadable_mapping_uncertainty_prevents_truncation_and_tree_loss() {
    let mapper = include_str!("../../../crates/raven-rmm/src/page/mapper.rs");
    let lib = include_str!("../../../crates/raven-rmm/src/lib.rs");
    assert!(lib.contains("RollbackIncomplete"));
    assert!(lib.contains("UnreadableTable"));
    assert!(mapper.contains("pub fn translate_checked"));
    assert!(mapper.contains("fn locate_checked"));
    assert!(mapper.contains("RollbackIncomplete"));
    let rollback_start = mapper
        .find("fn rollback_fresh(")
        .expect("fresh rollback helper");
    let rollback_end = mapper[rollback_start..]
        .find("pub fn new_address_space(")
        .map(|offset| rollback_start + offset)
        .expect("fresh rollback boundary");
    let rollback = &mapper[rollback_start..rollback_end];
    assert!(rollback.contains("Result<(), MapError>"));
    assert!(rollback.contains("unmap_unflushed"));
    assert!(rollback.contains("RollbackIncomplete"));
    assert!(mapper.contains("quarantine_table"));
    let link_start = mapper
        .find("for (linked, entry) in new_tables.iter().flatten().enumerate()")
        .expect("parent link loop");
    let link_end = mapper[link_start..]
        .find("fn unmap_unflushed")
        .map(|offset| link_start + offset)
        .expect("link loop boundary");
    let link = &mapper[link_start..link_end];
    assert!(link.contains("if cleared"));
    assert!(link.contains("cleared_prefix"));
    assert!(link.contains("let unlinked = index >= linked || cleared_prefix[index]"));

    let uspace = include_str!("uspace.rs");
    let unmap_start = uspace
        .find("pub fn unmap(&mut self, start: u64, len: u64)")
        .expect("unmap");
    let unmap_end = uspace[unmap_start..]
        .find("pub fn protect(")
        .map(|offset| unmap_start + offset)
        .expect("unmap boundary");
    let unmap = &uspace[unmap_start..unmap_end];
    assert!(unmap.contains("translate_checked"));
    assert!(uspace.contains("incomplete_rollback"));
    assert!(uspace.contains("RollbackIncomplete"));
    assert!(uspace.contains("fn free_user_frames(&mut self) -> bool"));
    assert!(uspace.contains("if !self.free_user_frames()"));
    assert!(uspace.contains("translate_checked"));
    let revoke_start = uspace.find("fn revoke_object_beyond(").expect("revoke");
    let revoke = &uspace[revoke_start..];
    assert!(revoke.contains("translate_checked"));
    let backing_start = uspace
        .find("pub fn revoke_backing_pages(")
        .expect("revoke backing");
    let backing = &uspace[backing_start..];
    assert!(backing.contains("old_size"));
    assert!(backing.contains("set_content_size(old_size)"));
    assert!(backing.contains("if result.is_err()"));
}

#[test]
fn post_mutation_edits_are_allocation_free_and_rejection_fallback_is_durable() {
    let vma = include_str!("../../../crates/raven-vma/src/lib.rs");
    assert!(!vma.contains(".splice("));
    assert!(vma.contains("fn replace_range"));
    assert!(vma.contains("capacity()"));
    let heap = include_str!("heap.rs");
    assert!(heap.contains("test_arm_allocation_count"));
    assert!(heap.contains("test_disarm_allocation_count"));
    let uspace = include_str!("uspace.rs");
    assert!(uspace.contains("heap::test_arm_allocation_count"));
    assert!(uspace.contains("heap::test_disarm_allocation_count"));
    assert!(uspace.contains("replace_side_table_range"));
    let table_retire = include_str!("table_retire.rs");
    assert!(table_retire.contains("struct RejectionFallback"));
    assert!(table_retire.contains("fn retain_rejection_fallback"));
    assert!(table_retire.contains("rejected_table_disposition"));
    assert!(table_retire.contains("rejected_frame_disposition"));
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
    let replace = remove
        .find("replace_range")
        .expect("allocation-free replacement");
    assert!(prepare < replace);
    assert!(!remove.contains(".splice("));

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

#[test]
fn incomplete_rollback_and_exhausted_fallback_preserve_identity() {
    let lib = include_str!("../../../crates/raven-rmm/src/lib.rs");
    assert!(lib.contains("FreshFrameOutcome"));
    let mapper = include_str!("../../../crates/raven-rmm/src/page/mapper.rs");
    assert!(mapper.contains("map_fresh_pages_recorded"));
    assert!(mapper.contains("map_fresh_pages_counted_recorded"));
    let uspace = include_str!("uspace.rs");
    assert!(uspace.contains("map_fresh_pages_recorded"));
    assert!(uspace.contains("FreshFrameOutcome::Unresolved"));
    let user_page_start = uspace.find("fn map_user_page(").expect("user page mapper");
    let user_page_end = uspace[user_page_start..]
        .find("fn initfs_physical_range")
        .map(|offset| user_page_start + offset)
        .expect("user page mapper boundary");
    let user_page = &uspace[user_page_start..user_page_end];
    assert!(user_page.contains("map_with_user_tables"));
    assert!(!user_page.contains("mapper.protect"));
    assert!(!user_page.contains("PageFlags::user_ro"));
    assert!(uspace.contains("let prior_pages = mapped;"));
    assert!(uspace.contains("unresolved_leaf"));
    assert!(uspace.contains("fence_pages"));
    assert!(uspace.contains("frame_retained_by_quarantine"));
    assert!(uspace.contains("quarantine_retained_rollback"));
    assert!(uspace.contains("rollback_foreign"));
    assert!(uspace.contains("has_object_mapping"));
    assert!(uspace.contains("if !listed_alias && !space.has_object_mapping(object.id())"));
    let initfs_start = uspace.find("pub fn map_initfs(").expect("initfs mapping");
    let initfs_end = uspace[initfs_start..]
        .find("pub fn map_memobj(")
        .map(|offset| initfs_start + offset)
        .expect("initfs boundary");
    let initfs = &uspace[initfs_start..initfs_end];
    assert!(initfs.contains("map_fresh_pages_recorded"));
    assert!(initfs.contains("failed_batch_unresolved"));
    assert!(initfs.contains("retained_pages"));
    let memobj_start = uspace
        .find("pub(crate) fn map_memobj_with_hold(")
        .expect("memobj mapping");
    let memobj_end = uspace[memobj_start..]
        .find("pub(crate) fn hold_exec_tail(")
        .map(|offset| memobj_start + offset)
        .expect("memobj boundary");
    let memobj = &uspace[memobj_start..memobj_end];
    assert!(memobj.contains("prefix_len"));
    assert!(memobj.contains("object.add_client_ref();"));
    assert!(memobj.contains("grant,"));
    assert!(memobj.contains("text_hold,"));
    assert!(memobj.contains("insert_object(ObjectMapping"));
    let mmio_start = uspace.find("pub fn map_mmio(").expect("mmio mapping");
    let mmio_end = uspace[mmio_start..]
        .find("pub fn map_dma(")
        .map(|offset| mmio_start + offset)
        .expect("mmio boundary");
    let mmio = &uspace[mmio_start..mmio_end];
    assert!(mmio.contains("prefix_len"));
    assert!(mmio.contains("self.mmio.push(MmioMapping"));
    let dma_start = uspace.find("pub fn map_dma(").expect("dma mapping");
    let dma_end = uspace[dma_start..]
        .find("pub(crate) fn begin_file_replace(")
        .map(|offset| dma_start + offset)
        .expect("dma boundary");
    let dma = &uspace[dma_start..dma_end];
    assert!(dma.contains("prefix_len"));
    assert!(dma.contains("self.dma.push(DmaMapping"));
    let paging = include_str!("paging.rs");
    assert!(paging.contains("map_fresh_pages_recorded"));
    assert!(paging.contains("allocation_free_rejections"));
    assert!(paging.contains("quarantine_retained_rollback"));
    assert!(paging.contains("reconcile_heap_outcomes"));
    assert!(paging.contains("reconcile_heap_tracked"));
    assert!(paging.contains("HEAP_TRACK_MAX_PAGES"));
    let table_retire = include_str!("table_retire.rs");
    assert!(table_retire.contains("quarantine_retained_rollback"));
    assert!(table_retire.contains("OverflowRejectionNode"));
    assert!(table_retire.contains("TERMINAL_REJECTIONS"));
    assert!(table_retire.contains("store_fixed_tables"));
    assert!(table_retire.contains("overflow_disposition"));
    assert!(table_retire.contains("terminal_disposition"));
    assert!(table_retire.contains("terminal_store_tables"));
    assert!(table_retire.contains("terminal_store_frames"));
    assert!(table_retire.contains("allocation_free_rejections"));
    assert!(table_retire.contains("rejection_allocation_free"));
    assert!(table_retire.contains("TERMINAL_FRAME_SLOTS"));
    assert!(table_retire.contains("frame_retained_by_quarantine"));
    assert!(table_retire.contains("rejection_fallback_used"));
    assert!(table_retire.contains("REJECTION_FALLBACK_SLOTS"));
    let heap = include_str!("heap.rs");
    assert!(heap.contains("test_arm_no_spare_allocation"));
    assert!(heap.contains("test_with_growth_lock"));
}
