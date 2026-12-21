// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the provider-owned `FILE_BACKING_CTL` transaction model.

use super::*;
use crate::backing::ProviderId;

fn key(ino: u64, incarnation: u64) -> FileKey {
    FileKey::new(ProviderId::new(9).expect("provider"), ino, incarnation).expect("file key")
}

fn ctl() -> BackingCtl {
    BackingCtl::new(9).expect("provider control")
}

#[test]
fn records_round_trip_at_the_exact_sizes() {
    let records = [
        CtlRecord::Register {
            scheme_server: 7,
            flags: 0,
        },
        CtlRecord::Grant {
            ctl: 3,
            mode: GRANT_SHARED,
            ino: 11,
            incarnation: 5,
            size: 8192,
            offset: 0,
            len: 4096,
            max_prot: 3,
            reserved: 0,
            lease_out: 0x1000,
        },
        CtlRecord::Begin {
            ctl: 3,
            kind: BEGIN_WRITE,
            backing: 4,
            expected_seq: 6,
            first: 0,
            end: 512,
            in_ptr: 0x2000,
            in_len: 512,
        },
        CtlRecord::Finish {
            ctl: 3,
            outcome: FINISH_COMMIT,
            token: 8,
            size: 0,
            count: 512,
        },
        CtlRecord::ReadResident {
            ctl: 3,
            mode: 0,
            id: 4,
            seq: 6,
            offset: 0,
            len: 4096,
            dst: 0x3000,
            next_out: 0x4000,
        },
        CtlRecord::PageBytes {
            request: 9,
            reserved: 0,
            token: 8,
            data_ptr: 0x5000,
            len: 4096,
        },
        CtlRecord::Revoke { ctl: 3, errno: 5 },
        CtlRecord::CheckWrite { ctl: 3, backing: 7 },
        CtlRecord::Forget { ctl: 3, backing: 8 },
    ];
    for record in records {
        let mut bytes = [0u8; 72];
        let length = record.encode(&mut bytes).expect("encode");
        assert_eq!(length, record.encoded_len());
        assert_eq!(record_len(record.op()), Some(length));
        assert_eq!(CtlRecord::decode(&bytes[..length]), Ok(record));
    }
}

#[test]
fn native_record_admission_is_exact_and_bounded_for_every_selector() {
    let sizes = [
        REGISTER_LEN,
        GRANT_LEN,
        BEGIN_LEN,
        FINISH_LEN,
        READ_RESIDENT_LEN,
        PAGE_BYTES_LEN,
        REVOKE_LEN,
        CHECK_WRITE_LEN,
        FORGET_LEN,
    ];
    for op in 0..=u16::MAX {
        let expected = op
            .checked_sub(CTL_REGISTER)
            .and_then(|index| sizes.get(usize::from(index)))
            .copied();
        assert_eq!(record_len(op), expected);
        if let Some(size) = record_len(op) {
            assert!((CTL_HEADER_LEN..=GRANT_LEN).contains(&size));
        }
    }
}

#[test]
fn text_and_writers_exclude_each_other_until_last_grant() {
    let mut ctl = ctl();
    let (b, seq, _) = ctl
        .grant(key(8, 1), GRANT_PRIVATE, 8192, 0, 4096, 1)
        .unwrap();
    let writer = ctl.begin(b, BEGIN_WRITE, seq, 0, 1, 1).unwrap();
    assert_eq!(ctl.hold(b, seq, GrantAccess::Text), Err(CtlError::TextBusy));
    ctl.finish(writer, FINISH_ABORT, 8192, 0).unwrap();
    ctl.hold(b, seq, GrantAccess::Writer).unwrap();
    assert_eq!(ctl.hold(b, seq, GrantAccess::Text), Err(CtlError::TextBusy));
    ctl.unhold(b, GrantAccess::Writer);
    ctl.hold(b, seq, GrantAccess::Text).unwrap();
    ctl.hold(b, seq, GrantAccess::Text).unwrap();
    ctl.unhold(b, GrantAccess::Text);
    ctl.hold(b, seq, GrantAccess::Read).unwrap();
    assert_eq!(ctl.check_write(b), Err(CtlError::TextBusy));
    assert_eq!(
        ctl.hold(b, seq, GrantAccess::Writer),
        Err(CtlError::TextBusy)
    );
    assert_eq!(
        ctl.begin(b, BEGIN_RESIZE, seq, 0, 0, 0),
        Err(CtlError::TextBusy)
    );
    assert_eq!(
        ctl.begin(b, BEGIN_WRITE, seq, 0, 1, 1),
        Err(CtlError::TextBusy)
    );
    let before = ctl.entry(b).unwrap();
    let metadata = ctl.begin(b, BEGIN_AUTH, seq, 0, 0, 0).unwrap();
    let pending = ctl.entry(b).unwrap();
    assert!(pending.auth_pending);
    assert_ne!(before.auth_seq, pending.auth_seq);
    assert_eq!(ctl.finish(metadata, FINISH_ABORT, 0, 0), Ok(seq));
    let published = ctl.entry(b).unwrap();
    assert!(!published.auth_pending);
    assert_eq!(pending.auth_seq, published.auth_seq);
    assert_eq!(
        (before.seq, before.size, before.lease),
        (published.seq, published.size, published.lease)
    );
    ctl.unhold(b, GrantAccess::Text);
    ctl.check_write(b).unwrap();
    let token = ctl.begin(b, BEGIN_WRITE, seq, 0, 1, 1).unwrap();
    ctl.finish(token, FINISH_COMMIT, 8192, 1).unwrap();
    assert_eq!(ctl.hold(b, seq, GrantAccess::Text), Err(CtlError::Stale));
}

#[test]
fn bad_header_op_reserved_and_lengths_are_rejected() {
    let record = CtlRecord::Revoke { ctl: 3, errno: 5 };
    let mut bytes = [0u8; REVOKE_LEN];
    record.encode(&mut bytes).expect("encode");
    let mut bad = bytes;
    bad[0] = 2;
    assert_eq!(CtlRecord::decode(&bad), Err(CtlError::BadVersion));
    let mut bad = bytes;
    bad[2] = 0xff;
    assert_eq!(CtlRecord::decode(&bad), Err(CtlError::BadOp));
    let mut bad = bytes;
    bad[4] = 1;
    assert_eq!(CtlRecord::decode(&bad), Err(CtlError::BadReserved));
    assert_eq!(
        CtlRecord::decode(&bytes[..REVOKE_LEN - 1]),
        Err(CtlError::TooShort)
    );
    let mut trailing = [0u8; REVOKE_LEN + 1];
    trailing[..REVOKE_LEN].copy_from_slice(&bytes);
    assert_eq!(CtlRecord::decode(&trailing), Err(CtlError::Invalid));
    let mut forget = [0; FORGET_LEN];
    CtlRecord::Forget { ctl: 3, backing: 1 }
        .encode(&mut forget)
        .unwrap();
    assert_eq!(
        CtlRecord::decode(&forget[..REVOKE_LEN]),
        Err(CtlError::TooShort)
    );
    forget[12] = 1;
    assert_eq!(CtlRecord::decode(&forget), Err(CtlError::BadReserved));
    forget[12] = 0;
    forget[16] = 0;
    assert_eq!(CtlRecord::decode(&forget), Err(CtlError::Invalid));
}

#[test]
fn a_live_key_keeps_one_backing_and_a_new_key_gets_a_new_one() {
    let mut ctl = ctl();
    let first = ctl
        .grant(key(11, 5), GRANT_SHARED, 8192, 0, 4096, 3)
        .expect("grant");
    let again = ctl
        .grant(key(11, 5), GRANT_SHARED, 8192, 0, 4096, 3)
        .expect("regrant");
    assert_eq!(
        first, again,
        "the same live key returns the same backing/seq/lease"
    );
    let other = ctl
        .grant(key(12, 1), GRANT_PRIVATE, 4096, 0, 4096, 3)
        .expect("second");
    assert_ne!(first.0, other.0);
    assert_ne!(first.2, other.2);
    assert_eq!(ctl.len(), 2);
    assert_eq!(
        ctl.grant(key(11, 5), GRANT_SHARED, 4097, 0, 4096, 3),
        Err(CtlError::Stale),
        "a size change is a stale key, not a silent replacement"
    );
}

#[test]
fn delayed_page_cannot_cross_commit_release_or_provider_restart() {
    let mut ctl = ctl();
    let file = key(20, 1);
    let (id, seq, lease) = ctl.grant(file, GRANT_PRIVATE, 4096, 0, 4096, 1).unwrap();
    let valid = |ctl: &BackingCtl| ctl.validate_page(id, file, lease, seq, 4096);
    assert_eq!(valid(&ctl), Ok(()));
    assert_eq!(
        ctl.validate_page(id, key(20, 2), lease, seq, 4096),
        Err(CtlError::Stale)
    );
    let token = ctl.begin(id, BEGIN_WRITE, seq, 16, 17, 1).unwrap();
    assert_eq!(valid(&ctl), Err(CtlError::Busy));
    assert_eq!(
        ctl.begin(id, BEGIN_RESIZE, seq, 0, 10, 0),
        Err(CtlError::Busy)
    );
    ctl.finish(token, FINISH_ABORT, 0, 0).unwrap();
    assert_eq!(valid(&ctl), Ok(()));
    let token = ctl.begin(id, BEGIN_WRITE, seq, 16, 17, 1).unwrap();
    let next = ctl.finish(token, FINISH_COMMIT, 4096, 1).unwrap();
    assert_eq!(valid(&ctl), Err(CtlError::Stale));
    assert_eq!(ctl.validate_page(id, file, lease, next, 4096), Ok(()));
    ctl.close(id).unwrap();
    ctl.release(id, lease).unwrap();
    assert_eq!(valid(&ctl), Err(CtlError::Released));
    let (new, _, _) = ctl.grant(file, GRANT_PRIVATE, 4096, 0, 4096, 1).unwrap();
    assert_ne!(id, new);
    ctl.revoke();
    assert_eq!(valid(&ctl), Err(CtlError::Removed));
    let mut restarted = BackingCtl::new(file.provider.get() + 1).unwrap();
    assert_eq!(
        restarted.grant(file, GRANT_PRIVATE, 4096, 0, 4096, 1),
        Err(CtlError::Invalid)
    );
}

#[test]
fn commit_advances_the_sequence_once_and_abort_does_not() {
    let mut ctl = ctl();
    let (backing, seq, _lease) = ctl
        .grant(key(21, 1), GRANT_PRIVATE, 4096, 0, 4096, 3)
        .expect("grant");
    let token = ctl
        .begin(backing, BEGIN_WRITE, seq, 0, 512, 512)
        .expect("begin");
    assert_eq!(ctl.finish(token, FINISH_ABORT, 0, 0), Ok(seq));
    assert_eq!(ctl.entry(backing).expect("entry").seq, seq);
    let token = ctl
        .begin(backing, BEGIN_WRITE, seq, 0, 512, 512)
        .expect("begin retry");
    assert_eq!(ctl.finish(token, FINISH_COMMIT, 0, 512), Ok(seq + 1));
    assert_eq!(ctl.entry(backing).expect("entry").seq, seq + 1);
    assert_eq!(
        ctl.begin(backing, BEGIN_WRITE, seq, 0, 512, 512),
        Err(CtlError::Stale),
        "the prior sequence is stale after commit"
    );
    assert_eq!(
        ctl.finish(token, FINISH_COMMIT, 0, 512),
        Err(CtlError::Stale),
        "a token finishes exactly once"
    );
}

#[test]
fn extending_write_publishes_size_for_the_next_grant() {
    let mut ctl = ctl();
    let (backing, seq, lease) = ctl
        .grant(key(24, 1), GRANT_PRIVATE, 8192, 0, 8192, 3)
        .expect("grant");
    let token = ctl
        .begin(backing, BEGIN_WRITE, seq, 8192, 12288, 4096)
        .expect("extending write");
    assert_eq!(ctl.finish(token, FINISH_COMMIT, 12288, 4096), Ok(seq + 1));
    assert_eq!(ctl.entry(backing).expect("entry").size, 12288);
    assert_eq!(
        ctl.grant(key(24, 1), GRANT_PRIVATE, 12288, 8192, 4096, 3),
        Ok((backing, seq + 1, lease))
    );
}

#[test]
fn resize_commit_updates_size_and_poison_is_terminal() {
    let mut ctl = ctl();
    let (backing, seq, _lease) = ctl
        .grant(key(22, 1), GRANT_PRIVATE, 4096, 0, 4096, 3)
        .expect("grant");
    let token = ctl
        .begin(backing, BEGIN_RESIZE, seq, 0, 0, 0)
        .expect("begin resize");
    assert_eq!(ctl.finish(token, FINISH_COMMIT, 8192, 0), Ok(seq + 1));
    assert_eq!(ctl.entry(backing).expect("entry").size, 8192);
    let token = ctl
        .begin(backing, BEGIN_RESIZE, seq + 1, 0, 0, 0)
        .expect("begin poison");
    assert_eq!(ctl.finish(token, FINISH_POISON, 0, 0), Ok(seq + 1));
    assert!(ctl.entry(backing).expect("entry").poisoned);
    assert_eq!(
        ctl.begin(backing, BEGIN_FLUSH, seq + 1, 0, 0, 0),
        Err(CtlError::Stale)
    );
    assert_eq!(
        ctl.grant(key(22, 1), GRANT_PRIVATE, 8192, 0, 4096, 3),
        Err(CtlError::Stale)
    );
}

#[test]
fn close_drains_and_release_requires_the_exact_lease_and_no_in_flight_work() {
    let mut ctl = ctl();
    let (backing, seq, lease) = ctl
        .grant(key(23, 1), GRANT_SHARED, 4096, 0, 4096, 3)
        .expect("grant");
    let token = ctl
        .begin(backing, BEGIN_FLUSH, seq, 0, 4096, 0)
        .expect("begin");
    ctl.close(backing).expect("close");
    assert_eq!(
        ctl.grant(key(23, 1), GRANT_SHARED, 4096, 0, 4096, 3),
        Err(CtlError::Draining)
    );
    let wrong = LeaseToken::new(lease.get() + 1).expect("lease");
    assert_eq!(ctl.release(backing, wrong), Err(CtlError::WrongLease));
    assert_eq!(ctl.release(backing, lease), Err(CtlError::Busy));
    assert_eq!(ctl.finish(token, FINISH_COMMIT, 0, 0), Ok(seq + 1));
    assert_eq!(ctl.release(backing, lease), Ok(()));
    assert!(ctl.is_empty());
    assert_eq!(ctl.entry(backing), None);
    assert_eq!(ctl.lookup(backing), Err(CtlError::Released));
    assert_eq!(ctl.lookup(backing + 1), Err(CtlError::Stale));
    let (fresh, _, new_lease) = ctl
        .grant(key(23, 1), GRANT_SHARED, 4096, 0, 4096, 3)
        .expect("reactivate after retirement");
    assert_ne!(fresh, backing);
    assert_ne!(lease, new_lease);
    assert_eq!(ctl.release(backing, lease), Err(CtlError::Stale));
    assert_eq!(ctl.entry(fresh).unwrap().lease, new_lease);
    for _ in 0..1024 {
        let (id, _, token) = ctl
            .grant(key(24, 1), GRANT_PRIVATE, 4096, 0, 4096, 1)
            .unwrap();
        ctl.close(id).unwrap();
        ctl.release(id, token).unwrap();
        assert_eq!(ctl.len(), 1);
    }
}

#[test]
fn revoke_removes_every_backing() {
    let mut ctl = ctl();
    ctl.grant(key(24, 1), GRANT_PRIVATE, 4096, 0, 4096, 3)
        .expect("grant a");
    ctl.grant(key(25, 1), GRANT_PRIVATE, 4096, 0, 4096, 3)
        .expect("grant b");
    ctl.revoke();
    assert!(ctl.is_empty());
    assert_eq!(ctl.entry(1), None);
    assert_eq!(ctl.lookup(1), Err(CtlError::Removed));
    assert_eq!(
        ctl.begin(1, BEGIN_RESIZE, 1, 0, 0, 0),
        Err(CtlError::Removed)
    );
    assert_eq!(
        ctl.grant(key(24, 1), GRANT_PRIVATE, 4096, 0, 4096, 3),
        Err(CtlError::Removed)
    );
}

#[test]
fn identity_and_range_validation_rejects_zero_and_overflow() {
    assert!(BackingCtl::new(0).is_none());
    let mut ctl = ctl();
    assert_eq!(
        ctl.grant(key(26, 1), GRANT_PRIVATE, 4096, u64::MAX - 1, 4096, 3),
        Err(CtlError::Invalid)
    );
    assert_eq!(
        ctl.grant(key(26, 1), 9, 4096, 0, 4096, 3),
        Err(CtlError::Invalid)
    );
    assert_eq!(
        ctl.grant(key(26, 1), GRANT_PRIVATE, 4096, 0, 0, 3),
        Err(CtlError::Invalid)
    );
}

impl CtlRecord {
    fn encoded_len(&self) -> usize {
        match self {
            Self::Register { .. } => REGISTER_LEN,
            Self::Grant { .. } => GRANT_LEN,
            Self::Begin { .. } => BEGIN_LEN,
            Self::Finish { .. } => FINISH_LEN,
            Self::ReadResident { .. } => READ_RESIDENT_LEN,
            Self::PageBytes { .. } => PAGE_BYTES_LEN,
            Self::Revoke { .. } => REVOKE_LEN,
            Self::CheckWrite { .. } => CHECK_WRITE_LEN,
            Self::Forget { .. } => FORGET_LEN,
        }
    }
}
