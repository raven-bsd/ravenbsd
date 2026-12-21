// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Fallible reference-counted kernel allocations for sized values. Stable
//! Rust does not expose `Arc::try_new`. Use the same ownership protocol as
//! Rust `alloc::sync` (strong references collectively retain one weak
//! reference), with our own layout and no conversion to or from `Arc`.

use crate::KmemError;
use alloc::alloc::{alloc, dealloc};
use core::{
    alloc::Layout,
    marker::PhantomData,
    ops::Deref,
    ptr::NonNull,
    sync::atomic::{AtomicUsize, Ordering, fence},
};

struct Inner<T> {
    strong: AtomicUsize,
    weak: AtomicUsize,
    data: T,
}

/// A strong reference. The value lives through the final strong release.
pub struct Shared<T>(NonNull<Inner<T>>, PhantomData<T>);

/// Exclusive storage for a later non-failing `Shared` publication.
pub struct SharedReservation<T>(NonNull<Inner<T>>);

impl<T> SharedReservation<T> {
    /// Allocate the counters and payload before consuming a queued resource.
    pub fn reserve() -> Result<Self, KmemError> {
        // SAFETY: the counters make this layout nonempty even for a ZST.
        let ptr = unsafe { alloc(Layout::new::<Inner<T>>()) };
        Ok(Self(
            NonNull::new(ptr.cast::<Inner<T>>()).ok_or(KmemError::NoMemory)?,
        ))
    }

    /// Transfer the reservation into its first owning reference.
    pub fn init(self, value: T) -> Shared<T> {
        let ptr = self.0;
        // SAFETY: only this reservation owns the new aligned storage.
        unsafe {
            ptr.as_ptr().write(Inner {
                strong: AtomicUsize::new(1),
                weak: AtomicUsize::new(1),
                data: value,
            });
        }
        core::mem::forget(self);
        Shared(ptr, PhantomData)
    }
}

impl<T> Drop for SharedReservation<T> {
    fn drop(&mut self) {
        // SAFETY: the uninitialized storage has not escaped to a Shared.
        unsafe { dealloc(self.0.cast().as_ptr(), Layout::new::<Inner<T>>()) };
    }
}

/// A reference to the counters that cannot keep the value alive.
pub struct WeakShared<T>(NonNull<Inner<T>>, PhantomData<T>);

// SAFETY: allocation lifetime is atomic; the value may be shared and dropped on any CPU.
unsafe impl<T: Send + Sync> Send for Shared<T> {}
// SAFETY: shared access yields only `&T`, and cloning uses atomic counters.
unsafe impl<T: Send + Sync> Sync for Shared<T> {}
// SAFETY: upgrade produces only the corresponding thread-safe `Shared<T>`.
unsafe impl<T: Send + Sync> Send for WeakShared<T> {}
// SAFETY: the live weak counter protects both atomic counters across CPUs.
unsafe impl<T: Send + Sync> Sync for WeakShared<T> {}

fn increment(count: &AtomicUsize) {
    count
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            (n < isize::MAX as usize).then(|| n + 1)
        })
        .expect("reference count overflow");
}

impl<T> Shared<T> {
    /// On exhaustion, drop the unpublished value and report failure.
    pub fn try_new(value: T) -> Result<Self, KmemError> {
        Ok(SharedReservation::reserve()?.init(value))
    }

    /// Consume this reference, returning the payload only to the last owner.
    /// The decrement is the same linearization point as `Drop`, so concurrent
    /// closes cannot both observe another owner and miss the last close.
    pub fn into_inner(this: Self) -> Option<T> {
        let ptr = this.0;
        core::mem::forget(this);
        // SAFETY: this operation consumes the strong reference forgotten above.
        let strong = unsafe { &(*ptr.as_ptr()).strong };
        if strong.fetch_sub(1, Ordering::Release) != 1 {
            return None;
        }
        fence(Ordering::Acquire);
        let _implicit = WeakShared(ptr, PhantomData);
        // SAFETY: no other strong references remain, weak upgrades cannot
        // resurrect the value, and the implicit weak reference pins storage.
        Some(unsafe { (&raw const (*ptr.as_ptr()).data).read() })
    }

    /// Create a non-owning reference to this allocation.
    pub fn downgrade(this: &Self) -> WeakShared<T> {
        // SAFETY: the strong reference holds the implicit weak reference.
        increment(unsafe { &(*this.0.as_ptr()).weak });
        WeakShared(this.0, PhantomData)
    }

    /// Compare allocation identities.
    pub fn ptr_eq(a: &Self, b: &Self) -> bool {
        a.0 == b.0
    }

    /// Instantaneous strong reference count for diagnostics.
    pub fn strong_count(this: &Self) -> usize {
        // SAFETY: this strong reference keeps the counters alive.
        unsafe { (*this.0.as_ptr()).strong.load(Ordering::Acquire) }
    }
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        // SAFETY: the source reference ensures a positive strong count.
        increment(unsafe { &(*self.0.as_ptr()).strong });
        Self(self.0, PhantomData)
    }
}

impl<T> Deref for Shared<T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: this strong reference pins the initialized value for the borrow.
        unsafe { &(*self.0.as_ptr()).data }
    }
}

impl<T> AsRef<T> for Shared<T> {
    fn as_ref(&self) -> &T {
        self
    }
}

impl<T> Drop for Shared<T> {
    fn drop(&mut self) {
        // SAFETY: this reference owns one strong count until the decrement.
        let strong = unsafe { &(*self.0.as_ptr()).strong };
        if strong.fetch_sub(1, Ordering::Release) == 1 {
            fence(Ordering::Acquire);
            let _implicit = WeakShared(self.0, PhantomData);
            // SAFETY: zero cannot be upgraded; the implicit weak count
            // protects storage during destruction, including nested drops.
            unsafe { core::ptr::drop_in_place(&raw mut (*self.0.as_ptr()).data) };
        }
    }
}

impl<T> WeakShared<T> {
    /// Acquire a strong reference unless destruction has started.
    pub fn upgrade(&self) -> Option<Shared<T>> {
        // SAFETY: the weak reference pins the counters only. Do not form
        // a reference to the whole Inner after its data may have died.
        let strong = unsafe { &(*self.0.as_ptr()).strong };
        strong
            .fetch_update(Ordering::Acquire, Ordering::Relaxed, |n| {
                assert!(n < isize::MAX as usize, "reference count overflow");
                (n != 0).then_some(n + 1)
            })
            .ok()?;
        Some(Shared(self.0, PhantomData))
    }

    /// Instantaneous number of live owners.
    pub fn strong_count(&self) -> usize {
        // SAFETY: the weak reference pins both counters.
        unsafe { (*self.0.as_ptr()).strong.load(Ordering::Acquire) }
    }
}

impl<T> Clone for WeakShared<T> {
    fn clone(&self) -> Self {
        // SAFETY: the source weak reference pins this counter.
        increment(unsafe { &(*self.0.as_ptr()).weak });
        Self(self.0, PhantomData)
    }
}

impl<T> Drop for WeakShared<T> {
    fn drop(&mut self) {
        // SAFETY: this reference owns one weak count until the decrement.
        let weak = unsafe { &(*self.0.as_ptr()).weak };
        if weak.fetch_sub(1, Ordering::Release) == 1 {
            fence(Ordering::Acquire);
            // SAFETY: no weak or strong owners remain, and the implicit
            // weak owner has finished dropping the value. Match try_new.
            unsafe { dealloc(self.0.cast().as_ptr(), Layout::new::<Inner<T>>()) };
        }
    }
}
