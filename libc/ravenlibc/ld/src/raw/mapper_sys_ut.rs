// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host syscall recorder for the production mapper.
use std::cell::RefCell;
pub const MAP: usize = 1;
pub const UNMAP: usize = 2;
pub const PROTECT: usize = 3;
pub const OPEN: usize = 4;
pub const CLOSE: usize = 5;
pub const PREAD: usize = 6;

thread_local! {
    pub static CALLS: RefCell<Vec<[usize; 7]>> = const { RefCell::new(Vec::new()) };
    pub static FAIL: RefCell<isize> = const { RefCell::new(0) };
}
pub unsafe fn syscall6(
    n: usize,
    a: usize,
    b: usize,
    c: usize,
    d: usize,
    e: usize,
    f: usize,
) -> isize {
    CALLS.with_borrow_mut(|calls| calls.push([n, a, b, c, d, e, f]));
    let fail = FAIL.replace(0);
    if fail != 0 {
        return fail;
    }
    if n == MAP {
        return d as isize;
    }
    if n == PREAD {
        return c as isize;
    }
    0
}
pub unsafe fn syscall4(n: usize, a: usize, b: usize, c: usize, d: usize) -> isize {
    // SAFETY: this mock only records scalar arguments.
    unsafe { syscall6(n, a, b, c, d, 0, 0) }
}
pub unsafe fn syscall3(n: usize, a: usize, b: usize, c: usize) -> isize {
    // SAFETY: this mock only records scalar arguments.
    unsafe { syscall6(n, a, b, c, 0, 0, 0) }
}
pub unsafe fn syscall1(n: usize, a: usize) -> isize {
    // SAFETY: this mock only records scalar arguments.
    unsafe { syscall6(n, a, 0, 0, 0, 0, 0) }
}
pub fn debug_write(_: &[u8]) {}
pub fn exit(_: i32) -> ! {
    panic!("unexpected loader exit")
}
