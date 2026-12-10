// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the file-backed POSIX shared memory seam.

use raven_abi::errno::Errno;
use raven_libc_abi::fcntl;

use crate::backend::FakeSys;
use crate::mem::mmap::getpagesize;
use crate::mem::shm::{
    SEM_PREFIX, path, sem_close, sem_open, sem_path, sem_unlink, shm_open, shm_unlink,
};
use crate::platform::Platform;

#[test]
fn names_map_into_the_tmp_prefix() {
    assert_eq!(path(b"/demo").expect("name"), b"/tmp/shm-demo".to_vec());
    assert_eq!(
        path(b"/a-b_c.1").expect("name"),
        b"/tmp/shm-a-b_c.1".to_vec()
    );
}

#[test]
fn bad_names_are_einval() {
    for name in [
        b"".as_slice(),
        b"demo",
        b"/",
        b"/a/b",
        b"/.",
        b"/..",
        b"/a\0b",
    ] {
        assert_eq!(path(name), Err(Errno::EINVAL), "name {name:?}");
    }
}

#[test]
fn create_reopen_and_unlink_round_trip() {
    let fake = FakeSys::new();
    fake.dir(b"/").dir(b"/tmp");
    let platform = Platform::new(fake);
    let create = (fcntl::O_RDWR | fcntl::O_CREAT) as u32;
    let fd = shm_open(&platform, b"/demo", create, 0o600).expect("create");
    assert!(fd >= 0);
    let reopen = shm_open(&platform, b"/demo", fcntl::O_RDWR as u32, 0).expect("reopen");
    assert!(reopen >= 0);
    assert_eq!(shm_unlink(&platform, b"/demo"), Ok(()));
    assert_eq!(
        shm_open(&platform, b"/demo", fcntl::O_RDWR as u32, 0),
        Err(Errno::ENOENT)
    );
}

#[test]
fn write_only_and_bad_names_are_rejected_before_open() {
    let fake = FakeSys::new();
    fake.dir(b"/tmp");
    let platform = Platform::new(fake);
    assert_eq!(
        shm_open(&platform, b"/demo", fcntl::O_WRONLY as u32, 0),
        Err(Errno::EINVAL)
    );
    assert_eq!(
        shm_open(
            &platform,
            b"bad",
            (fcntl::O_RDWR | fcntl::O_CREAT) as u32,
            0o600
        ),
        Err(Errno::EINVAL)
    );
}

fn read_path(platform: &Platform<FakeSys>, path: &[u8]) -> Vec<u8> {
    let fd = platform
        .open(path, fcntl::O_RDONLY as u32, 0)
        .expect("open for read");
    let mut data = [0u8; 64];
    let count = platform.read(fd, &mut data).expect("read");
    assert_eq!(platform.close(fd), Ok(()));
    data.get(..count).expect("count within buffer").to_vec()
}

fn header(value: u32, magic: u32) -> [u8; 32] {
    let mut bytes = [0u8; 32];
    bytes[..4].copy_from_slice(&value.to_ne_bytes());
    bytes[12..16].copy_from_slice(&magic.to_ne_bytes());
    bytes
}

#[test]
fn sem_names_map_into_the_freebsd_sem_prefix() {
    assert_eq!(sem_path(b"/demo").expect("name"), b"/tmp/SEMDdemo".to_vec());
    assert_eq!(
        sem_path(b"/a-b_c.1").expect("name"),
        b"/tmp/SEMDa-b_c.1".to_vec()
    );
    assert_eq!(SEM_PREFIX, b"/tmp/SEMD");
    for name in [
        b"".as_slice(),
        b"demo",
        b"/",
        b"/a/b",
        b"/.",
        b"/..",
        b"/a\0b",
    ] {
        assert_eq!(sem_path(name), Err(Errno::EINVAL), "name {name:?}");
    }
    let mut long = vec![b'a'; 4097];
    long[0] = b'/';
    assert_eq!(sem_path(&long), Err(Errno::ENAMETOOLONG));
}

#[test]
fn sem_create_map_close_and_unlink_round_trip() {
    let fake = FakeSys::new();
    fake.dir(b"/").dir(b"/tmp");
    let platform = Platform::new(fake);
    let image = header(5, 0x7365_6d32);
    let create = fcntl::O_CREAT as u32;
    let addr = sem_open(&platform, b"/demo", create, 0o600, &image).expect("create");
    assert!(addr >= 4096);
    assert_eq!(
        read_path(&platform, b"/tmp/SEMDdemo"),
        image.to_vec(),
        "the initial sem_t image is written to the backing file"
    );
    // The cached `file:/` root only: the mapping owns the backing reference and the source fd
    // is closed after the object is installed (FreeBSD `_sem_open`).
    assert_eq!(
        platform.backend().open_handles(),
        1,
        "the source fd is closed after the mapping"
    );

    assert_eq!(sem_close(&platform, addr), Ok(()));
    assert_eq!(
        platform.backend().open_handles(),
        1,
        "close releases the mapped object"
    );
    assert!(
        platform.backend().mapped(addr).is_none(),
        "mapping released"
    );

    let reopen = sem_open(&platform, b"/demo", 0, 0, &image).expect("reopen");
    assert_eq!(sem_close(&platform, reopen), Ok(()));
    assert_eq!(sem_unlink(&platform, b"/demo"), Ok(()));
    assert_eq!(
        sem_open(&platform, b"/demo", 0, 0, &image),
        Err(Errno::ENOENT)
    );
}

#[test]
fn shared_mapping_survives_fd_close_and_shares_one_object() {
    let fake = FakeSys::new();
    fake.dir(b"/").dir(b"/tmp");
    let platform = Platform::new(fake);
    let image = header(7, 0x7365_6d32);
    let create = fcntl::O_CREAT as u32;
    let addr = sem_open(&platform, b"/s974", create, 0o600, &image).expect("create");

    // FreeBSD `_sem_open` maps the object and then closes the source descriptor; the mapping,
    // not the descriptor, owns the view. Observed today: the backing fd is still open.
    assert_eq!(
        platform.backend().open_handles(),
        1,
        "the source fd must close after the mapping is installed"
    );
    let mapped = platform
        .backend()
        .mapped(addr)
        .expect("the mapping survives the source fd close");
    assert_eq!(mapped.len(), getpagesize() as usize);

    // Independent opens of one name share the backing object instead of a per-open pager.
    let again = sem_open(&platform, b"/s974", 0, 0, &image).expect("reopen");
    assert_eq!(
        again, addr,
        "independent opens of one name produce one object key"
    );
    assert_eq!(sem_close(&platform, again), Ok(()));
    assert_eq!(sem_close(&platform, addr), Ok(()));
}

#[test]
fn an_existing_semaphore_keeps_its_value_and_excl_is_eexist() {
    let fake = FakeSys::new();
    fake.dir(b"/").dir(b"/tmp");
    let platform = Platform::new(fake);
    let first = header(5, 0x7365_6d32);
    let second = header(9, 0x7365_6d32);
    let create = fcntl::O_CREAT as u32;
    let addr = sem_open(&platform, b"/keep", create, 0o600, &first).expect("create");
    assert_eq!(sem_close(&platform, addr), Ok(()));

    let again = sem_open(&platform, b"/keep", create, 0o600, &second).expect("reopen");
    assert_eq!(sem_close(&platform, again), Ok(()));
    assert_eq!(read_path(&platform, b"/tmp/SEMDkeep"), first.to_vec());

    let excl = create | fcntl::O_EXCL as u32;
    assert_eq!(
        sem_open(&platform, b"/keep", excl, 0o600, &second),
        Err(Errno::EEXIST)
    );
}

#[test]
fn sem_open_and_unlink_report_the_donor_errors() {
    let fake = FakeSys::new();
    fake.dir(b"/").dir(b"/tmp");
    let platform = Platform::new(fake);
    let image = header(1, 0x7365_6d32);
    assert_eq!(
        sem_open(&platform, b"missing-slash", 0, 0, &image),
        Err(Errno::EINVAL)
    );
    assert_eq!(
        sem_open(&platform, b"/x", fcntl::O_WRONLY as u32, 0, &image),
        Err(Errno::EINVAL)
    );
    assert_eq!(
        sem_open(&platform, b"/absent", 0, 0, &image),
        Err(Errno::ENOENT)
    );
    assert_eq!(sem_unlink(&platform, b"absent"), Err(Errno::ENOENT));
    assert_eq!(
        sem_close(&platform, 0x1234),
        Err(Errno::EINVAL),
        "unaligned handle"
    );
}
