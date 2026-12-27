// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host execution of the kernel's actual HDMI parser/snapshot/repaint path.
#![allow(dead_code)]
extern crate alloc;

pub use raven_fb::{cell, pixel, present, text};

#[path = "../../../../kernel/src/arch/aarch64/fb_output.rs"]
mod output;

mod arch {
    pub const HHDM_BASE: u64 = 0;
    pub mod console {
        pub static IRQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        pub fn irq_line() -> u32 {
            IRQ.load(std::sync::atomic::Ordering::Acquire)
        }
    }
    pub use crate::fb;
}
pub mod fb {
    pub use crate::output::write_text;
}
mod process {
    pub struct Process {
        pub id: u64,
        pub signal_waiters: crate::sched::wait::WaitQueue,
    }
    impl Process {
        pub fn has_pending_signal(&self) -> bool {
            false
        }
    }
    pub fn current() -> Option<Process> {
        None
    }
}
#[path = "../../../../kernel/src/arch/aarch64/serial.rs"]
mod serial;

mod sync {
    use std::cell::Cell;
    thread_local! { static HELD: Cell<usize> = const { Cell::new(0) }; }
    pub fn held() -> usize {
        HELD.with(Cell::get)
    }
    pub struct IrqSpinLock<T>(std::sync::Mutex<T>);
    pub struct Guard<'a, T>(std::sync::MutexGuard<'a, T>);
    impl<T> IrqSpinLock<T> {
        pub const fn new(value: T) -> Self {
            Self(std::sync::Mutex::new(value))
        }
        pub fn lock(&self) -> Guard<'_, T> {
            let lock = self.0.lock().unwrap();
            HELD.with(|depth| depth.set(depth.get() + 1));
            Guard(lock)
        }
    }
    impl<T> std::ops::Deref for Guard<'_, T> {
        type Target = T;
        fn deref(&self) -> &T {
            &self.0
        }
    }
    impl<T> std::ops::DerefMut for Guard<'_, T> {
        fn deref_mut(&mut self) -> &mut T {
            &mut self.0
        }
    }
    impl<T> Drop for Guard<'_, T> {
        fn drop(&mut self) {
            HELD.with(|depth| depth.set(depth.get() - 1));
        }
    }
}

mod sched {
    use raven_abi::errno::Errno;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    pub static BLOCKS: AtomicUsize = AtomicUsize::new(0);
    pub static SLEEPS: AtomicUsize = AtomicUsize::new(0);
    pub static FAIL_SPAWN: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    pub static SPAWNS: AtomicUsize = AtomicUsize::new(0);
    pub struct Thread {
        pub id: u64,
        pending: Mutex<bool>,
        wake: Condvar,
    }
    thread_local! {
        static CURRENT: Arc<Thread> = Arc::new(Thread {
            id: NEXT.fetch_add(1, Ordering::SeqCst),
            pending: Mutex::new(false), wake: Condvar::new(),
        });
    }
    pub fn current_thread() -> Option<Arc<Thread>> {
        Some(CURRENT.with(Arc::clone))
    }
    pub fn begin_block() -> Result<u64, Errno> {
        *current_thread().unwrap().pending.lock().unwrap() = false;
        Ok(1)
    }
    pub fn end_block(_: u64) {}
    pub use begin_block as begin_block_interruptible;
    pub static KICK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    pub fn take_kick() -> bool {
        KICK.swap(false, Ordering::SeqCst)
    }
    pub fn add_sleep(_: u64, _: u64, _: isize) {}
    pub fn block_current() -> isize {
        assert_eq!(crate::sync::held(), 0, "sleep under IRQ lock");
        BLOCKS.fetch_add(1, Ordering::SeqCst);
        let thread = current_thread().unwrap();
        let pending = thread.pending.lock().unwrap();
        drop(
            thread
                .wake
                .wait_while(pending, |pending| !*pending)
                .unwrap(),
        );
        0
    }
    pub fn spawn_kernel(_: &str, entry: fn()) -> Result<Arc<Thread>, Errno> {
        if FAIL_SPAWN.swap(false, Ordering::SeqCst) {
            return Err(Errno::ENOMEM);
        }
        SPAWNS.fetch_add(1, Ordering::SeqCst);
        std::thread::spawn(entry);
        Ok(current_thread().unwrap())
    }
    pub mod sleep {
        pub fn sleep_ns(ns: u64) -> isize {
            super::SLEEPS.fetch_add(1, super::Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_nanos(ns));
            0
        }
    }
    pub mod wait {
        use super::*;
        pub struct WaitQueue(Mutex<Vec<Arc<Thread>>>);
        impl WaitQueue {
            pub const fn new() -> Self {
                Self(Mutex::new(Vec::new()))
            }
            pub fn enqueue_if(
                &self,
                _: u64,
                _: u64,
                condition: impl FnOnce() -> Result<bool, Errno>,
            ) -> Result<bool, Errno> {
                let mut queue = self.0.lock().unwrap();
                if !condition()? {
                    return Ok(false);
                }
                queue.push(current_thread().unwrap());
                Ok(true)
            }
            pub fn wake(&self, _: u64, _: u64, _: usize) {
                for thread in self.0.lock().unwrap().drain(..) {
                    *thread.pending.lock().unwrap() = true;
                    thread.wake.notify_one();
                }
            }
            pub fn remove(&self, _: u64, _: u64, id: u64) {
                self.0.lock().unwrap().retain(|t| t.id != id);
            }
            pub fn len(&self) -> usize {
                self.0.lock().unwrap().len()
            }
            pub fn wake_one(&self, _: u64, _: u64) {
                if let Some(thread) = self.0.lock().unwrap().pop() {
                    *thread.pending.lock().unwrap() = true;
                    thread.wake.notify_one();
                }
            }
        }
    }
}

mod time {
    pub fn now_ns() -> u64 {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_nanos() as u64
    }
}

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
static DEFERRED: AtomicBool = AtomicBool::new(false);
static PAINTS: AtomicUsize = AtomicUsize::new(0);
static CLEANED: AtomicUsize = AtomicUsize::new(0);
static PANIC_IN_CLEAN: AtomicBool = AtomicBool::new(false);
static PAUSE: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

fn clean_region(base: usize, pitch: u32, bpp: usize, region: present::DirtyRect) {
    clean_region_lines(base, pitch, bpp, region);
    barrier();
}

fn clean_region_lines(_: usize, _: u32, bpp: usize, region: present::DirtyRect) {
    assert_eq!(
        region.height, 1,
        "staged presentation must commit complete scanlines"
    );
    assert!(region.width > 0);
    if PANIC_IN_CLEAN.swap(false, Ordering::SeqCst) {
        // Model entry to log::panic while this thread already holds the terminal IRQ lock.
        // The real Serial implementation must still reach PL011 without re-entering HDMI.
        assert!(sync::held() > 0);
        serial::enter_emergency();
        let mut serial = serial::EmergencySerial;
        std::fmt::Write::write_str(&mut serial, "panic recovery").unwrap();
    }
    if DEFERRED.load(Ordering::SeqCst) {
        assert_eq!(sync::held(), 0, "physical repaint ran under an IRQ lock");
    }
    CLEANED.fetch_add(
        (region.width * region.height) as usize * bpp,
        Ordering::SeqCst,
    );
}

fn barrier() {
    PAINTS.fetch_add(1, Ordering::SeqCst);
    let pause = PAUSE.0.lock().unwrap();
    drop(PAUSE.1.wait_while(pause, |pause| *pause).unwrap());
}

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;
