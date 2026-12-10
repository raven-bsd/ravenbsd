// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Identity-cache and cross-thread-free fixture for the hardened backend (S948).
//!
//! The allocator core cannot observe the production platform from its own crate, so the
//! production identity seam is pinned in the front-end source, as `selection.rs` pins the
//! backend selection. The behavioural half warms an allocation on one identity and frees it on
//! another, proving the owning pool is still found and accounted once.

use super::*;
use core::cell::Cell;

/// A one-megabyte host arena with page-aligned bump mapping.
struct Arena {
    /// Owns the mapping for the arena's lifetime.
    _memory: Box<[u8]>,
    base: usize,
    len: usize,
    used: Cell<usize>,
}

impl Arena {
    fn new(len: usize) -> Self {
        let memory = vec![0u8; len + PAGE_SIZE].into_boxed_slice();
        let raw = memory.as_ptr() as usize;
        let base = raw.wrapping_add(PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        let len = memory.len().wrapping_sub(base.wrapping_sub(raw));
        Self {
            _memory: memory,
            base,
            len,
            used: Cell::new(0),
        }
    }
}

impl PageProvider for Arena {
    fn page_size(&self) -> usize {
        PAGE_SIZE
    }

    fn map_pages(&self, len: usize, align: usize, _prot: u8) -> Option<usize> {
        let used = self.used.get();
        let aligned = self.base.wrapping_add(used).wrapping_add(align - 1) & !(align - 1);
        let start = aligned.wrapping_sub(self.base);
        if start.checked_add(len)? > self.len {
            return None;
        }
        self.used.set(start.wrapping_add(len));
        Some(aligned)
    }

    fn map_exact(&self, hint: usize, len: usize) -> Option<usize> {
        let used = self.base.wrapping_add(self.used.get());
        if hint == used && self.used.get().checked_add(len)? <= self.len {
            self.used.set(self.used.get().wrapping_add(len));
            return Some(hint);
        }
        None
    }

    fn unmap(&self, _addr: usize, _len: usize) -> bool {
        true
    }

    fn protect(&self, _addr: usize, _len: usize, _prot: u8) -> bool {
        true
    }
}

/// A single-threaded test lock; the fixture changes identity, not execution threads.
struct Locks;

impl Lock for Locks {
    fn lock(&self, _index: usize) {}
    fn unlock(&self, _index: usize) {}
    fn reset(&self, _index: usize) {}
}

/// Deterministic entropy.
struct Random {
    state: Cell<u64>,
}

impl Entropy for Random {
    fn fill(&self, buffer: &mut [u8]) -> bool {
        let mut index = 0usize;
        while index < buffer.len() {
            let mut value = self.state.get();
            value ^= value << 13;
            value ^= value >> 7;
            value ^= value << 17;
            self.state.set(value);
            buffer[index] = value as u8;
            index = index.wrapping_add(1);
        }
        true
    }
}

/// A platform whose kernel identity is stable per simulated thread and counted per lookup.
struct Host {
    thread: Cell<usize>,
    lookups: Cell<usize>,
    errno: Cell<i32>,
}

impl Host {
    fn new(thread: usize) -> Self {
        Self {
            thread: Cell::new(thread),
            lookups: Cell::new(0),
            errno: Cell::new(0),
        }
    }
}

impl Platform for Host {
    fn thread_id(&self) -> usize {
        self.lookups.set(self.lookups.get().wrapping_add(1));
        self.thread.get()
    }
    fn set_errno(&self, e: i32) {
        self.errno.set(e);
    }
    fn get_errno(&self) -> i32 {
        self.errno.get()
    }
    fn write_stderr(&self, _b: &[u8]) {}
    fn abort(&self) -> ! {
        panic!("allocator abort")
    }
    fn progname(&self) -> &[u8] {
        b"malloc-identity"
    }
    fn process_id(&self) -> u32 {
        7
    }
}

fn heap() -> Hardened<Arena, Locks, Random, Host> {
    Hardened::new(
        Arena::new(1024 * 1024),
        Locks,
        Random {
            state: Cell::new(0x9e37_79b9_7f4a_7c15),
        },
        Host::new(3),
        b"",
    )
}

/// The body of a function by its exact signature, copied from the selection contract test.
fn function_body<'a>(source: &'a str, signature: &str) -> &'a str {
    let start = source.find(signature).expect("signature present");
    let open = start
        + source
            .get(start..)
            .expect("signature tail")
            .find('{')
            .expect("body");
    let mut depth = 0usize;
    for (offset, byte) in source.get(open..).expect("body tail").bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return source.get(open..=open + offset).expect("balanced body");
                }
            }
            _ => {}
        }
    }
    panic!("unbalanced function body for {signature}");
}

#[test]
fn malloc_identity_warms_one_thread_and_frees_on_another() {
    let heap = heap();
    let pointer = heap.malloc(32);
    assert_ne!(pointer, 0);
    assert_eq!(
        heap.platform().lookups.get(),
        1,
        "one identity read for the warmed malloc"
    );
    heap.platform().thread.set(9);
    heap.free(pointer);
    assert_eq!(
        heap.platform().lookups.get(),
        2,
        "free reads the freeing thread identity once"
    );
    assert_eq!(
        heap.info().uordblks,
        0,
        "the cross-thread free releases the owning chunk"
    );
    let other = heap.calloc(4, 16);
    assert_ne!(other, 0);
    heap.free(other);
    assert_eq!(heap.info().uordblks, 0);
}

#[test]
fn malloc_identity_comes_from_the_tcb_after_init() {
    const HEAP_SOURCE: &str = include_str!("../../../raven-libc/src/malloc/heap.rs");

    let thread = function_body(HEAP_SOURCE, "fn thread_id(&self) -> usize");
    let cached = thread.find("cached_thread_id()").expect("cached TCB read");
    let kernel = thread
        .find("raven_libc_sys::sys::thread_self()")
        .expect("bootstrap kernel lookup");
    assert!(
        cached < kernel,
        "the warmed path must return the TCB identity before the bootstrap syscall"
    );

    let lookup = function_body(HEAP_SOURCE, "fn cached_thread_id() -> Option<usize>");
    assert!(
        lookup.contains("thread_control_block_ready"),
        "the TCB cache is only used once the thread control block exists"
    );
    assert!(
        lookup.contains("with_current"),
        "the identity is read from the live thread control block"
    );
    assert!(
        lookup.contains("identity_from_tcb"),
        "unassigned and bootstrap identities fall back to the kernel lookup"
    );
}
