// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Execute the actual kernel boot consumers with host threads, wait queues and mock hardware.

#![allow(dead_code)]

mod cmdline {
    pub use raven_cmdline::LogLevel;
}

#[path = "../../../../kernel/src/log/boot_output.rs"]
mod boot_output;

mod sync {
    pub struct IrqSpinLock<T>(std::sync::Mutex<T>);
    impl<T> IrqSpinLock<T> {
        pub const fn new(value: T) -> Self {
            Self(std::sync::Mutex::new(value))
        }
        pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
            self.0.lock().unwrap()
        }
    }
}

mod sched {
    use raven_abi::errno::Errno;
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::thread::JoinHandle;

    static NEXT: AtomicU64 = AtomicU64::new(1);
    pub static WORKERS: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());
    pub static STATE_WAITERS: AtomicUsize = AtomicUsize::new(0);
    pub static BLOCKS: AtomicUsize = AtomicUsize::new(0);

    pub struct Thread {
        pub id: u64,
        pending: Mutex<bool>,
        wake: Condvar,
    }
    impl Thread {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                id: NEXT.fetch_add(1, Ordering::SeqCst),
                pending: Mutex::new(false),
                wake: Condvar::new(),
            })
        }
    }
    thread_local! {
        static CURRENT: RefCell<Arc<Thread>> = RefCell::new(Thread::new());
        static CANCEL_NEXT: RefCell<bool> = const { RefCell::new(false) };
    }
    pub fn cancel_next_wait() {
        CANCEL_NEXT.with(|cancel| *cancel.borrow_mut() = true);
    }
    pub fn current_thread() -> Option<Arc<Thread>> {
        Some(CURRENT.with(|thread| Arc::clone(&thread.borrow())))
    }
    pub fn spawn_kernel(_: &str, entry: fn()) -> Result<Arc<Thread>, Errno> {
        let thread = Thread::new();
        let current = Arc::clone(&thread);
        let join = std::thread::spawn(move || {
            CURRENT.with(|slot| *slot.borrow_mut() = current);
            entry();
        });
        WORKERS.lock().unwrap().push(join);
        Ok(thread)
    }
    pub fn begin_block() -> Result<u64, Errno> {
        if CANCEL_NEXT.with(|cancel| cancel.replace(false)) {
            return Err(Errno::EINTR);
        }
        *current_thread().unwrap().pending.lock().unwrap() = false;
        Ok(1)
    }
    pub fn end_block(_: u64) {}
    pub fn block_current() -> isize {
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
    pub fn yield_now() {
        std::thread::yield_now();
    }
    pub mod sleep {
        pub fn sleep_ns(ns: u64) -> isize {
            std::thread::sleep(std::time::Duration::from_nanos(ns));
            0
        }
    }
    pub mod wait {
        use super::*;
        pub struct WaitQueue(Mutex<Vec<(u64, u64, Arc<Thread>)>>);
        impl WaitQueue {
            pub const fn new() -> Self {
                Self(Mutex::new(Vec::new()))
            }
            pub fn enqueue_if(
                &self,
                space: u64,
                key: u64,
                condition: impl FnOnce() -> Result<bool, Errno>,
            ) -> Result<bool, Errno> {
                let mut queue = self.0.lock().unwrap();
                if !condition()? {
                    return Ok(false);
                }
                queue.push((space, key, current_thread().unwrap()));
                if key == 2 {
                    STATE_WAITERS.fetch_add(1, Ordering::SeqCst);
                }
                Ok(true)
            }
            pub fn wake(&self, space: u64, key: u64, max: usize) {
                let mut queue = self.0.lock().unwrap();
                for _ in 0..max {
                    let Some(index) = queue.iter().position(|(s, k, _)| *s == space && *k == key)
                    else {
                        break;
                    };
                    let (_, _, thread) = queue.remove(index);
                    if key == 2 {
                        STATE_WAITERS.fetch_sub(1, Ordering::SeqCst);
                    }
                    *thread.pending.lock().unwrap() = true;
                    thread.wake.notify_one();
                }
            }
            pub fn remove(&self, space: u64, key: u64, id: u64) {
                let mut queue = self.0.lock().unwrap();
                if let Some(index) = queue
                    .iter()
                    .position(|(s, k, t)| *s == space && *k == key && t.id == id)
                {
                    queue.remove(index);
                    if key == 2 {
                        STATE_WAITERS.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            }
        }
    }
}

mod arch {
    pub mod aarch64 {
        pub mod fb {
            use raven_fb::{PixelFormat, ScreenBuffer, TextConsole};
            use std::sync::{Mutex, OnceLock};
            pub static COLUMNS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            pub fn columns() -> Option<u32> {
                let columns = COLUMNS.load(std::sync::atomic::Ordering::Acquire);
                (columns != 0).then_some(columns)
            }
            pub struct Display {
                pub stream: Vec<u8>,
                pub pixels: Vec<u8>,
                pub text: TextConsole,
                pub frames: usize,
                batching: bool,
            }
            pub fn display() -> &'static Mutex<Display> {
                static DISPLAY: OnceLock<Mutex<Display>> = OnceLock::new();
                DISPLAY.get_or_init(|| {
                    let mut pixels = vec![0; 864 * 480 * 4];
                    let mut screen = screen(&mut pixels);
                    let mut text = TextConsole::new(&screen).unwrap();
                    text.clear(&mut screen).unwrap();
                    Mutex::new(Display {
                        stream: Vec::new(),
                        pixels,
                        text,
                        frames: 0,
                        batching: false,
                    })
                })
            }
            pub fn screen(pixels: &mut [u8]) -> ScreenBuffer<'_> {
                ScreenBuffer {
                    pixels,
                    width: 864,
                    height: 480,
                    pitch: 864 * 4,
                    format: PixelFormat::Rgb888,
                }
            }
            pub fn begin_batch() {
                display().lock().unwrap().batching = true;
            }
            pub fn end_batch() {
                let mut display = display().lock().unwrap();
                display.batching = false;
                display.frames += 1;
            }
            pub fn write_text(bytes: &[u8]) {
                let mut display = display().lock().unwrap();
                display.stream.extend_from_slice(bytes);
                let Display { text, pixels, .. } = &mut *display;
                text.write(&mut screen(pixels), bytes).unwrap();
                if !display.batching {
                    display.frames += 1;
                }
            }
        }
        pub mod serial {
            use std::sync::atomic::{AtomicBool, Ordering};
            use std::sync::{Condvar, Mutex};
            pub static UART: Mutex<Vec<u8>> = Mutex::new(Vec::new());
            pub static STALL: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());
            pub static ENTERED: AtomicBool = AtomicBool::new(false);
            pub static DRAINED: AtomicBool = AtomicBool::new(false);
            pub fn write_uart_bytes(bytes: &[u8]) {
                ENTERED.store(true, Ordering::SeqCst);
                let gate = STALL.0.lock().unwrap();
                drop(STALL.1.wait_while(gate, |stall| *stall).unwrap());
                let mut uart = UART.lock().unwrap();
                for byte in bytes {
                    if *byte == b'\n' {
                        uart.push(b'\r');
                    }
                    uart.push(*byte);
                }
            }
            pub fn drain_tx() -> bool {
                DRAINED.store(true, Ordering::SeqCst);
                true
            }
            pub fn try_write_byte(byte: u8) -> bool {
                ENTERED.store(true, Ordering::SeqCst);
                if *STALL.0.lock().unwrap() {
                    return false;
                }
                UART.lock().unwrap().push(byte);
                true
            }
        }
    }
}

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;
