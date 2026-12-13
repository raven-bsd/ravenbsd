// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host Linux ABI control for the same two-write native regression fixture.
#![cfg(target_os = "linux")]

#[repr(C)]
#[cfg_attr(target_arch = "x86_64", repr(packed))]
struct PollEvent {
    events: u32,
    data: u64,
}

unsafe extern "C" {
    fn eventfd(value: u32, flags: i32) -> i32;
    fn epoll_create1(flags: i32) -> i32;
    fn epoll_ctl(epfd: i32, op: i32, fd: i32, event: *mut PollEvent) -> i32;
    fn epoll_wait(epfd: i32, event: *mut PollEvent, count: i32, timeout: i32) -> i32;
    fn write(fd: i32, data: *const u8, size: usize) -> isize;
    fn close(fd: i32) -> i32;
}

#[test]
fn each_eventfd_write_can_wake_an_edge_wait_without_a_counter_read() {
    // SAFETY: descriptors are checked and pointers name live exact-size buffers.
    unsafe {
        let fd = eventfd(0, 0);
        let queue = epoll_create1(0);
        assert!(fd >= 0 && queue >= 0);
        let mut event = PollEvent {
            events: 0x8000_0001,
            data: 73,
        };
        assert_eq!(epoll_ctl(queue, 1, fd, &mut event), 0);
        for _ in 0..2 {
            assert_eq!(write(fd, 1u64.to_ne_bytes().as_ptr(), 8), 8);
            assert_eq!(epoll_wait(queue, &mut event, 1, 100), 1);
        }
        assert_eq!(close(queue), 0);
        assert_eq!(close(fd), 0);
    }
}
