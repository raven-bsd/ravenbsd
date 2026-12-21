// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the pager page state and packet model.
//!
//! Each contract test names the ticket requirement it proves. The state machine is the
//! host-testable half of the pager contract; the kernel syscall path is exercised by the
//! `s890-pager-contract` qtest.

use super::*;

#[test]
fn forward_run_stops_before_another_owner_or_resident_page() {
    let mut object = PagerObject::new(8).unwrap();
    assert_eq!(object.begin_page_in(4), PageIn::Send);
    object.supply(6).unwrap();
    let (action, generation, pages) = object.begin_page_in_run(1, 8);
    assert_eq!((action, pages), (PageIn::Send, 3));
    for offset in 0..pages {
        let page = 1 + usize::from(offset);
        assert_eq!(
            object.page_in_owner(page),
            Some(generation + u64::from(offset))
        );
        assert_eq!(object.begin_page_in_run(page, 8), (PageIn::Wait, 0, 0));
    }
    assert_eq!(object.state(5), Some(PageState::Absent));
    let (_, _, pages) = object.begin_page_in_run(5, 8);
    assert_eq!(pages, 1);
    assert_eq!(object.state(7), Some(PageState::Absent));
}

#[test]
fn omitted_forward_pages_leave_the_supplied_prefix_reclaimable() {
    let mut object = PagerObject::new(8).unwrap();
    assert_eq!(object.begin_page_in_run(0, 4), (PageIn::Send, 1, 4));
    object.supply(0).unwrap();
    object.supply(1).unwrap();
    assert!(object.abandon_page_in(2));
    assert!(object.abandon_page_in(3));
    assert_eq!(object.state(2), Some(PageState::Absent));
    assert_eq!(object.records(), 2);
    assert!(object.inactive_clean());
}

#[test]
fn exhausted_optional_generation_leaves_the_demand_owner_intact() {
    let mut object = PagerObject::new(8).unwrap();
    object.generation = u64::MAX - 1;
    assert_eq!(object.begin_page_in_run(0, 8), (PageIn::Send, u64::MAX, 1));
    assert_eq!(object.page_in_owner(0), Some(u64::MAX));
    assert_eq!(object.state(1), Some(PageState::Absent));
}

#[test]
fn extending_a_lazy_reservation_preserves_page_state_without_allocating() {
    let mut object = PagerObject::new(2).expect("object");
    assert_eq!(object.begin_page_in(0), PageIn::Send);
    let records = object.records();
    let bytes = object.heap_bytes();
    object.reserve_pages(262_144);
    assert_eq!(object.len(), 262_144);
    assert_eq!(object.state(0), Some(PageState::InFlight));
    assert_eq!(object.state(262_143), Some(PageState::Absent));
    assert_eq!((object.records(), object.heap_bytes()), (records, bytes));
    object.reserve_pages(1);
    assert_eq!(object.len(), 262_144);
    assert_eq!(object.begin_page_in(262_143), PageIn::Send);
}

#[test]
fn new_object_is_all_absent() {
    let object = PagerObject::new(4).expect("object");
    assert_eq!(object.len(), 4);
    for page in 0..4 {
        assert_eq!(object.state(page), Some(PageState::Absent));
        assert!(!object.ready(page));
        assert!(!object.page_in_pending(page));
        assert!(!object.page_busy(page));
    }
    assert_eq!(object.state(4), None);
    assert!(PagerObject::new(0).is_none());
}

/// S927-R01: a 1 GiB lazy object (262,144 pages) must not build a resident record per page
/// before first touch. The constructor allocates no record storage at all.
#[test]
fn lazy_one_gib_object_builds_no_resident_records() {
    let object = PagerObject::new(262_144).expect("object");
    assert_eq!(object.len(), 262_144);
    assert_eq!(
        (object.records(), object.heap_bytes()),
        (0, 0),
        "an untouched lazy object must index no resident pages and allocate no record storage"
    );
}

/// S927-R01/R02: resident records exist only for touched pages, so the record array is bounded by
/// the pages that actually hold state, not by the object size.
#[test]
fn resident_records_exist_only_for_touched_pages() {
    let mut object = PagerObject::new(262_144).expect("object");
    assert_eq!(object.begin_page_in(262_143), PageIn::Send);
    assert_eq!(object.records(), 1);
    let one = object.heap_bytes();
    let record = core::mem::size_of::<(usize, PageRecord)>();
    assert!(one >= record);
    assert!(
        one <= 4 * record,
        "one resident record must not cost a dense array: {one} bytes for a {record}-byte record"
    );
    assert_eq!(object.state(131_072), Some(PageState::Absent));
    assert_eq!(object.begin_page_in(0), PageIn::Send);
    assert_eq!(object.records(), 2);
    assert_eq!(object.supply(0), Ok(()));
    assert_eq!(object.state(0), Some(PageState::Present));
}

#[test]
fn removed_fill_does_not_own_the_same_page_after_regrowth() {
    let mut object = PagerObject::new(4).unwrap();
    assert_eq!(object.begin_page_in(3), PageIn::Send);
    let old = object.page_in_owner(3).unwrap();
    object.truncate_from(1);
    assert_eq!(object.page_in_owner(3), None);
    assert_eq!(object.begin_page_in(3), PageIn::Send);
    assert_ne!(object.page_in_owner(3).unwrap(), old);
}

#[test]
fn truncation_cannot_reuse_a_writeback_generation() {
    let mut object = PagerObject::new(4).unwrap();
    object.supply(3).unwrap();
    object.mark_dirty(3);
    let PageOut::Send(old) = object.begin_page_out(3) else {
        panic!()
    };
    assert_eq!(object.join_page_out(3), PageOutJoin::Joined(old));
    object.truncate_from(1);
    object.supply(3).unwrap();
    object.mark_dirty(3);
    let PageOut::Send(new) = object.begin_page_out(3) else {
        panic!()
    };
    assert_ne!(old, new);
    assert!(!object.page_out_done(3, old));
    assert_eq!(object.observe_page_out(3, old), Some(true));
    assert!(object.page_out_done(3, new));
}

#[test]
fn first_fault_owns_the_request_and_later_faults_wait() {
    let mut object = PagerObject::new(1).expect("object");
    assert_eq!(object.begin_page_in(0), PageIn::Send);
    assert_eq!(object.state(0), Some(PageState::InFlight));
    assert_eq!(object.begin_page_in(0), PageIn::Wait);
    assert!(object.page_in_pending(0));
    assert!(object.page_busy(0));
    assert_eq!(object.in_flight(), 1);
}

#[test]
fn supply_makes_the_page_ready_and_is_not_repeated() {
    let mut object = PagerObject::new(1).expect("object");
    assert_eq!(object.begin_page_in(0), PageIn::Send);
    assert_eq!(object.supply(0), Ok(()));
    assert_eq!(object.state(0), Some(PageState::Present));
    assert!(object.ready(0));
    assert!(!object.page_in_pending(0));
    assert_eq!(object.begin_page_in(0), PageIn::Present);
    assert_eq!(object.supply(0), Err(SupplyError::NotServable));
    assert_eq!(object.in_flight(), 0);
}

/// S890-R01: a failure published between `begin_page_in` and a late fault's enqueue must not
/// leave that fault waiting. The enqueue predicate is "an operation is still in flight", never
/// "the page is not ready": `Failed` is terminal and not ready.
#[test]
fn terminal_failure_never_leaves_a_fault_enqueued() {
    let mut object = PagerObject::new(1).expect("object");
    assert_eq!(object.begin_page_in(0), PageIn::Send);
    assert!(object.fail(0));
    assert_eq!(object.state(0), Some(PageState::Failed));
    // The lost-wake case: the failure was published before this fault enqueued.
    assert!(
        !object.page_in_pending(0),
        "a failed page must not accept a new waiter"
    );
    assert_eq!(object.begin_page_in(0), PageIn::Failed);
    assert_eq!(object.supply(0), Err(SupplyError::NotServable));
    assert_eq!(object.state(0), Some(PageState::Failed));
}

/// S890-R01: a fault that joined an in-flight PageIn wakes on the success publication and maps.
#[test]
fn supply_wakes_a_joined_fault() {
    let mut object = PagerObject::new(1).expect("object");
    assert_eq!(object.begin_page_in(0), PageIn::Send);
    assert!(object.page_busy(0));
    assert_eq!(object.supply(0), Ok(()));
    assert!(!object.page_busy(0));
    assert!(!object.page_in_pending(0));
    assert_eq!(object.begin_page_in(0), PageIn::Present);
}

/// S890-R02: a failed PageOut is a terminal publication: the owner clears `Writing`, the page is
/// retryable, and a waiter can observe the failure.
#[test]
fn cancelled_page_in_is_abandoned_for_a_surviving_joiner() {
    let mut object = PagerObject::new(1).expect("object");
    assert_eq!(object.begin_page_in(0), PageIn::Send);
    assert_eq!(object.begin_page_in(0), PageIn::Wait);
    assert!(object.abandon_page_in(0));
    assert_eq!(object.state(0), Some(PageState::Absent));
    // The surviving joiner owns the next request rather than observing a terminal failure.
    assert_eq!(object.begin_page_in(0), PageIn::Send);
}

#[test]
fn failed_writeback_is_terminal_and_retryable() {
    let mut object = PagerObject::new(1).expect("object");
    assert_eq!(object.supply(0), Ok(()));
    assert!(object.mark_dirty(0));
    let PageOut::Send(generation) = object.begin_page_out(0) else {
        panic!("a dirty page must start a writeback");
    };
    assert!(object.writeback_pending(0));
    assert!(object.page_out_fail(0, generation));
    assert_eq!(object.state(0), Some(PageState::Dirty));
    assert!(object.writeback_failed(0));
    assert!(!object.page_busy(0));
    assert!(matches!(object.begin_page_out(0), PageOut::Send(_)));
}

/// S890-R02: a successful retry clears the recorded failure.
#[test]
fn successful_writeback_clears_the_failure() {
    let mut object = PagerObject::new(1).expect("object");
    assert_eq!(object.supply(0), Ok(()));
    assert!(object.mark_dirty(0));
    let PageOut::Send(generation) = object.begin_page_out(0) else {
        panic!("a dirty page must start a writeback");
    };
    assert!(object.page_out_fail(0, generation));
    assert!(object.writeback_failed(0));
    let PageOut::Send(retry) = object.begin_page_out(0) else {
        panic!("a failed writeback must be retryable");
    };
    assert!(object.page_out_done(0, retry));
    assert_eq!(object.state(0), Some(PageState::Present));
    assert!(!object.writeback_failed(0));
}

/// S890-R03: a store during writeback keeps the page dirty and does not create a second owner.
#[test]
fn store_during_writeback_keeps_one_owner() {
    let mut object = PagerObject::new(1).expect("object");
    assert_eq!(object.supply(0), Ok(()));
    assert!(object.mark_dirty(0));
    let PageOut::Send(generation) = object.begin_page_out(0) else {
        panic!("a dirty page must start a writeback");
    };
    // A writer touches the page while the pager is writing it back.
    assert!(object.mark_dirty(0));
    assert_eq!(
        object.begin_page_out(0),
        PageOut::Wait,
        "a second writeback must not take ownership of a page already being written"
    );
    assert_eq!(object.state(0), Some(PageState::Writing));
    assert!(
        object.page_out_done(0, generation),
        "the owning reply is still the terminal result"
    );
    assert_eq!(
        object.state(0),
        Some(PageState::Dirty),
        "the store that raced the writeback must still need another writeback"
    );
    assert!(matches!(object.begin_page_out(0), PageOut::Send(_)));
}

/// S890-R03: an old completion cannot clear a newer writeback operation.
#[test]
fn old_reply_cannot_complete_a_newer_writeback() {
    let mut object = PagerObject::new(1).expect("object");
    assert_eq!(object.supply(0), Ok(()));
    assert!(object.mark_dirty(0));
    let PageOut::Send(first) = object.begin_page_out(0) else {
        panic!("a dirty page must start a writeback");
    };
    assert!(object.page_out_fail(0, first));
    let PageOut::Send(second) = object.begin_page_out(0) else {
        panic!("a failed writeback must be retryable");
    };
    assert!(!object.page_out_done(0, first));
    assert_eq!(
        object.state(0),
        Some(PageState::Writing),
        "the old reply must not publish the newer operation"
    );
    assert!(object.page_out_done(0, second));
}

/// S890-R04: the join predicate stays true while a writeback is in flight and clears exactly on
/// the terminal publication.
#[test]
fn writeback_wait_predicate_follows_the_terminal_publication() {
    let mut object = PagerObject::new(1).expect("object");
    assert_eq!(object.supply(0), Ok(()));
    assert!(object.mark_dirty(0));
    let PageOut::Send(generation) = object.begin_page_out(0) else {
        panic!("a dirty page must start a writeback");
    };
    assert!(object.page_busy(0));
    assert!(object.writeback_pending(0));
    assert!(object.page_out_done(0, generation));
    assert!(!object.page_busy(0));
    assert!(!object.writeback_pending(0));
    assert_eq!(object.state(0), Some(PageState::Present));
}

/// S890-R05: a page with a writable alias is never declared clean, because a store can pass
/// through that PTE without another dirty hook. Revoking the alias allows the clean transition.
#[test]
fn writable_alias_prevents_a_false_clean() {
    let mut object = PagerObject::new(1).expect("object");
    assert_eq!(object.supply(0), Ok(()));
    assert!(object.writable_alias_mapped(0));
    assert!(object.mark_dirty(0));
    let PageOut::Send(generation) = object.begin_page_out(0) else {
        panic!("a dirty page must start a writeback");
    };
    assert!(object.page_out_done(0, generation));
    assert_eq!(
        object.state(0),
        Some(PageState::Dirty),
        "a writable PTE can still store unseen, so the page is not clean"
    );
    assert!(object.writable_alias_unmapped(0));
    let PageOut::Send(second) = object.begin_page_out(0) else {
        panic!("a dirty page must be written again");
    };
    assert!(object.page_out_done(0, second));
    assert_eq!(object.state(0), Some(PageState::Present));
}

/// S922-R01: making a writable alias read-only is not enough to clean the page. The writeback
/// completes while the cross-CPU invalidation is still unconfirmed; the page must stay dirty
/// until the revocation is acknowledged.
#[test]
fn unconfirmed_write_revocation_is_not_a_clean_page() {
    let mut object = PagerObject::new(1).expect("object");
    assert_eq!(object.supply(0), Ok(()));
    assert!(object.writable_alias_mapped(0));
    assert!(object.mark_dirty(0));
    let PageOut::Send(generation) = object.begin_page_out(0) else {
        panic!("a dirty page must start a writeback");
    };
    // The kernel made the PTE read-only; the TLB acknowledgement is still outstanding.
    assert!(object.writable_alias_revoked(0));
    assert!(object.page_out_done(0, generation));
    assert_eq!(
        object.state(0),
        Some(PageState::Dirty),
        "an unconfirmed write revocation must keep the page dirty"
    );
    // The acknowledgement arrives; a later writeback may clean the page.
    assert!(object.revocation_confirmed(0));
    let PageOut::Send(second) = object.begin_page_out(0) else {
        panic!("the page is still dirty and must be written again");
    };
    assert!(object.page_out_done(0, second));
    assert_eq!(object.state(0), Some(PageState::Present));
}

/// S922-R01: a confirmed revocation is the only way to drop the remaining writeback guard.
#[test]
fn confirmed_write_revocation_allows_the_clean_transition() {
    let mut object = PagerObject::new(1).expect("object");
    assert_eq!(object.supply(0), Ok(()));
    assert!(object.writable_alias_mapped(0));
    assert!(object.mark_dirty(0));
    assert!(object.writable_alias_revoked(0));
    assert!(object.revocation_confirmed(0));
    let PageOut::Send(generation) = object.begin_page_out(0) else {
        panic!("a dirty page must start a writeback");
    };
    assert!(object.page_out_done(0, generation));
    assert_eq!(object.state(0), Some(PageState::Present));
}

/// S890-R05: once a page is clean, the next store is recorded as dirty.
#[test]
fn store_after_clean_marks_dirty() {
    let mut object = PagerObject::new(1).expect("object");
    assert_eq!(object.supply(0), Ok(()));
    assert!(object.mark_dirty(0));
    let PageOut::Send(generation) = object.begin_page_out(0) else {
        panic!("a dirty page must start a writeback");
    };
    assert!(object.page_out_done(0, generation));
    assert_eq!(object.state(0), Some(PageState::Present));
    assert_eq!(object.dirty_pages(), 0);
    assert!(object.mark_dirty(0));
    assert_eq!(object.state(0), Some(PageState::Dirty));
    assert_eq!(object.dirty_pages(), 1);
}

/// S914-R01: a delayed waiter on a failed writeback observes that failure even when a successful
/// retry starts and completes before the waiter resumes.
#[test]
fn delayed_waiter_observes_the_failed_generation_not_the_retry() {
    let mut object = PagerObject::new(1).expect("object");
    assert_eq!(object.supply(0), Ok(()));
    assert!(object.mark_dirty(0));
    let PageOut::Send(first) = object.begin_page_out(0) else {
        panic!("a dirty page must start a writeback");
    };
    // A second caller finds that writeback in flight and joins the exact generation.
    let PageOutJoin::Joined(joined) = object.join_page_out(0) else {
        panic!("an in-flight writeback must be joinable");
    };
    assert_eq!(joined, first);
    assert_eq!(object.observe_page_out(0, joined), None);
    // The joined generation fails; the owner starts a successful retry before the waiter runs.
    assert!(object.page_out_fail(0, first));
    let PageOut::Send(retry) = object.begin_page_out(0) else {
        panic!("a failed writeback must be retryable");
    };
    assert!(object.page_out_done(0, retry));
    assert_eq!(object.state(0), Some(PageState::Present));
    assert_eq!(
        object.observe_page_out(0, joined),
        Some(true),
        "the delayed waiter must observe its own failed generation, not the retry"
    );
}

/// S914-R02: a delayed waiter on a successful writeback is not failed by a later retry that it
/// did not join.
#[test]
fn delayed_waiter_on_success_is_not_failed_by_a_later_retry() {
    let mut object = PagerObject::new(1).expect("object");
    assert_eq!(object.supply(0), Ok(()));
    assert!(object.mark_dirty(0));
    let PageOut::Send(first) = object.begin_page_out(0) else {
        panic!("a dirty page must start a writeback");
    };
    let PageOutJoin::Joined(joined) = object.join_page_out(0) else {
        panic!("an in-flight writeback must be joinable");
    };
    assert!(object.page_out_done(0, first));
    // A store re-dirties the page; a retry the waiter did not join fails before it runs.
    assert!(object.mark_dirty(0));
    let PageOut::Send(retry) = object.begin_page_out(0) else {
        panic!("a dirty page must start a retry");
    };
    assert!(object.page_out_fail(0, retry));
    assert_eq!(object.state(0), Some(PageState::Dirty));
    assert_eq!(
        object.observe_page_out(0, joined),
        Some(false),
        "a newer failure must not fail a waiter that joined an earlier success"
    );
}

/// S914-R03: an abandoned join is not retained for a waiter that will never observe it.
#[test]
fn abandoned_join_is_not_retained() {
    let mut object = PagerObject::new(1).expect("object");
    assert_eq!(object.supply(0), Ok(()));
    assert!(object.mark_dirty(0));
    let PageOut::Send(first) = object.begin_page_out(0) else {
        panic!("a dirty page must start a writeback");
    };
    let PageOutJoin::Joined(joined) = object.join_page_out(0) else {
        panic!("an in-flight writeback must be joinable");
    };
    object.abandon_page_out(0, joined);
    assert!(object.page_out_fail(0, first));
    assert_eq!(
        object.writeback_results(0),
        0,
        "a cancelled waiter must not retain the operation result"
    );
}

/// S914-R03: a join that observes its result releases the retained entry.
#[test]
fn observed_result_is_released() {
    let mut object = PagerObject::new(1).expect("object");
    assert_eq!(object.supply(0), Ok(()));
    assert!(object.mark_dirty(0));
    let PageOut::Send(first) = object.begin_page_out(0) else {
        panic!("a dirty page must start a writeback");
    };
    let PageOutJoin::Joined(joined) = object.join_page_out(0) else {
        panic!("an in-flight writeback must be joinable");
    };
    assert!(object.page_out_fail(0, first));
    assert_eq!(object.writeback_results(0), 1);
    assert_eq!(object.observe_page_out(0, joined), Some(true));
    assert_eq!(
        object.writeback_results(0),
        0,
        "the retained result must be released once every joiner observed it"
    );
}

/// S927-R02: a supply creates the resident record for exactly that page; the rest of the object
/// stays absent and unindexed.
#[test]
fn supply_indexes_only_the_supplied_page() {
    let mut object = PagerObject::new(4096).expect("object");
    assert_eq!(object.records(), 0);
    assert_eq!(object.supply(2048), Ok(()));
    assert_eq!(object.records(), 1);
    assert!(object.ready(2048));
    assert_eq!(object.state(2047), Some(PageState::Absent));
    assert_eq!(object.state(4096), None);
    assert_eq!(object.supply(4096), Err(SupplyError::OutOfRange));
}

#[test]
fn packet_round_trips() {
    for packet in [
        PagerPacket::page_in(7, 0x3000),
        PagerPacket::page_out(9, 0x5000),
    ] {
        let mut bytes = [0u8; PACKET_SIZE];
        packet.encode(&mut bytes).expect("encode");
        assert_eq!(PagerPacket::decode(&bytes), Ok(packet));
    }
}

#[test]
fn short_packet_is_rejected() {
    let mut bytes = [0u8; PACKET_SIZE - 1];
    assert_eq!(
        PagerPacket::page_in(1, 0).encode(&mut bytes),
        Err(PacketError::TooShort)
    );
    assert_eq!(PagerPacket::decode(&bytes), Err(PacketError::TooShort));
}

#[test]
fn bad_magic_kind_reserved_and_range_are_rejected() {
    let mut bytes = [0u8; PACKET_SIZE];
    PagerPacket::page_in(1, 0)
        .encode(&mut bytes)
        .expect("encode");
    let mut bad = bytes;
    bad[0] ^= 0xff;
    assert_eq!(PagerPacket::decode(&bad), Err(PacketError::BadMagic));

    let mut bad = bytes;
    bad[4] = 3;
    assert_eq!(PagerPacket::decode(&bad), Err(PacketError::BadKind));

    let mut bad = bytes;
    bad[6] = 1;
    assert_eq!(PagerPacket::decode(&bad), Err(PacketError::BadReserved));

    let mut bad = bytes;
    bad[16] = 1;
    assert_eq!(PagerPacket::decode(&bad), Err(PacketError::BadRange));

    let mut bad = bytes;
    bad[24] = 0;
    bad[25] = 0;
    assert_eq!(PagerPacket::decode(&bad), Err(PacketError::BadRange));
}

#[test]
fn counts_track_states() {
    let mut object = PagerObject::new(3).expect("object");
    assert_eq!(object.in_flight(), 0);
    assert_eq!(object.dirty_pages(), 0);
    assert_eq!(object.begin_page_in(0), PageIn::Send);
    assert_eq!(object.in_flight(), 1);
    assert_eq!(object.supply(0), Ok(()));
    assert!(object.mark_dirty(0));
    assert_eq!(object.dirty_pages(), 1);
    let PageOut::Send(_) = object.begin_page_out(0) else {
        panic!("dirty page must start a writeback");
    };
    assert_eq!(object.in_flight(), 1);
}

#[test]
fn a_private_completion_never_replaces_a_newer_cow_frame() {
    assert_eq!(
        completion_action(false, 7, 7, 3, 3, Some(0x3000), 0x2000),
        CompletionAction::KeepPrivate
    );
}

#[test]
fn a_shared_completion_replaces_the_same_page_frame() {
    assert_eq!(
        completion_action(true, 7, 7, 3, 3, Some(0x3000), 0x2000),
        CompletionAction::Install
    );
}

#[test]
fn a_completion_for_a_replaced_mapping_is_stale() {
    assert_eq!(
        completion_action(false, 7, 8, 3, 3, None, 0x2000),
        CompletionAction::Stale
    );
    assert_eq!(
        completion_action(false, 7, 7, 3, 4, None, 0x2000),
        CompletionAction::Stale
    );
}

#[test]
fn an_absent_or_same_frame_completion_installs_or_protects() {
    assert_eq!(
        completion_action(false, 7, 7, 3, 3, None, 0x2000),
        CompletionAction::Install
    );
    assert_eq!(
        completion_action(false, 7, 7, 3, 3, Some(0x2000), 0x2000),
        CompletionAction::Install
    );
}

#[test]
fn token_mismatch_is_stale_before_any_leaf_edit() {
    let token = FaultToken {
        space: 1,
        mapping: 7,
        page: 3,
        access: FaultAccess::Read,
    };
    let view = MappingView {
        space: 1,
        mapping: 7,
        page: 3,
        readable: true,
        writable: false,
        executable: false,
    };
    assert_eq!(
        token_action(token, view, false, None, 0x2000),
        CompletionAction::Install
    );
    for changed in [
        MappingView { space: 2, ..view },
        MappingView { mapping: 8, ..view },
        MappingView { page: 4, ..view },
    ] {
        assert_eq!(
            token_action(token, changed, false, None, 0x2000),
            CompletionAction::Stale
        );
    }
}

#[test]
fn token_access_must_still_be_permitted_by_the_live_vma() {
    let token = |access| FaultToken {
        space: 1,
        mapping: 7,
        page: 3,
        access,
    };
    let view = MappingView {
        space: 1,
        mapping: 7,
        page: 3,
        readable: false,
        writable: false,
        executable: false,
    };
    assert_eq!(
        token_action(token(FaultAccess::Read), view, false, None, 0x2000),
        CompletionAction::PermissionDenied
    );
    assert_eq!(
        token_action(token(FaultAccess::Write), view, false, None, 0x2000),
        CompletionAction::PermissionDenied
    );
    assert_eq!(
        token_action(token(FaultAccess::Execute), view, false, None, 0x2000),
        CompletionAction::PermissionDenied
    );
    let writable = MappingView {
        writable: true,
        ..view
    };
    assert_eq!(
        token_action(token(FaultAccess::Write), writable, false, None, 0x2000),
        CompletionAction::Install
    );
}

#[test]
fn token_keeps_a_newer_private_cow_frame() {
    let token = FaultToken {
        space: 1,
        mapping: 7,
        page: 3,
        access: FaultAccess::Write,
    };
    let view = MappingView {
        space: 1,
        mapping: 7,
        page: 3,
        readable: true,
        writable: true,
        executable: false,
    };
    assert_eq!(
        token_action(token, view, false, Some(0x3000), 0x2000),
        CompletionAction::KeepPrivate
    );
    assert_eq!(
        token_action(token, view, true, Some(0x3000), 0x2000),
        CompletionAction::Install
    );
}
