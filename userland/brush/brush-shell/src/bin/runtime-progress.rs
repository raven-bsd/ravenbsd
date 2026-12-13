// SPDX-License-Identifier: MIT
// Copyright (c) 2024 reuben olinsky

//! Native executor/child-wait regression fixture; not installed in release images.

use std::time::Duration;

#[path = "../runtime.rs"]
mod shell_runtime;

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

fn eventfd_wakes() {
    // SAFETY: all descriptors are checked and every pointer names a live exact-size buffer.
    unsafe {
        let fd = eventfd(0, 0);
        let queue = epoll_create1(0);
        assert!(fd >= 0 && queue >= 0);
        let mut event = PollEvent {
            events: 0x8000_0001,
            data: 73,
        };
        assert_eq!(epoll_ctl(queue, 1, fd, &mut event), 0);
        for sequence in 1..=2 {
            assert_eq!(write(fd, 1u64.to_ne_bytes().as_ptr(), 8), 8);
            let count = epoll_wait(queue, &mut event, 1, 100);
            println!("native-eventfd: write={sequence} ready={count}");
            assert_eq!(count, 1, "eventfd write did not wake edge-triggered poll");
        }
        assert_eq!(close(queue), 0);
        assert_eq!(close(fd), 0);
    }
    println!("native-runtime: ok");
}

fn main() {
    if std::env::args().any(|arg| arg == "--eventfd") {
        return eventfd_wakes();
    }
    std::thread::spawn(|| 73)
        .join()
        .expect("native thread join");
    println!("native-runtime: thread join ok");
    let mut builder = if std::env::args().any(|arg| arg == "--current") {
        tokio::runtime::Builder::new_current_thread()
    } else {
        shell_runtime::builder()
    };
    builder.on_thread_start(|| {
        println!(
            "native-runtime: worker thread started {:?}",
            std::thread::current().id()
        );
    });
    let runtime = builder.enable_all().build().expect("native runtime");
    println!("native-runtime: built");
    runtime.block_on(async {
        println!("native-runtime: main timer begin");
        tokio::time::sleep(Duration::from_millis(10)).await;
        println!("native-runtime: main timer ok");
        let job = tokio::spawn(async {
            println!("native-runtime: worker timer begin");
            tokio::time::sleep(Duration::from_millis(10)).await;
            println!("native-runtime: worker timer ok");
            73
        });
        assert_eq!(job.await.expect("worker join"), 73);
        let mut child = std::process::Command::new("/bin/true")
            .spawn()
            .expect("spawn child");
        println!("native-runtime: child wait begin");
        loop {
            if let Some(status) = child.try_wait().expect("try_wait") {
                assert!(status.success());
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        println!("native-runtime: child wait ok");
    });
    println!("native-runtime: ok");
}
