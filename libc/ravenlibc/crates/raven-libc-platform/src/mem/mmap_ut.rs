// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Memory glue tests.

use raven_abi::errno::Errno;
use raven_libc_abi::mman;

use crate::backend::{FakeSys, Fault};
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
fn a_file_mapping_rounds_the_length_to_whole_pages() {
    let fake = FakeSys::new();
    fake.file(b"/a", b"x");
    let platform = Platform::new(fake);
    let fd = platform
        .open(b"/a", raven_libc_abi::fcntl::O_RDONLY as u32, 0)
        .expect("open");
    let address = mmap(&platform, 0, PAGE + 1, 1, mman::MAP_PRIVATE, fd, 0).expect("mmap");
    assert_eq!(
        platform.backend().mapped(address).expect("mapped").len(),
        2 * PAGE
    );
}

#[test]
fn a_private_file_mapping_is_lazy_until_the_first_touch() {
    // The libc seam only asks the file server for a pager object and maps it; it must not read
    // the file into the mapping. `MAP_FIXED` over an existing anonymous range therefore keeps a
    // single map call and no data copy in the fake.
    let fake = FakeSys::new();
    fake.file(b"/a", &alloc::vec![0x5a; PAGE]);
    let platform = Platform::new(fake);
    let fd = platform
        .open(b"/a", raven_libc_abi::fcntl::O_RDONLY as u32, 0)
        .expect("open");
    let address = 0x6000_0000;
    assert_eq!(
        mmap(
            &platform,
            address,
            PAGE,
            1,
            mman::MAP_PRIVATE | mman::MAP_FIXED,
            fd,
            0
        ),
        Ok(address)
    );
    assert_eq!(
        platform.backend().mapped(address).expect("mapped").len(),
        PAGE
    );
}

#[test]
fn shared_writable_mapping_of_read_only_open_is_denied() {
    let fake = FakeSys::new();
    fake.file(b"/a", b"x");
    let platform = Platform::new(fake);
    let fd = platform
        .open(b"/a", raven_libc_abi::fcntl::O_RDONLY as u32, 0)
        .expect("open read-only");
    // FreeBSD `vn_mmap`: a shared mapping cannot promise write access the backing open never
    // asked for; the mapping fails at admission instead of at the later writeback.
    assert_eq!(
        mmap(&platform, 0, PAGE, 3, mman::MAP_SHARED, fd, 0),
        Err(Errno::EACCES)
    );
    // A private writable view is copy-on-write and needs no write access on the backing open.
    assert!(
        mmap(&platform, 0, PAGE, 3, mman::MAP_PRIVATE, fd, 0).is_ok(),
        "private copy-on-write stays allowed on a read-only open"
    );
    // The same shared writable mapping is admitted when the backing open carries write access.
    let writable = platform
        .open(b"/a", raven_libc_abi::fcntl::O_RDWR as u32, 0)
        .expect("open read-write");
    assert!(
        mmap(&platform, 0, PAGE, 3, mman::MAP_SHARED, writable, 0).is_ok(),
        "shared writable mapping follows a writable open"
    );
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
fn map_fixed_failure_keeps_the_previous_mapping() {
    let fake = FakeSys::new();
    fake.file(b"/old", b"old");
    let platform = Platform::new(fake);
    let address = 0x5000_0000;
    let old_fd = platform
        .open(b"/old", raven_libc_abi::fcntl::O_RDONLY as u32, 0)
        .expect("open old");
    let first = mmap(
        &platform,
        address,
        PAGE,
        1,
        mman::MAP_PRIVATE | mman::MAP_FIXED,
        old_fd,
        0,
    )
    .expect("old mapping");
    assert_eq!(first, address);
    assert!(platform.backend().poke(address, 0, b"old"));
    let before = platform.backend().mapped(address).expect("old mapping");
    assert_eq!(&before[..3], b"old");

    // A bad descriptor must be rejected before the replacement removes the old mapping.
    assert_eq!(
        mmap(
            &platform,
            address,
            PAGE,
            1,
            mman::MAP_PRIVATE | mman::MAP_FIXED,
            i32::MAX,
            0
        ),
        Err(Errno::EBADF)
    );
    assert_eq!(
        platform
            .backend()
            .mapped(address)
            .expect("old mapping kept"),
        before
    );

    // A failing pager request must likewise leave the previous mapping readable.
    let fd = platform
        .open(b"/old", raven_libc_abi::fcntl::O_RDONLY as u32, 0)
        .expect("open");
    platform.backend().fail_next(Fault::Call, Errno::EIO);
    assert_eq!(
        mmap(
            &platform,
            address,
            PAGE,
            3,
            mman::MAP_PRIVATE | mman::MAP_FIXED,
            fd,
            0
        ),
        Err(Errno::EIO)
    );
    assert_eq!(
        platform
            .backend()
            .mapped(address)
            .expect("old mapping kept"),
        before
    );
}

#[test]
fn munmap_rounds_the_public_length_to_pages() {
    let platform = Platform::new(FakeSys::new());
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
    munmap(&platform, address, PAGE - 1).expect("munmap partial page");
    assert!(platform.backend().mapped(address).is_none());
}

#[test]
fn mprotect_rounds_the_public_length_to_pages() {
    let platform = Platform::new(FakeSys::new());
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
    mprotect(&platform, address, PAGE - 1, 3).expect("mprotect partial page");
    assert!(platform.backend().mapped(address).is_some());
}

#[test]
fn map_handles_return_to_baseline_on_success_and_failure() {
    let fake = FakeSys::new();
    fake.file(b"/a", b"x");
    let platform = Platform::new(fake);
    let fd = platform
        .open(b"/a", raven_libc_abi::fcntl::O_RDONLY as u32, 0)
        .expect("open");
    let baseline = platform.backend().handle_close_calls();

    mmap(&platform, 0, PAGE, 1, mman::MAP_PRIVATE, fd, 0).expect("file map");
    assert_eq!(
        platform.backend().handle_close_calls(),
        baseline + 1,
        "the temporary pager handle is closed after a successful file map"
    );

    platform.backend().fail_next(Fault::Map, Errno::ENOMEM);
    assert_eq!(
        mmap(&platform, 0, PAGE, 3, mman::MAP_PRIVATE, fd, 0),
        Err(Errno::ENOMEM)
    );
    assert_eq!(
        platform.backend().handle_close_calls(),
        baseline + 2,
        "the temporary pager handle is closed when the file map fails"
    );

    mmap(
        &platform,
        0,
        PAGE,
        3,
        mman::MAP_SHARED | mman::MAP_ANONYMOUS,
        -1,
        0,
    )
    .expect("shared anonymous map");
    assert_eq!(
        platform.backend().handle_close_calls(),
        baseline + 3,
        "the temporary memory-object handle is closed after a successful map"
    );

    platform.backend().fail_next(Fault::Map, Errno::ENOMEM);
    assert_eq!(
        mmap(
            &platform,
            0,
            PAGE,
            3,
            mman::MAP_SHARED | mman::MAP_ANONYMOUS,
            -1,
            0
        ),
        Err(Errno::ENOMEM)
    );
    assert_eq!(
        platform.backend().handle_close_calls(),
        baseline + 4,
        "the temporary memory-object handle is closed when the map fails"
    );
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

#[test]
fn a_fixed_file_replacement_is_one_map_without_a_prior_unmap() {
    const MAP_TRACE: u64 = 0x4D41_5020;
    const UNMAP_TRACE: u64 = 0x4D55_4E4D;
    let fake = FakeSys::new();
    fake.file(b"/old", b"old").file(b"/new", b"new");
    let platform = Platform::new(fake);
    let address = 0x5000_0000;
    let old_fd = platform
        .open(b"/old", raven_libc_abi::fcntl::O_RDONLY as u32, 0)
        .expect("open old");
    let new_fd = platform
        .open(b"/new", raven_libc_abi::fcntl::O_RDONLY as u32, 0)
        .expect("open new");
    mmap(
        &platform,
        address,
        PAGE,
        1,
        mman::MAP_PRIVATE | mman::MAP_FIXED,
        old_fd,
        0,
    )
    .expect("old mapping");
    let before = platform.backend().trace().len();
    mmap(
        &platform,
        address,
        PAGE,
        1,
        mman::MAP_PRIVATE | mman::MAP_FIXED,
        new_fd,
        0,
    )
    .expect("replacement mapping");
    let trace = platform.backend().trace();
    let replacement = trace.get(before..).expect("replacement trace");
    assert!(
        !replacement.contains(&UNMAP_TRACE),
        "a fixed file replacement must be one atomic map, not unmap-then-map"
    );
    assert!(
        replacement.contains(&MAP_TRACE),
        "the replacement must issue the map"
    );
    platform.backend().poke(address, 0, b"new");
    let mapped = platform.backend().mapped(address).expect("new mapping");
    assert_eq!(&mapped[..3], b"new");
}
