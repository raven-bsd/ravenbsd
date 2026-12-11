// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

fn registered() -> (LaneSet, u32) {
    let mut set = LaneSet::new();
    let lane = set.register("ufs:").unwrap();
    (set, lane)
}

#[test]
fn broker_schemes_are_cyclic() {
    let mut set = LaneSet::new();
    assert_eq!(set.register("file:"), Err(LaneError::Cyclic));
    assert_eq!(set.register("vfs:"), Err(LaneError::Cyclic));
    assert_eq!(set.register("initfs:"), Ok(1));
    assert_eq!(set.register("initfs:"), Ok(1));
}

#[test]
fn providers_are_capped_at_32() {
    let mut set = LaneSet::new();
    for index in 0..MAX_PROVIDER_LANES {
        assert_eq!(
            set.register(&alloc::format!("p{index}:")),
            Ok(index as u32 + 1)
        );
    }
    assert_eq!(set.register("overflow:"), Err(LaneError::NoLanes));
}

#[test]
fn ordinary_queue_holds_eight_and_refuses_ninth() {
    let (mut set, lane) = registered();
    let mut slots = alloc::vec::Vec::new();
    for _ in 0..WAIT_SLOTS {
        slots.push(set.admit(lane, LaneKind::Ordinary).unwrap());
    }
    assert_eq!(set.ordinary_waiting(lane), WAIT_SLOTS);
    assert_eq!(set.admit(lane, LaneKind::Ordinary), Err(LaneError::Full));
    set.finish(slots.pop().unwrap()).unwrap();
    assert_eq!(set.ordinary_waiting(lane), WAIT_SLOTS - 1);
    assert!(set.admit(lane, LaneKind::Ordinary).is_ok());
    for slot in slots {
        set.finish(slot).unwrap();
    }
    assert_eq!(set.ordinary_waiting(lane), 1);
}

#[test]
fn control_slots_are_independent_of_a_saturated_lane() {
    let (mut set, lane) = registered();
    for _ in 0..WAIT_SLOTS {
        set.admit(lane, LaneKind::Ordinary).unwrap();
    }
    let mut control = alloc::vec::Vec::new();
    for _ in 0..CONTROL_SLOTS {
        control.push(set.admit(lane, LaneKind::Control).unwrap());
    }
    assert_eq!(set.control_waiting(), CONTROL_SLOTS);
    assert_eq!(set.admit(lane, LaneKind::Control), Err(LaneError::Full));
    for slot in control {
        set.finish(slot).unwrap();
    }
    assert_eq!(set.control_waiting(), 0);
}

#[test]
fn retire_slots_survive_a_saturated_read_queue() {
    let (mut set, lane) = registered();
    for _ in 0..WAIT_SLOTS {
        set.admit(lane, LaneKind::Ordinary).unwrap();
    }
    let mut retire = alloc::vec::Vec::new();
    for _ in 0..CONTROL_SLOTS {
        retire.push(set.admit(lane, LaneKind::Retire).unwrap());
    }
    assert_eq!(set.retire_waiting(lane), CONTROL_SLOTS);
    assert_eq!(set.retire_total(), CONTROL_SLOTS);
    assert_eq!(set.admit(lane, LaneKind::Retire), Err(LaneError::Full));
    for slot in retire {
        set.finish(slot).unwrap();
    }
    assert_eq!(set.retire_waiting(lane), 0);
}

#[test]
fn control_and_retire_share_one_reserved_pool() {
    let (mut set, lane) = registered();
    let mut slots = alloc::vec::Vec::new();
    for _ in 0..CONTROL_SLOTS / 2 {
        slots.push(set.admit(lane, LaneKind::Control).unwrap());
        slots.push(set.admit(lane, LaneKind::Retire).unwrap());
    }
    assert_eq!(set.reserved_waiting(), CONTROL_SLOTS);
    assert_eq!(set.admit(lane, LaneKind::Control), Err(LaneError::Full));
    assert_eq!(set.admit(lane, LaneKind::Retire), Err(LaneError::Full));
    for slot in slots {
        set.finish(slot).unwrap();
    }
    assert_eq!(set.reserved_waiting(), 0);
}

#[test]
fn identical_page_in_requests_coalesce() {
    let (mut set, lane) = registered();
    let key = PageKey {
        object: 7,
        offset: 4096,
        kind: PAGE_IN,
    };
    let PageAdmit::Leader(leader) = set.admit_page(lane, key).unwrap() else {
        panic!("first page must lead");
    };
    let PageAdmit::Join(id) = set.admit_page(lane, key).unwrap() else {
        panic!("second page must join");
    };
    assert_eq!(id, leader.id);
    assert_eq!(set.page_waiting(lane), 1);
    set.finish(leader).unwrap();
    assert_eq!(set.page_waiting(lane), 0);
    assert!(matches!(
        set.admit_page(lane, key).unwrap(),
        PageAdmit::Leader(_)
    ));
}

#[test]
fn page_out_does_not_join_a_page_in() {
    let (mut set, lane) = registered();
    let key = PageKey {
        object: 7,
        offset: 0,
        kind: PAGE_IN,
    };
    let _leader = set.admit_page(lane, key).unwrap();
    let key = PageKey {
        object: 7,
        offset: 0,
        kind: 2,
    };
    assert!(matches!(
        set.admit_page(lane, key).unwrap(),
        PageAdmit::Leader(_)
    ));
    assert_eq!(set.page_waiting(lane), 2);
}

#[test]
fn unknown_lane_is_refused() {
    let mut set = LaneSet::new();
    assert_eq!(set.admit(99, LaneKind::Ordinary), Err(LaneError::Unknown));
    assert_eq!(
        set.finish(Slot {
            lane: Some(99),
            kind: LaneKind::Ordinary,
            page: None,
            id: 1,
        }),
        Err(LaneError::Unknown)
    );
}

#[test]
fn cancellation_releases_the_slot() {
    let (mut set, lane) = registered();
    let slot = set.admit(lane, LaneKind::Ordinary).unwrap();
    set.finish(slot).unwrap();
    assert_eq!(set.ordinary_waiting(lane), 0);
    assert_eq!(set.finish(slot), Err(LaneError::Unknown));
}
