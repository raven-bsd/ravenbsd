// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the managed backing identity and lease model.

use super::*;

fn key(incarnation: u64) -> FileKey {
    FileKey::new(ProviderId::new(7).expect("provider"), 42, incarnation).expect("key")
}

fn lease() -> LeaseToken {
    LeaseToken::new(9).expect("lease")
}

#[test]
fn zero_provider_incarnation_and_lease_are_rejected() {
    assert_eq!(ProviderId::new(0), None);
    assert_eq!(LeaseToken::new(0), None);
    assert_eq!(
        FileKey::new(ProviderId::new(1).expect("provider"), 1, 0),
        None
    );
}

#[test]
fn incarnation_is_part_of_the_key() {
    let first = key(1);
    let second = key(2);
    assert_ne!(first, second);
    let mut backing = FileBacking::new(first, 4096, 3, lease());
    assert_eq!(backing.begin(first, 3), Ok(()));
    backing.finish();
    assert_eq!(backing.begin(second, 3), Err(BackingError::Stale));
    assert_eq!(backing.begin(first, 4), Err(BackingError::Stale));
}

#[test]
fn closing_rejects_new_work_and_defers_release() {
    let mut backing = FileBacking::new(key(1), 8192, 5, lease());
    assert_eq!(backing.begin(key(1), 5), Ok(()));
    assert_eq!(backing.close(), Ok(()));
    assert_eq!(backing.state(), LeaseState::Closing);
    assert_eq!(backing.begin(key(1), 5), Err(BackingError::Draining));
    assert_eq!(backing.release(lease()), Err(BackingError::Busy));
    backing.finish();
    assert_eq!(backing.release(lease()), Ok(()));
    assert_eq!(backing.state(), LeaseState::Removed);
    assert_eq!(backing.release(lease()), Err(BackingError::Removed));
}

#[test]
fn wrong_lease_and_unclosed_release_are_rejected() {
    let mut backing = FileBacking::new(key(1), 4096, 0, lease());
    assert_eq!(
        backing.release(LeaseToken::new(10).expect("lease")),
        Err(BackingError::WrongLease)
    );
    assert_eq!(backing.release(lease()), Err(BackingError::Busy));
    assert_eq!(backing.state(), LeaseState::Routable);
    assert_eq!(backing.close(), Ok(()));
    assert_eq!(backing.release(lease()), Ok(()));
}
