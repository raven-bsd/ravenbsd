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
use core::alloc::{GlobalAlloc, Layout};
use core::ffi::c_char;
use core::sync::atomic::{AtomicBool, AtomicIsize, AtomicPtr, AtomicUsize, Ordering};
use core::time::Duration;
use std::alloc::System;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

use super::*;

/// The size of an environment entry slot in the table (`&'static [u8]` is a fat pointer).
const SLOT: usize = core::mem::size_of::<&'static [u8]>();
/// The number of variables the failure cases start from.
const BASE: usize = 8;

/// The exact allocation size the next environment mutation must reject; zero is disarmed.
static FAIL_SIZE: AtomicUsize = AtomicUsize::new(0);

/// Blocks currently allocated through this global allocator. A failed mutation must restore
/// this to its pre-transaction value.
static LIVE: AtomicIsize = AtomicIsize::new(0);

fn live_blocks() -> isize {
    LIVE.load(Ordering::Acquire)
}

/// The injecting allocator: one armed exact-size request returns null, everything else is the
/// system allocator. It makes the `try_reserve` paths fail deterministically instead of waiting
/// for real memory exhaustion.
struct FailAllocator;

// SAFETY: every request is forwarded to the system allocator with the same layout; an armed
// request returns null, which is the `GlobalAlloc` failure contract.
unsafe impl GlobalAlloc for FailAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if armed(layout.size()) {
            return core::ptr::null_mut();
        }
        // SAFETY: the caller passes a layout valid for the system allocator.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            LIVE.fetch_add(1, Ordering::AcqRel);
        }
        pointer
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if armed(layout.size()) {
            return core::ptr::null_mut();
        }
        // SAFETY: the caller passes a layout valid for the system allocator.
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if !pointer.is_null() {
            LIVE.fetch_add(1, Ordering::AcqRel);
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: the pointer and layout came from the system allocator above.
        unsafe { System.dealloc(pointer, layout) }
        LIVE.fetch_sub(1, Ordering::AcqRel);
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if armed(new_size) {
            return core::ptr::null_mut();
        }
        // SAFETY: the pointer, layout and size follow the system allocator contract. A
        // successful realloc keeps one live block; a failed one keeps the old block.
        unsafe { System.realloc(pointer, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: FailAllocator = FailAllocator;

fn armed(size: usize) -> bool {
    FAIL_SIZE.load(Ordering::Acquire) == size
        && FAIL_SIZE.swap(0, Ordering::AcqRel) == size
        && size != 0
}

fn arm(size: usize) {
    FAIL_SIZE.store(size, Ordering::Release);
}

fn disarm() {
    FAIL_SIZE.store(0, Ordering::Release);
}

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

/// Run the real `setenv` publication path under the fake platform lock.
fn set(
    fake: &FakeEnv,
    state: &mut EnvState,
    name: &[u8],
    value: &[u8],
    overwrite: bool,
) -> Result<(), Errno> {
    fake.lock();
    let result = set_with(fake, state, name, value, overwrite);
    fake.unlock();
    result
}

/// Run the real `unsetenv` publication path under the fake platform lock.
fn unset(fake: &FakeEnv, state: &mut EnvState, name: &[u8]) -> Result<(), Errno> {
    fake.lock();
    let result = unset_with(fake, state, name);
    fake.unlock();
    result
}

/// Run the real `clearenv` publication path under the fake platform lock.
fn clear(fake: &FakeEnv, state: &mut EnvState) -> Result<(), Errno> {
    fake.lock();
    let result = clear_with(fake, state);
    fake.unlock();
    result
}

/// Run the real `putenv` publication path under the fake platform lock.
fn put(fake: &FakeEnv, state: &mut EnvState, text: &'static [u8]) -> Result<(), Errno> {
    fake.lock();
    let result = put_with(fake, state, text.as_ptr().cast::<c_char>().cast_mut());
    fake.unlock();
    result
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
fn env_retention_noop_does_not_copy_or_publish() {
    let fake = FakeEnv::new();
    let mut state = EnvState::new();
    let names = seed(&fake, &mut state);
    let published = fake.published.load(Ordering::Acquire);
    let released = fake.released().len();
    let live = live_blocks();

    set(&fake, &mut state, names[0].as_bytes(), b"0", false).expect("overwrite=0");
    set(&fake, &mut state, names[0].as_bytes(), b"0", true).expect("identical value");
    unset(&fake, &mut state, b"MISSING").expect("remove missing name");

    assert_eq!(
        fake.published.load(Ordering::Acquire),
        published,
        "a no-op must not publish a new array"
    );
    assert_eq!(fake.released().len(), released, "a no-op released an array");
    assert_eq!(live_blocks(), live, "a no-op retained an allocation");
    assert_eq!(get_with(&fake, names[0].as_bytes()), Some(b"0".as_slice()));
}

#[test]
fn env_retention_clear_empty_does_not_publish() {
    let fake = FakeEnv::new();
    let mut state = EnvState::new();
    let published = fake.published.load(Ordering::Acquire);
    clear(&fake, &mut state).expect("empty clear");
    assert_eq!(fake.published.load(Ordering::Acquire), published);
    assert!(fake.released().is_empty());
}

#[test]
fn env_retention_replace_reuses_owned_entry() {
    let fake = FakeEnv::new();
    let mut state = EnvState::new();
    set(&fake, &mut state, b"A", b"first", true).expect("seed");
    let published = fake.published.load(Ordering::Acquire);
    let index = state
        .table
        .as_slice()
        .iter()
        .position(|entry| parts(entry).is_some_and(|(name, _)| name == b"A"))
        .expect("A entry");
    let entry = state.table.as_slice().get(index).copied().expect("entry");
    let released = fake.released().len();
    let live = live_blocks();

    set(&fake, &mut state, b"A", b"tiny", true).expect("reuse");

    assert_eq!(get_with(&fake, b"A"), Some(b"tiny".as_slice()));
    assert_eq!(
        fake.published.load(Ordering::Acquire),
        published,
        "an in-place replacement must not publish another array"
    );
    assert_eq!(
        state
            .table
            .as_slice()
            .get(index)
            .copied()
            .map(|e| e.as_ptr()),
        Some(entry.as_ptr()),
        "reuse must keep the entry allocation, not retain a second string"
    );
    assert_eq!(fake.released().len(), released, "reuse released an array");
    assert_eq!(live_blocks(), live, "reuse retained an allocation");

    set(&fake, &mut state, b"A", b"small", true).expect("reuse within capacity");
    assert_eq!(get_with(&fake, b"A"), Some(b"small".as_slice()));
    assert_eq!(
        state
            .table
            .as_slice()
            .get(index)
            .copied()
            .map(|e| e.as_ptr()),
        Some(entry.as_ptr()),
        "a later reuse within capacity must keep the same allocation"
    );
}

#[test]
fn env_retention_add_and_remove_publish() {
    let fake = FakeEnv::new();
    let mut state = EnvState::new();
    set(&fake, &mut state, b"A", b"1", true).expect("seed A");
    let first = fake.published.load(Ordering::Acquire);

    set(&fake, &mut state, b"B", b"2", true).expect("add B");
    let second = fake.published.load(Ordering::Acquire);
    assert_ne!(first, second, "an added entry needs a new array");
    assert!(
        fake.released().contains(&(first as usize)),
        "the replaced array must be released after publication"
    );

    unset(&fake, &mut state, b"A").expect("remove A");
    assert_ne!(fake.published.load(Ordering::Acquire), second);
    assert_eq!(get_with(&fake, b"A"), None);
    assert_eq!(get_with(&fake, b"B"), Some(b"2".as_slice()));

    clear(&fake, &mut state).expect("clear");
    assert_eq!(get_with(&fake, b"B"), None);
}

#[test]
fn env_retention_putenv_alias_and_noop() {
    let fake = FakeEnv::new();
    let mut state = EnvState::new();
    set(&fake, &mut state, b"A", b"1", true).expect("seed");

    let text = leak(b"A=caller\0");
    put(&fake, &mut state, text).expect("putenv alias");
    assert_eq!(get_with(&fake, b"A"), Some(b"caller".as_slice()));
    assert!(
        state
            .table
            .as_slice()
            .iter()
            .any(|entry| entry.as_ptr() == text.as_ptr()),
        "putenv must keep the caller's slice"
    );
    let published = fake.published.load(Ordering::Acquire);

    put(&fake, &mut state, text).expect("same pointer");
    assert_eq!(
        fake.published.load(Ordering::Acquire),
        published,
        "storing the same putenv pointer must not republish"
    );

    let missing = leak(b"MISSING\0");
    put(&fake, &mut state, missing).expect("remove missing");
    assert_eq!(
        fake.published.load(Ordering::Acquire),
        published,
        "removing a missing name must not republish"
    );
    assert_eq!(get_with(&fake, b"A"), Some(b"caller".as_slice()));
}

/// The bytes `make_entry` allocates for `"name=value\0"`.
const fn entry_bytes(name: &[u8], value: &[u8]) -> usize {
    name.len() + value.len() + 2
}

fn seed(fake: &FakeEnv, state: &mut EnvState) -> Vec<String> {
    let mut names = Vec::new();
    for index in 0..BASE {
        let name = format!("S889_{index}");
        set(fake, state, name.as_bytes(), b"0", true).expect("seed");
        names.push(name);
    }
    names
}

/// S889-R03 (RL-07): every allocation in the mutation path — the staged entry string, the
/// table copy, the table growth and the final pointer array — fails with `ENOMEM`, leaves the
/// previous environment and its table visible, retains no partial allocation, and a retry
/// succeeds.
#[test]
fn publication_failure_preserves_old_environment() {
    let fake = FakeEnv::new();
    let mut state = EnvState::new();
    let names = seed(&fake, &mut state);
    let published = fake.published.load(Ordering::Acquire);
    let old_value = get_with(&fake, b"S889_0");

    let cases = [
        (entry_bytes(b"S889_NEW", b"v"), "entry string"),
        (BASE * SLOT, "table copy"),
        (2 * BASE * SLOT, "table growth"),
    ];
    for (size, what) in cases {
        let live = live_blocks();
        arm(size);
        let failed = set(&fake, &mut state, b"S889_NEW", b"v", true);
        disarm();
        assert_eq!(
            failed,
            Err(errno(raven_libc_abi::errno::ENOMEM)),
            "{what} failure"
        );
        assert_eq!(live_blocks(), live, "{what} failure retained an allocation");
        assert_eq!(
            fake.published.load(Ordering::Acquire),
            published,
            "{what} failure published a new array"
        );
        assert_eq!(get_with(&fake, b"S889_NEW"), None, "{what} failure");
        assert_eq!(get_with(&fake, b"S889_0"), old_value, "{what} failure");
    }

    let live = live_blocks();
    fake.fail_alloc.store(true, Ordering::Release);
    let failed = set(&fake, &mut state, b"S889_NEW", b"v", true);
    fake.fail_alloc.store(false, Ordering::Release);
    assert_eq!(failed, Err(errno(raven_libc_abi::errno::ENOMEM)));
    assert_eq!(
        live_blocks(),
        live,
        "array failure retained the staged entry"
    );
    assert_eq!(fake.published.load(Ordering::Acquire), published);
    assert_eq!(get_with(&fake, b"S889_NEW"), None);

    set(&fake, &mut state, b"S889_NEW", b"v", true).expect("retry after the injected failures");
    assert_eq!(get_with(&fake, b"S889_NEW"), Some(b"v".as_slice()));
    for name in &names {
        assert_eq!(
            get_with(&fake, name.as_bytes()),
            Some(b"0".as_slice()),
            "{name}"
        );
    }
    assert_eq!(get_with(&fake, b"B"), None);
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
