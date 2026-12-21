// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pure user-pointer validation.
//!
//! This crate performs no dereference and no copy: it only checks that an address and length lie
//! inside a caller-supplied user range, that the length is representable, and that typed pointers
//! meet their alignment. The kernel performs the actual fault-safe copy in assembly and uses the
//! same predicates before touching user memory.

#![no_std]
#![forbid(unsafe_code)]

use core::mem::{align_of, size_of};

use raven_abi::errno::Errno;
#[cfg(target_arch = "aarch64")]
use raven_abi::layout::aarch64::{USER_END, USER_MIN};
#[cfg(target_arch = "x86_64")]
use raven_abi::layout::x86_64::{USER_END, USER_MIN};

/// A validated byte range in user space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserSlice {
    address: u64,
    length: u64,
}

impl UserSlice {
    /// Validate a byte range against the architecture user range.
    pub fn new(address: u64, length: u64) -> Result<Self, Errno> {
        Self::new_in(address, length, USER_MIN, USER_END)
    }

    /// Validate a byte range against an explicit half-open range (tests and non-x86 users).
    pub fn new_in(address: u64, length: u64, start: u64, end: u64) -> Result<Self, Errno> {
        validate_range(address, length, start, end)?;
        Ok(Self { address, length })
    }

    /// First address.
    pub const fn address(self) -> u64 {
        self.address
    }

    /// Length in bytes.
    pub const fn length(self) -> u64 {
        self.length
    }

    /// True for a zero-length range.
    pub const fn is_empty(self) -> bool {
        self.length == 0
    }

    /// Visit each page intersecting this validated range, in address order.
    pub fn visit_pages(self, mut visit: impl FnMut(u64) -> Result<(), Errno>) -> Result<(), Errno> {
        let page_size = raven_abi::PAGE_SIZE as u64;
        if self.is_empty() {
            return Ok(());
        }
        let first = self.address / page_size;
        let last = (self.address + self.length - 1) / page_size;
        for page in first..=last {
            visit(page * page_size)?;
        }
        Ok(())
    }
}

/// A validated pointer to one `T` in user space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserPtr<T> {
    address: u64,
    phantom: core::marker::PhantomData<T>,
}

impl<T> UserPtr<T> {
    /// Validate a typed user pointer against the architecture user range.
    pub fn new(address: u64) -> Result<Self, Errno> {
        Self::new_in(address, USER_MIN, USER_END)
    }

    /// Validate a typed user pointer against an explicit range.
    pub fn new_in(address: u64, start: u64, end: u64) -> Result<Self, Errno> {
        if !address.is_multiple_of(align_of::<T>() as u64) {
            return Err(Errno::EFAULT);
        }
        let length = u64::try_from(size_of::<T>()).map_err(|_| Errno::EFAULT)?;
        validate_range(address, length, start, end)?;
        Ok(Self {
            address,
            phantom: core::marker::PhantomData,
        })
    }

    /// The pointer value.
    pub const fn address(self) -> u64 {
        self.address
    }
}

/// Largest single `USER_COPY` request, in bytes (64 KiB).
///
/// The libc poll snapshot is 4096 records of 8 bytes (32 KiB), well inside this bound.
pub const MAX_USER_COPY: u64 = 64 * 1024;

/// Validate one `USER_COPY(dst, src, len)` request.
///
/// `USER_COPY` is a plain copy, not a `memmove`: overlapping ranges are `EINVAL` before any
/// byte, and adjacent ranges are allowed. A zero-length request succeeds without touching
/// either pointer. A length above [`MAX_USER_COPY`] is `EINVAL` before any byte; a range
/// outside the caller's user window, an address/length overflow, a kernel-half address or a
/// non-canonical pointer is `EFAULT`.
pub fn validate_user_copy(dst: u64, src: u64, len: u64) -> Result<(), Errno> {
    if len == 0 {
        return Ok(());
    }
    if len > MAX_USER_COPY {
        return Err(Errno::EINVAL);
    }
    let source = UserSlice::new(src, len)?;
    let destination = UserSlice::new(dst, len)?;
    let source_end = source
        .address()
        .checked_add(source.length())
        .ok_or(Errno::EFAULT)?;
    let destination_end = destination
        .address()
        .checked_add(destination.length())
        .ok_or(Errno::EFAULT)?;
    if source.address() < destination_end && destination.address() < source_end {
        return Err(Errno::EINVAL);
    }
    Ok(())
}

/// Validate `address..address + length` against `start..end`.
///
/// A zero-length range only needs an address inside `start..=end`; a non-zero range must end at or
/// before `end`. Every failure is `EFAULT`, including overflow and lengths above `isize::MAX`.
pub fn validate_range(address: u64, length: u64, start: u64, end: u64) -> Result<(), Errno> {
    if start >= end || length > isize::MAX as u64 {
        return Err(Errno::EFAULT);
    }
    if address < start || address > end {
        return Err(Errno::EFAULT);
    }
    let Some(last) = address.checked_add(length) else {
        return Err(Errno::EFAULT);
    };
    if last > end {
        return Err(Errno::EFAULT);
    }
    if length != 0 && address >= end {
        return Err(Errno::EFAULT);
    }
    Ok(())
}

/// True when `address` is inside the architecture user range.
pub fn is_user_address(address: u64) -> bool {
    (USER_MIN..USER_END).contains(&address)
}

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;

#[cfg(test)]
#[path = "observe_ut.rs"]
mod observe_tests;
