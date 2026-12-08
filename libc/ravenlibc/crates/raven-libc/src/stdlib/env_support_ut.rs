// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! Host tests for the environment publication seam (S882 L-05).
//!
//! The fake platform provides the same pointer slot, reader count, mutation lock and allocator
//! contract as the shell, so the publication and lifetime logic is exercised without the target
//! `environ` symbol or heap.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ffi::c_char;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};
use core::time::Duration;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

use super::*;

/// A test platform with a plain pointer slot and a test-heap allocator.
struct FakeEnv {
    published: AtomicPtr<*mut c_char>,
    epoch: AtomicUsize,
    readers: [AtomicUsize; 2],
    fail_alloc: AtomicBool,
    lock: AtomicBool,
    released: Mutex<Vec<usize>>,
}

impl FakeEnv {
    fn new() -> Self {
        Self {
            published: AtomicPtr::new(core::ptr::null_mut()),
            epoch: AtomicUsize::new(0),
            readers: [AtomicUsize::new(0), AtomicUsize::new(0)],
            fail_alloc: AtomicBool::new(false),
            lock: AtomicBool::new(false),
            released: Mutex::new(Vec::new()),
        }
    }

    fn released(&self) -> Vec<usize> {
        match self.released.lock() {
            Ok(guard) => guard.clone(),
            Err(error) => error.into_inner().clone(),
        }
    }

    fn slot(&self) -> u8 {
        ((self.epoch.load(Ordering::Acquire) >> 1) & 1) as u8
    }

    fn readers(&self, slot: u8) -> &AtomicUsize {
        &self.readers[slot as usize]
    }
}

impl EnvPlatform for FakeEnv {
    fn published(&self) -> *mut *mut c_char {
        self.published.load(Ordering::Acquire)
    }

    fn publish(&self, array: *mut *mut c_char, free_old: bool) {
        let old_slot = self.slot();
        self.epoch.fetch_add(1, Ordering::AcqRel);
        let old = self.published.swap(array, Ordering::AcqRel);
        self.epoch.fetch_add(1, Ordering::AcqRel);
        if free_old && !old.is_null() {
            while self.readers(old_slot).load(Ordering::SeqCst) != 0 {
                core::hint::spin_loop();
            }
            self.release(old);
        }
    }

    fn enter_read(&self) -> (*mut *mut c_char, u8) {
        loop {
            let epoch = self.epoch.load(Ordering::Acquire);
            if epoch & 1 != 0 {
                core::hint::spin_loop();
                continue;
            }
            let slot = ((epoch >> 1) & 1) as u8;
            self.readers(slot).fetch_add(1, Ordering::AcqRel);
            if self.epoch.load(Ordering::Acquire) == epoch {
                return (self.published(), slot);
            }
            self.readers(slot).fetch_sub(1, Ordering::Release);
        }
    }

    fn leave_read(&self, slot: u8) {
        self.readers(slot).fetch_sub(1, Ordering::Release);
    }

    fn allocate(&self, slots: usize) -> Option<*mut *mut c_char> {
        if self.fail_alloc.load(Ordering::Acquire) {
            return None;
        }
        let total = slots.checked_add(1)?;
        let mut block: Vec<*mut c_char> = Vec::new();
        block.try_reserve_exact(total).ok()?;
        block.resize(total, core::ptr::null_mut());
        let base = block.as_mut_ptr();
        // SAFETY: slot 0 is inside the allocation and records the slot count for `release`.
        unsafe { *base = slots as *mut c_char };
        // SAFETY: slot 1 is the first array element.
        let array = unsafe { base.add(1) };
        core::mem::forget(block);
        Some(array)
    }

    fn release(&self, array: *mut *mut c_char) {
        if let Ok(mut guard) = self.released.lock() {
            guard.push(array as usize);
        }
        // SAFETY: `array` came from `allocate`, which stored its slot count one slot before.
        let base = unsafe { array.sub(1) };
        // SAFETY: the header slot holds the slot count written by `allocate`.
        let total = unsafe { *base } as usize;
        // SAFETY: the block was allocated with `total` pointers and is owned here.
        let block = unsafe { Vec::from_raw_parts(base, total, total) };
        drop(block);
    }

    fn lock(&self) {
        while self.lock.swap(true, Ordering::Acquire) {
            core::hint::spin_loop();
        }
    }

    fn unlock(&self) {
        self.lock.store(false, Ordering::Release);
    }

    fn reset_after_fork(&self) {
        // Mirror of the shell child repair: retire both segments and the gate so the next
        // publication never waits for a reader that does not exist in the child.
        self.epoch.store(0, Ordering::Release);
        for readers in &self.readers {
            readers.store(0, Ordering::Release);
        }
        self.lock.store(false, Ordering::Release);
    }
}

fn leak(bytes: &[u8]) -> &'static [u8] {
    Box::leak(bytes.to_vec().into_boxed_slice())
}

fn entry(name: &[u8], value: &[u8]) -> &'static [u8] {
    let mut text = Vec::new();
    text.extend_from_slice(name);
    text.push(b'=');
    text.extend_from_slice(value);
    text.push(0);
    leak(&text)
}

fn c_array(fake: &FakeEnv, entries: &[&'static [u8]]) -> *mut *mut c_char {
    let array = fake.allocate(entries.len() + 1).expect("test array");
    for (index, value) in entries.iter().enumerate() {
        // SAFETY: `array` has `entries.len() + 1` slots.
        unsafe { *array.add(index) = value.as_ptr().cast::<c_char>().cast_mut() };
    }
    // SAFETY: the last slot is the terminator.
    unsafe { *array.add(entries.len()) = core::ptr::null_mut() };
    array
}

#[test]
fn concurrent_first_getenv_is_sound() {
    let fake = FakeEnv::new();
    let mut entries: Vec<&'static [u8]> = Vec::new();
    for index in 0..1024 {
        let name = format!("S882_ENV_{index}");
        entries.push(entry(name.as_bytes(), b"published"));
    }
    let array = c_array(&fake, &entries);
    fake.published.store(array, Ordering::Release);

    let threads = 8;
    let barrier = std::sync::Barrier::new(threads);
    thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                barrier.wait();
                for _ in 0..2000 {
                    assert_eq!(
                        get_with(&fake, b"S882_ENV_512"),
                        Some(b"published".as_slice())
                    );
                    let mut buffer = [0u8; 32];
                    let length = get_r_with(&fake, b"S882_ENV_512", &mut buffer).expect("getenv_r");
                    assert_eq!(&buffer[..length], b"published");
                }
                assert_eq!(get_with(&fake, b""), None);
                assert_eq!(get_with(&fake, b"A=B"), None);
            });
        }
    });
    assert_eq!(fake.published.load(Ordering::Acquire), array);
    assert_eq!(fake.readers[0].load(Ordering::SeqCst), 0);
    assert_eq!(fake.readers[1].load(Ordering::SeqCst), 0);
    fake.release(array);
}

#[test]
fn setenv_publication_is_atomic() {
    let fake = FakeEnv::new();
    let mut state = EnvState::new();
    mutate_with(&fake, &mut state, |table| table.setenv(b"A", b"0", true)).expect("A");
    mutate_with(&fake, &mut state, |table| {
        table.setenv(b"KEEP", b"same", true)
    })
    .expect("KEEP");

    let stop = AtomicBool::new(false);
    let barrier = std::sync::Barrier::new(2);
    thread::scope(|scope| {
        let reader = scope.spawn(|| {
            barrier.wait();
            while !stop.load(Ordering::Acquire) {
                let value = get_with(&fake, b"A").expect("A visible");
                assert!(
                    value == b"0" || value == b"1",
                    "torn value {:?}",
                    core::str::from_utf8(value)
                );
                assert_eq!(get_with(&fake, b"KEEP"), Some(b"same".as_slice()));
            }
        });
        barrier.wait();
        for index in 0..2000u32 {
            let value: &[u8] = if index % 2 == 0 { b"1" } else { b"0" };
            mutate_with(&fake, &mut state, |table| table.setenv(b"A", value, true)).expect("flip");
        }
        stop.store(true, Ordering::Release);
        reader.join().expect("reader");
    });
    assert_eq!(get_with(&fake, b"A"), Some(b"0".as_slice()));

    mutate_with(&fake, &mut state, |table| {
        table.setenv(b"A", b"ignored", false)
    })
    .expect("no overwrite");
    assert_eq!(get_with(&fake, b"A"), Some(b"0".as_slice()));
    mutate_with(&fake, &mut state, |table| table.setenv(b"A", b"2", true)).expect("overwrite");
    assert_eq!(get_with(&fake, b"A"), Some(b"2".as_slice()));
    mutate_with(&fake, &mut state, |table| table.unsetenv(b"A")).expect("unset");
    assert_eq!(get_with(&fake, b"A"), None);
    mutate_with(&fake, &mut state, |table| {
        table.clearenv();
        Ok(())
    })
    .expect("clear");
    assert_eq!(get_with(&fake, b"KEEP"), None);

    let custom = leak(b"CUSTOM=caller\0");
    mutate_with(&fake, &mut state, |table| table.putenv(custom)).expect("putenv");
    let held = get_with(&fake, b"CUSTOM").expect("caller value");
    mutate_with(&fake, &mut state, |table| {
        table.setenv(b"OTHER", b"x", true)
    })
    .expect("other");
    assert_eq!(get_with(&fake, b"CUSTOM"), Some(held));
    assert_eq!(held, b"caller");
}

#[test]
fn publication_failure_preserves_old_environment() {
    let fake = FakeEnv::new();
    let mut state = EnvState::new();
    mutate_with(&fake, &mut state, |table| table.setenv(b"A", b"1", true)).expect("first");
    let published = fake.published.load(Ordering::Acquire);
    let old_value = get_with(&fake, b"A");

    fake.fail_alloc.store(true, Ordering::Release);
    let failed = mutate_with(&fake, &mut state, |table| table.setenv(b"A", b"2", true));
    assert_eq!(failed, Err(errno(raven_libc_abi::errno::ENOMEM)));
    assert_eq!(fake.published.load(Ordering::Acquire), published);
    assert_eq!(get_with(&fake, b"A"), old_value);
    assert_eq!(get_with(&fake, b"B"), None);

    fake.fail_alloc.store(false, Ordering::Release);
    mutate_with(&fake, &mut state, |table| {
        table.setenv(b"B", b"green", true)
    })
    .expect("retry");
    assert_eq!(get_with(&fake, b"A"), Some(b"1".as_slice()));
    assert_eq!(get_with(&fake, b"B"), Some(b"green".as_slice()));
}

/// S888-R02: a fork child inherits the reader count of a parent thread that was inside
/// `getenv`. The child repair drains the segments so its first publication can complete;
/// without it `publish` waits forever for a reader that does not exist in the child.
#[test]
fn child_repair_drains_inherited_readers_and_publishes() {
    let fake = Arc::new(FakeEnv::new());
    let mut state = EnvState::new();
    mutate_with(&*fake, &mut state, |table| table.setenv(b"A", b"1", true)).expect("seed");
    let parent_array = fake.published.load(Ordering::Acquire);
    assert_eq!(get_with(&*fake, b"A"), Some(b"1".as_slice()));

    // The fork snapshot carries readers in both segments from threads that do not survive in
    // the child.
    fake.readers[0].store(1, Ordering::SeqCst);
    fake.readers[1].store(1, Ordering::SeqCst);

    fake.reset_after_fork();

    // The parent's published environment is still what the child sees before it mutates.
    assert_eq!(fake.published.load(Ordering::Acquire), parent_array);
    assert_eq!(get_with(&*fake, b"A"), Some(b"1".as_slice()));

    // A child publication retires the inherited array; it must not wait for the vanished
    // reader. Run only the publication so the `EnvState` pointers stay on the main thread.
    let (sender, receiver) = mpsc::channel();
    let publisher = {
        let fake = Arc::clone(&fake);
        thread::spawn(move || {
            let array = fake.allocate(2).expect("replacement array");
            fake.publish(array, true);
            let _ = sender.send(());
        })
    };
    let progressed = receiver.recv_timeout(Duration::from_secs(2)).is_ok();
    if !progressed {
        // Release the publisher instead of leaving a spinner; the assertion below still
        // reports the missing child repair.
        fake.readers[0].store(0, Ordering::SeqCst);
        fake.readers[1].store(0, Ordering::SeqCst);
    }
    publisher.join().expect("publisher");

    assert!(
        progressed,
        "the child publication waited for a reader that does not exist in the child"
    );
    assert_eq!(fake.readers[0].load(Ordering::SeqCst), 0);
    assert_eq!(fake.readers[1].load(Ordering::SeqCst), 0);

    // The drained child still publishes its own mutation.
    mutate_with(&*fake, &mut state, |table| table.setenv(b"A", b"2", true)).expect("child setenv");
    assert_eq!(get_with(&*fake, b"A"), Some(b"2".as_slice()));
}

#[test]
fn program_assigned_environ_is_adopted() {
    let fake = FakeEnv::new();
    let mut state = EnvState::new();
    let external = [entry(b"EXT", b"one"), entry(b"ONLY", b"external")];
    let external_array = c_array(&fake, &external);
    fake.published.store(external_array, Ordering::Release);

    mutate_with(&fake, &mut state, |table| {
        table.setenv(b"EXT", b"two", true)
    })
    .expect("adopt");
    assert_eq!(get_with(&fake, b"EXT"), Some(b"two".as_slice()));
    assert_eq!(get_with(&fake, b"ONLY"), Some(b"external".as_slice()));
    assert!(!fake.released().contains(&(external_array as usize)));

    let replacement = [entry(b"EXT", b"three")];
    let replacement_array = c_array(&fake, &replacement);
    fake.published.store(replacement_array, Ordering::Release);
    mutate_with(&fake, &mut state, |table| table.setenv(b"MORE", b"x", true)).expect("re-adopt");
    assert_eq!(get_with(&fake, b"EXT"), Some(b"three".as_slice()));
    assert_eq!(get_with(&fake, b"ONLY"), None);
    assert!(!fake.released().contains(&(replacement_array as usize)));
}
