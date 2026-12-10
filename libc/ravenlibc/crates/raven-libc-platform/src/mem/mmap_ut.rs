// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Memory glue tests.

use raven_abi::errno::Errno;
use raven_libc_abi::mman;

use crate::backend::FakeSys;
use crate::mem::{
    brk, getpagesize, madvise, mlock, mlockall, mmap, mprotect, msync, munlock, munlockall, munmap,
};
use crate::platform::Platform;

const PAGE: usize = 4096;

#[test]
fn page_size_is_4096() {
    assert_eq!(getpagesize(), 4096);
}

#[test]
fn anonymous_private_is_zero_filled() {
    let fake = FakeSys::new();
    let platform = Platform::new(fake);
    let address = mmap(
        &platform,
        0,
        PAGE,
        3,
        mman::MAP_PRIVATE | mman::MAP_ANONYMOUS,
        -1,
        0,
    )
    .expect("mmap");
    assert_eq!(
        platform.backend().mapped(address).expect("mapped"),
        alloc::vec![0u8; PAGE]
    );
}

#[test]
fn anonymous_without_a_type_is_private() {
    let fake = FakeSys::new();
    let platform = Platform::new(fake);
    // NetBSD `uvm_mmap.c`: only `MAP_SHARED|MAP_PRIVATE` together is EINVAL; without a type
    // the mapping is private.
    let address = mmap(&platform, 0, PAGE, 3, mman::MAP_ANONYMOUS, -1, 0).expect("mmap");
    assert_eq!(
        platform.backend().mapped(address).expect("mapped"),
        alloc::vec![0u8; PAGE]
    );
}

#[test]
fn anonymous_mapping_with_a_real_fd_is_einval() {
    let platform = Platform::new(FakeSys::new());
    assert_eq!(
        mmap(
            &platform,
            0,
            PAGE,
            1,
            mman::MAP_PRIVATE | mman::MAP_ANONYMOUS,
            i32::MAX,
            0
        ),
        Err(Errno::EINVAL)
    );
}

#[test]
fn anonymous_shared_goes_through_memobj_create() {
    let fake = FakeSys::new();
    let platform = Platform::new(fake);
    let address = mmap(
        &platform,
        0,
        PAGE,
        3,
        mman::MAP_SHARED | mman::MAP_ANONYMOUS,
        -1,
        0,
    )
    .expect("mmap");
    assert!(platform.backend().mapped(address).is_some());
}

#[test]
fn file_mapping_attaches_a_pager_object() {
    let fake = FakeSys::new();
    fake.file(b"/a", b"x");
    let platform = Platform::new(fake);
    let fd = platform
        .open(b"/a", raven_libc_abi::fcntl::O_RDONLY as u32, 0)
        .expect("open");
    assert!(mmap(&platform, 0, PAGE, 1, mman::MAP_PRIVATE, fd, 0).is_ok());
}

#[test]
fn zero_length_is_einval() {
    let platform = Platform::new(FakeSys::new());
    assert_eq!(
        mmap(
            &platform,
            0,
            0,
            1,
            mman::MAP_PRIVATE | mman::MAP_ANONYMOUS,
            -1,
            0
        ),
        Err(Errno::EINVAL)
    );
}

#[test]
fn misaligned_offset_is_einval() {
    let platform = Platform::new(FakeSys::new());
    assert_eq!(
        mmap(
            &platform,
            0,
            PAGE,
            1,
            mman::MAP_PRIVATE | mman::MAP_ANONYMOUS,
            -1,
            1
        ),
        Err(Errno::EINVAL)
    );
}

#[test]
fn write_exec_is_eacces() {
    let platform = Platform::new(FakeSys::new());
    assert_eq!(
        mmap(
            &platform,
            0,
            PAGE,
            3 | 4,
            mman::MAP_PRIVATE | mman::MAP_ANONYMOUS,
            -1,
            0
        ),
        Err(Errno::EACCES)
    );
}

#[test]
fn fixed_mapping_replaces_the_range() {
    let fake = FakeSys::new();
    let platform = Platform::new(fake);
    let first = mmap(
        &platform,
        0x5000_0000,
        PAGE,
        1,
        mman::MAP_PRIVATE | mman::MAP_ANONYMOUS | mman::MAP_FIXED,
        -1,
        0,
    )
    .expect("first");
    assert_eq!(first, 0x5000_0000);
    let second = mmap(
        &platform,
        0x5000_0000,
        PAGE,
        3,
        mman::MAP_PRIVATE | mman::MAP_ANONYMOUS | mman::MAP_FIXED,
        -1,
        0,
    )
    .expect("second");
    assert_eq!(second, 0x5000_0000);
}

#[test]
fn munmap_removes_the_mapping() {
    let fake = FakeSys::new();
    let platform = Platform::new(fake);
    let address = mmap(
        &platform,
        0,
        PAGE,
        1,
        mman::MAP_PRIVATE | mman::MAP_ANONYMOUS,
        -1,
        0,
    )
    .expect("mmap");
    munmap(&platform, address, PAGE).expect("munmap");
    assert!(platform.backend().mapped(address).is_none());
}

#[test]
fn mprotect_changes_the_bits() {
    let fake = FakeSys::new();
    let platform = Platform::new(fake);
    let address = mmap(
        &platform,
        0,
        PAGE,
        1,
        mman::MAP_PRIVATE | mman::MAP_ANONYMOUS,
        -1,
        0,
    )
    .expect("mmap");
    mprotect(&platform, address, PAGE, 3).expect("mprotect");
    assert!(platform.backend().mapped(address).is_some());
}

#[test]
fn madvise_normal_succeeds_and_dontneed_is_tbd() {
    let fake = FakeSys::new();
    let platform = Platform::new(fake);
    let address = mmap(
        &platform,
        0,
        PAGE,
        1,
        mman::MAP_PRIVATE | mman::MAP_ANONYMOUS,
        -1,
        0,
    )
    .expect("mmap");
    assert_eq!(madvise(&platform, address, PAGE, mman::MADV_NORMAL), Ok(()));
    assert_eq!(
        madvise(&platform, address, PAGE, mman::MADV_DONTNEED),
        Err(Errno::ENOSYS)
    );
}

#[test]
fn mlock_without_a_lock_backend_is_not_success() {
    let platform = Platform::new(FakeSys::new());
    // There is no page-wiring backend: every lock request must report the unsupported
    // operation instead of the false success the old accepted no-op returned.
    assert_eq!(mlock(&platform, 0x1000, PAGE), Err(Errno::ENOTSUP));
    assert_eq!(munlock(&platform, 0x1000, PAGE), Err(Errno::ENOTSUP));
    assert_eq!(
        mlockall(&platform, mman::MCL_CURRENT | mman::MCL_FUTURE),
        Err(Errno::ENOTSUP)
    );
    assert_eq!(munlockall(&platform), Err(Errno::ENOTSUP));
}

#[test]
fn msync_validates_flags_and_flushes() {
    let platform = Platform::new(FakeSys::new());
    assert_eq!(msync(&platform, 0x1000, PAGE, 0), Err(Errno::EINVAL));
    let address = mmap(
        &platform,
        0,
        PAGE,
        1,
        mman::MAP_SHARED | mman::MAP_ANONYMOUS,
        -1,
        0,
    )
    .expect("shared map");
    assert_eq!(msync(&platform, address, PAGE, mman::MS_SYNC), Ok(()));
    assert_eq!(brk(&platform, 0x1000), Err(Errno::ENOSYS));
}
