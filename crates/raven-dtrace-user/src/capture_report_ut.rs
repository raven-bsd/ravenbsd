// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{Capture, CaptureRecord, Diagnosis, Health, REPORT_RECORDS, Transcript};
use raven_dtrace_core::capture_serial::{Frame, Mode, Reason, encode};

fn head() -> Frame {
    Frame::Begin(super::Begin {
        generation: 1,
        mode: Mode::Pid,
        target: 22,
        flags: 0,
        start_ns: 7,
        deadline_ns: 15,
    })
}

fn event(seq: u64) -> Frame {
    Frame::Event(
        1,
        super::CaptureRecord {
            seq,
            ns: 9,
            root: seq,
            id: seq,
            pid: 22,
            tid: 23,
            kind: 1,
            ..super::CaptureRecord::default()
        },
    )
}

fn end(attempts: u64, emitted: u64, full: u64) -> Frame {
    Frame::End(super::End {
        generation: 1,
        cut_ns: 15,
        attempts,
        emitted,
        full,
        unsupported: 0,
        copy: 0,
        coverage: 0,
        discard: 0,
        reason: Reason::Deadline,
    })
}

fn push(report: &mut Transcript, frame: Frame) -> Option<Capture> {
    report.push(encode(frame).unwrap().as_bytes())
}

fn assemble(frames: &[Frame]) -> Capture {
    let mut report = Transcript::default();
    for &frame in frames {
        assert!(push(&mut report, frame).is_none());
    }
    report.finish().unwrap()
}

#[test]
fn records_can_arrive_out_of_order_without_phantom_loss() {
    let c = assemble(&[head(), event(2), event(1), end(2, 2, 0)]);
    assert_eq!(c.health, Health::Clean);
    assert_eq!(
        c.records
            .iter()
            .map(|r| r.seq)
            .collect::<alloc::vec::Vec<_>>(),
        [1, 2]
    );
    assert_eq!(c.sequence_holes, Some(0));
}

#[test]
fn missing_tail_and_kernel_drops_are_counted_separately() {
    let c = assemble(&[head(), event(1), event(4), end(6, 3, 3)]);
    assert_eq!(c.health, Health::Lossy);
    assert_eq!(c.sequence_holes, Some(4));
    assert_eq!(c.accounted_holes, Some(3));
    assert_eq!(c.missing_in_transcript, Some(1));
    let c = assemble(&[head(), event(1), event(4)]);
    assert_eq!(c.health, Health::Incomplete);
    assert_eq!(c.sequence_holes, None);
    let c = assemble(&[event(1), end(1, 1, 0)]);
    assert_eq!(c.health, Health::Incomplete);
}

#[test]
fn repeated_generation_is_not_a_join_and_duplicate_sequence_is_not_a_pass() {
    let mut report = Transcript::default();
    assert!(push(&mut report, head()).is_none());
    assert!(push(&mut report, event(1)).is_none());
    assert_eq!(
        push(&mut report, head()).unwrap().health,
        Health::Incomplete
    );
    assert!(push(&mut report, event(2)).is_none());
    assert!(push(&mut report, event(2)).is_none());
    assert!(push(&mut report, end(2, 2, 0)).is_none());
    let c = report.finish().unwrap();
    assert_eq!(c.health, Health::Incomplete);
    assert!(c.records.iter().all(|r| r.seq == 2));
}

#[test]
fn retained_records_are_bounded_and_clip_is_not_transcript_loss() {
    let mut report = Transcript::default();
    push(&mut report, head());
    let count = REPORT_RECORDS as u64 + 1;
    for seq in 1..=count {
        push(&mut report, event(seq));
    }
    push(&mut report, end(count, count, 0));
    let c = report.finish().unwrap();
    assert_eq!(c.records.len(), REPORT_RECORDS);
    assert_eq!(c.clipped, 1);
    assert_eq!(c.missing_in_transcript, Some(0));
    assert_eq!(c.health, Health::Incomplete);
}

fn causal(seq: u64, fields: CaptureRecord) -> Frame {
    Frame::Event(
        1,
        CaptureRecord {
            seq,
            ns: 7 + seq,
            root: 70,
            ..fields
        },
    )
}

fn parent_syscall(kind: u16) -> CaptureRecord {
    CaptureRecord {
        id: 8,
        pid: 22,
        tid: 23,
        kind,
        ..CaptureRecord::default()
    }
}

fn request(kind: u16) -> CaptureRecord {
    CaptureRecord {
        id: 25,
        parent: 8,
        parent_kind: 1,
        pid: 22,
        tid: 23,
        peer_pid: 6,
        peer_role: 2,
        op: 2,
        kind,
        ..CaptureRecord::default()
    }
}

fn waiting(kind: u16) -> CaptureRecord {
    CaptureRecord {
        id: 11,
        parent: 25,
        parent_kind: 2,
        pid: 22,
        tid: 23,
        detail: 101,
        op: 1,
        kind,
        ..CaptureRecord::default()
    }
}

#[test]
fn diagnose_uses_real_wait_edges_and_not_a_missing_result() {
    let causal_prefix = [
        head(),
        causal(1, parent_syscall(1)),
        causal(2, request(3)),
        causal(3, waiting(9)),
        causal(4, request(4)),
    ];
    let at = |ending: &[Frame]| {
        let mut frames = causal_prefix.to_vec();
        frames.extend_from_slice(ending);
        assemble(&frames).diagnose(70)
    };
    let held = at(&[end(4, 4, 0)]);
    assert_eq!(held.diagnosis, Diagnosis::ParkObserved(5));
    assert_eq!(held.last_boundary.unwrap().kind, 4);
    assert_eq!(at(&[end(5, 4, 1)]).diagnosis, Diagnosis::Incomplete);
    assert_eq!(at(&[]).diagnosis, Diagnosis::Incomplete);
    assert_eq!(
        at(&[causal(5, waiting(10)), end(5, 5, 0)]).diagnosis,
        Diagnosis::ReadyObserved(3)
    );
    assert_eq!(
        at(&[causal(5, waiting(10)), causal(6, waiting(11)), end(6, 6, 0)]).diagnosis,
        Diagnosis::OpenNoWait
    );
    assert_eq!(
        at(&[
            causal(5, waiting(10)),
            causal(6, waiting(11)),
            causal(7, parent_syscall(2)),
            end(8, 7, 1),
        ])
        .diagnosis,
        Diagnosis::Completed
    );
}

#[test]
fn wait_requires_same_actor_and_acyclic_observed_parent_chain() {
    let frames = [
        head(),
        causal(1, parent_syscall(1)),
        causal(2, request(3)),
        causal(3, waiting(9)),
        causal(
            4,
            CaptureRecord {
                tid: 24,
                ..waiting(10)
            },
        ),
        end(4, 4, 0),
    ];
    assert_eq!(
        assemble(&frames).diagnose(70).diagnosis,
        Diagnosis::Incomplete
    );

    let mut frames = frames;
    frames[2] = causal(
        2,
        CaptureRecord {
            parent: 25,
            parent_kind: 2,
            ..request(3)
        },
    );
    frames[4] = causal(4, waiting(10));
    assert_eq!(
        assemble(&frames).diagnose(70).diagnosis,
        Diagnosis::Incomplete
    );
}

#[test]
fn rendered_report_names_boundary_and_loss_without_payload_or_hang_claim() {
    let c = assemble(&[
        head(),
        causal(1, parent_syscall(1)),
        causal(2, request(3)),
        causal(3, waiting(9)),
        causal(4, request(4)),
        end(4, 4, 0),
    ]);
    let mut out = alloc::string::String::new();
    c.render(&mut out, None).unwrap();
    assert!(out.contains("health=clean"), "{out}");
    assert!(out.contains("root=70"), "{out}");
    assert!(out.contains("ufs pid=6"), "{out}");
    assert!(out.contains("park_age_at_cut_ns=5"), "{out}");
    assert!(out.contains("no reply observed before cutoff"), "{out}");
    let mut lossy = c;
    lossy.health = Health::Lossy;
    let mut out = alloc::string::String::new();
    lossy.render(&mut out, Some(999)).unwrap();
    assert!(out.contains("health=lossy"));
    assert!(!out.contains("root=70"));
    assert!(!out.contains("age_at_cut"));
    assert!(!out.contains("hang"));
}
