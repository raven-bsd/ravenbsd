// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

#[test]
fn read_open_only_retries_when_its_own_provider_was_retired() {
    let table = table();
    let walk = MountWalk::new(table.clone());
    let other = MountWalk::new(table.clone());
    let old = walk.resolve("/usr/lib/firmware/inventory").unwrap().0;
    let active = other.resolve("/other/file").unwrap().0;
    walk.resolve("/other/file").unwrap();
    let read = OpenFlags::from_linux(
        raven_proto_fs::O_RDONLY | raven_proto_fs::O_NOFOLLOW | raven_proto_fs::flags::O_NONBLOCK,
    )
    .unwrap();
    for error in [Errno::EPERM, Errno::ESTALE] {
        assert_eq!(walk.open_error(old, read, error), error);
    }
    table.lock().replace_root("ufs:").unwrap();
    assert!(table.lock().get(old).is_some(), "lease preserves old row");
    for error in [Errno::EPERM, Errno::ESTALE] {
        assert_eq!(walk.open_error(old, read, error), Errno::EAGAIN);
        assert_eq!(walk.open_error(active, read, error), error);
        assert_eq!(other.open_error(old, read, error), error);
        for flags in [
            OpenFlags::EXEC,
            OpenFlags::READ_WRITE,
            OpenFlags::from_linux(raven_proto_fs::O_CREAT).unwrap(),
        ] {
            assert_eq!(walk.open_error(old, flags, error), error);
        }
    }
    for error in [Errno::EACCES, Errno::EIO, Errno::ENOENT] {
        assert_eq!(walk.open_error(old, read, error), error);
    }
}

fn table() -> Arc<SpinLock<MountTable>> {
    let mut table = MountTable::new();
    table.mount("/", "initfs:").unwrap();
    table.mount("/slow", "slow:").unwrap();
    table.mount("/other", "other:").unwrap();
    Arc::new(SpinLock::new(table))
}

#[test]
fn each_worker_shares_only_the_published_routes() {
    let table = table();
    let view = table.lock().snapshot();
    let initial = Arc::strong_count(&view);
    let mut walk = MountWalk::new(table.clone());
    assert_eq!(Arc::strong_count(&view), initial + 1);
    // Sharing the published view alone should cost one pointer. No
    // mutable mount rows or per-walk copies of the lease counts.
    assert_eq!(size_of_val(&walk.view), size_of::<usize>());
    for _ in 0..100 {
        walk.refresh();
        assert_eq!(Arc::strong_count(&view), initial + 1);
    }
    let old = walk.resolve("/").unwrap().0;
    let new = table.lock().replace_root("ufs:").unwrap();
    assert_eq!(walk.get(old).unwrap().scheme, "initfs:");
    walk.refresh();
    assert_eq!(Arc::strong_count(&view), initial - 1);
    assert!(walk.get(old).is_none());
    assert_eq!(walk.resolve("/").unwrap().0, new);
}

#[test]
fn held_walk_blocks_only_its_mount_without_holding_the_table_lock() {
    let table = table();
    let mut walk = MountWalk::new(table.clone());
    let (id, _) = walk.resolve("/slow/file").unwrap();
    assert_eq!(walk.get(id).unwrap().scheme, "slow:");
    // This would deadlock under the bounded host gate if the walk retained its guard.
    let mut guard = table.lock();
    assert_eq!(
        guard.lease_count(id),
        1,
        "one lease despite repeated lookup"
    );
    assert_eq!(guard.umount("/slow"), Err(Errno::EBUSY));
    assert_eq!(guard.umount("/other"), Ok(()));
    drop(guard);
    walk.finish();
    assert_eq!(table.lock().umount("/slow"), Ok(()));
}

#[test]
fn removed_route_cannot_admit_a_late_walk_or_rebind_to_a_new_mount() {
    let table = table();
    let walk = MountWalk::new(table.clone());
    let old = walk.view.resolve("/slow/file").unwrap().0;
    table.lock().umount("/slow").unwrap();
    let new = table.lock().mount("/slow", "new:").unwrap();
    assert_ne!(old, new);
    assert_eq!(walk.resolve("/slow/file"), Err(Errno::ENOENT));
    assert!(walk.get(old).is_none());
    assert_eq!(table.lock().lease_total(), 0);
}

#[test]
fn error_return_drop_releases_all_cross_mount_walk_leases() {
    let table = table();
    {
        let walk = MountWalk::new(table.clone());
        walk.resolve("/slow/file").unwrap();
        walk.resolve("/other/file").unwrap();
        assert_eq!(table.lock().lease_total(), 2);
    }
    assert_eq!(table.lock().lease_total(), 0);
    table.lock().umount("/slow").unwrap();
    table.lock().umount("/other").unwrap();
}

#[test]
fn refreshing_a_worker_retires_old_leases_and_observes_new_routes() {
    let table = table();
    let mut walk = MountWalk::new(table.clone());
    walk.resolve("/slow/file").unwrap();
    table.lock().mount("/new", "new:").unwrap();
    walk.refresh();
    assert_eq!(table.lock().lease_total(), 0);
    let (id, _) = walk.resolve("/new/file").unwrap();
    assert_eq!(walk.get(id).unwrap().scheme, "new:");
}
