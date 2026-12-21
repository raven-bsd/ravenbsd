// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Fault-safe copies between kernel buffers and user addresses.
//!
//! No user pointer is dereferenced in Rust. The byte copies are assembly routines bracketed by a
//! fixup table; if the exception handler sees a faulting instruction inside one of those brackets
//! and a user fault address, it redirects the instruction pointer to the fixup label, which
//! returns `-EFAULT` to the Rust wrapper.
//!
//! * x86-64 uses `rep movsb`; a missing user page raises a page fault that the trap handler fixes
//!   up.
//! * aarch64 uses the unprivileged `ldtr`/`sttr` accesses. They are subject to the EL0
//!   permission checks regardless of `PAN`/`SCTLR_EL1.SPAN`, so usercopy needs neither `stac`/
//!   `clac` nor a PAN toggle: a bad user page raises a same-EL data abort that is fixed up.
//!
//! The aarch64 loops follow the FreeBSD `sys/arm64/arm64/copyinout.S` `copycommon` shape: an
//! unaligned lead-in path, an 8-byte bulk loop and the exact tail. Every faulting load/store of
//! one direction lies inside that direction's single fixup range, so a fault anywhere in the
//! lead-in, bulk or tail reaches `copy_from_user_fault`/`copy_to_user_fault`.
//!
//! `s895-usercopy-hist` on the command line enables a bounded length histogram and the
//! bulk/tail shape counters; without it each copy pays one cached atomic load and nothing else.

use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

use raven_abi::errno::Errno;
use raven_usercopy::{UserSlice, is_user_address};

/// Length of one fixup table entry: `(start_ip, end_ip, fixup_ip)`.
const FIXUP_ENTRY_BYTES: u64 = 24;

// Zero means unarmed; a validated user address can never equal the armed sentinel.
#[cfg(feature = "boot-modules")]
static PROBE_FAULTS: [AtomicU64; crate::sched::MAX_CPUS] =
    [const { AtomicU64::new(0) }; crate::sched::MAX_CPUS];

// A prepared write holds the address-space lock through its final copy.
static PREPARED_WRITE: [AtomicBool; crate::sched::MAX_CPUS] =
    [const { AtomicBool::new(false) }; crate::sched::MAX_CPUS];

/// Copy length bucket upper bounds, in bytes. The final bucket is everything above the last
/// bound.
const HIST_BOUNDS: [usize; 10] = [8, 16, 32, 64, 128, 256, 512, 1024, 4096, 65536];
/// Number of length buckets (`HIST_BOUNDS` plus the overflow bucket).
const HIST_BUCKETS: usize = 11;
/// Report the histogram every this many usercopy requests.
const HIST_REPORT_INTERVAL: u64 = 1024;

/// Shape of one successful aarch64 copy, written by the assembly.
#[repr(C)]
#[derive(Default)]
pub(crate) struct CopyShape {
    /// Number of 8-byte bulk transfers.
    bulk_words: usize,
    /// Number of bytes moved by the exact tail loop.
    tail_bytes: usize,
    /// Number of bytes moved by the unaligned byte path.
    unaligned_bytes: usize,
}

/// Bounded usercopy counters, enabled only by `s895-usercopy-hist`.
struct Histogram {
    /// 0 = not parsed yet, 1 = disabled, 2 = enabled.
    state: AtomicU8,
    /// Number of copy requests.
    calls: AtomicU64,
    /// Requests per length bucket.
    buckets: [AtomicU64; HIST_BUCKETS],
    /// Total 8-byte bulk transfers.
    bulk_words: AtomicU64,
    /// Total exact-tail bytes.
    tail_bytes: AtomicU64,
    /// Total unaligned-path bytes.
    unaligned_bytes: AtomicU64,
}

impl Histogram {
    const fn new() -> Self {
        Self {
            state: AtomicU8::new(0),
            calls: AtomicU64::new(0),
            buckets: [const { AtomicU64::new(0) }; HIST_BUCKETS],
            bulk_words: AtomicU64::new(0),
            tail_bytes: AtomicU64::new(0),
            unaligned_bytes: AtomicU64::new(0),
        }
    }
}

static HISTOGRAM: Histogram = Histogram::new();

/// True when the diagnostic histogram is enabled on the kernel command line.
fn histogram_enabled() -> bool {
    match HISTOGRAM.state.load(Ordering::Relaxed) {
        2 => true,
        1 => false,
        _ => {
            let enabled = crate::memory::paging::cmdline()
                .split_ascii_whitespace()
                .any(|token| token == "s895-usercopy-hist");
            HISTOGRAM
                .state
                .store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
            enabled
        }
    }
}

/// Bucket index for one copy length.
fn histogram_bucket(length: usize) -> usize {
    HIST_BOUNDS
        .iter()
        .position(|bound| length <= *bound)
        .unwrap_or(HIST_BUCKETS.saturating_sub(1))
}

/// Record one request and, on the interval, print the histogram.
fn record_copy(length: usize, shape: Option<&CopyShape>) {
    if !histogram_enabled() {
        return;
    }
    let calls = HISTOGRAM
        .calls
        .fetch_add(1, Ordering::Relaxed)
        .saturating_add(1);
    if let Some(slot) = HISTOGRAM.buckets.get(histogram_bucket(length)) {
        slot.fetch_add(1, Ordering::Relaxed);
    }
    if let Some(shape) = shape {
        HISTOGRAM.bulk_words.fetch_add(
            u64::try_from(shape.bulk_words).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        HISTOGRAM.tail_bytes.fetch_add(
            u64::try_from(shape.tail_bytes).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        HISTOGRAM.unaligned_bytes.fetch_add(
            u64::try_from(shape.unaligned_bytes).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
    }
    if calls.is_multiple_of(HIST_REPORT_INTERVAL) {
        report_histogram(calls);
    }
}

/// Print one histogram line.
fn report_histogram(calls: u64) {
    let bucket = |index: usize| {
        HISTOGRAM
            .buckets
            .get(index)
            .map_or(0, |slot| slot.load(Ordering::Relaxed))
    };
    let counter = |value: &AtomicU64| value.load(Ordering::Relaxed);
    crate::kprintln!(
        "s895: usercopy-hist calls={} b8={} b16={} b32={} b64={} b128={} b256={} b512={} \
         b1024={} b4096={} b65536={} binf={} bulk_words={} tail_bytes={} unaligned_bytes={}",
        calls,
        bucket(0),
        bucket(1),
        bucket(2),
        bucket(3),
        bucket(4),
        bucket(5),
        bucket(6),
        bucket(7),
        bucket(8),
        bucket(9),
        bucket(10),
        counter(&HISTOGRAM.bulk_words),
        counter(&HISTOGRAM.tail_bytes),
        counter(&HISTOGRAM.unaligned_bytes),
    );
}

unsafe extern "C" {
    fn copy_from_user_asm(
        destination: *mut u8,
        source: *const u8,
        length: usize,
        shape: *mut CopyShape,
    ) -> isize;
    fn copy_to_user_asm(
        destination: *mut u8,
        source: *const u8,
        length: usize,
        shape: *mut CopyShape,
    ) -> isize;

    static __usercopy_fixup_start: u8;
    static __usercopy_fixup_end: u8;
}

#[cfg(target_arch = "aarch64")]
use crate::arch::aarch64::vectors::TrapFrame;
#[cfg(target_arch = "x86_64")]
use crate::arch::x86_64::trapframe::TrapFrame;

#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    r#"
    .section .text
    .global copy_from_user_asm
    .type copy_from_user_asm, @function
copy_from_user_asm:
    cld
    mov rcx, rdx
copy_from_user_start:
    rep movsb
copy_from_user_end:
    xor eax, eax
    ret
copy_from_user_fault:
    mov rax, -14
    ret
    .size copy_from_user_asm, . - copy_from_user_asm

    .global copy_to_user_asm
    .type copy_to_user_asm, @function
copy_to_user_asm:
    cld
    mov rcx, rdx
copy_to_user_start:
    rep movsb
copy_to_user_end:
    xor eax, eax
    ret
copy_to_user_fault:
    mov rax, -14
    ret
    .size copy_to_user_asm, . - copy_to_user_asm

    .section .rodata.usercopy_fixup, "a"
    .global __usercopy_fixup_start
__usercopy_fixup_start:
    .quad copy_from_user_start
    .quad copy_from_user_end
    .quad copy_from_user_fault
    .quad copy_to_user_start
    .quad copy_to_user_end
    .quad copy_to_user_fault
    .global __usercopy_fixup_end
__usercopy_fixup_end:
"#
);

#[cfg(target_arch = "aarch64")]
core::arch::global_asm!(
    r#"
    .section .text

    /* x0 = kernel destination, x1 = user source, x2 = length, x3 = optional shape counters.
     * The aligned path is the FreeBSD `copycommon` shape: 8-byte bulk then the exact tail. The
     * unaligned path stays byte-by-byte. Every faulting `ldtr`/`ldtrb` lies between the start and
     * end labels, so one fixup range covers the lead-in, bulk and tail. */
    .global copy_from_user_asm
    .type copy_from_user_asm, %function
copy_from_user_asm:
    mov x9, #0
    mov x8, #0
    mov x7, #0
    mov x10, #0
    orr x4, x0, x1
    ands x4, x4, #7
    b.eq 2f
    mov x10, x2
1:
    add x11, x1, x9
copy_from_user_start:
    ldtrb w6, [x11]
    strb w6, [x0, x9]
    add x9, x9, #1
    cmp x9, x2
    b.ne 1b
    b 9f
2:
    mov x7, x2
    cmp x2, #8
    b.lo 4f
    lsr x8, x2, #3
    and x7, x2, #7
    mov x5, x8
3:
    add x11, x1, x9
    ldtr x6, [x11]
    str x6, [x0, x9]
    add x9, x9, #8
    subs x5, x5, #1
    b.ne 3b
4:
    mov x2, x7
    cbz x2, 9f
5:
    add x11, x1, x9
    ldtrb w6, [x11]
    strb w6, [x0, x9]
    add x9, x9, #1
    subs x2, x2, #1
    b.ne 5b
9:
copy_from_user_end:
    cbz x3, 10f
    str x8, [x3]
    str x7, [x3, #8]
    str x10, [x3, #16]
10:
    mov x0, #0
    ret
copy_from_user_fault:
    mov x0, #14
    neg x0, x0
    ret
    .size copy_from_user_asm, . - copy_from_user_asm

    /* x0 = user destination, x1 = kernel source, x2 = length, x3 = optional shape counters.
     * Only the `sttr`/`sttrb` stores can fault on the user side; the kernel loads share the
     * range and a kernel-address fault is rejected by the handler before fixup. */
    .global copy_to_user_asm
    .type copy_to_user_asm, %function
copy_to_user_asm:
    mov x9, #0
    mov x8, #0
    mov x7, #0
    mov x10, #0
    orr x4, x0, x1
    ands x4, x4, #7
    b.eq 2f
    mov x10, x2
1:
    add x11, x0, x9
copy_to_user_start:
    ldrb w6, [x1, x9]
    sttrb w6, [x11]
    add x9, x9, #1
    cmp x9, x2
    b.ne 1b
    b 9f
2:
    mov x7, x2
    cmp x2, #8
    b.lo 4f
    lsr x8, x2, #3
    and x7, x2, #7
    mov x5, x8
3:
    ldr x6, [x1, x9]
    add x11, x0, x9
    sttr x6, [x11]
    add x9, x9, #8
    subs x5, x5, #1
    b.ne 3b
4:
    mov x2, x7
    cbz x2, 9f
5:
    ldrb w6, [x1, x9]
    add x11, x0, x9
    sttrb w6, [x11]
    add x9, x9, #1
    subs x2, x2, #1
    b.ne 5b
9:
copy_to_user_end:
    cbz x3, 10f
    str x8, [x3]
    str x7, [x3, #8]
    str x10, [x3, #16]
10:
    mov x0, #0
    ret
copy_to_user_fault:
    mov x0, #14
    neg x0, x0
    ret
    .size copy_to_user_asm, . - copy_to_user_asm

    .section .rodata.usercopy_fixup, "a"
    .global __usercopy_fixup_start
__usercopy_fixup_start:
    .quad copy_from_user_start
    .quad copy_from_user_end
    .quad copy_from_user_fault
    .quad copy_to_user_start
    .quad copy_to_user_end
    .quad copy_to_user_fault
    .global __usercopy_fixup_end
__usercopy_fixup_end:
"#
);

/// Copy user bytes into a kernel buffer.
pub fn copy_from_user(destination: &mut [u8], source: UserSlice) -> Result<(), Errno> {
    let length = usize::try_from(source.length()).map_err(|_| Errno::EFAULT)?;
    if length > destination.len() {
        return Err(Errno::EINVAL);
    }
    // SAFETY: the slice contains at least `length` writable bytes.
    unsafe { copy_from_user_raw(destination.as_mut_ptr(), source, length) }
}

/// Copy a syscall input after resolving any absent user pages in a lock-safe context.
pub(crate) fn copy_from_user_prepared(
    destination: &mut [u8],
    source: UserSlice,
) -> Result<(), Errno> {
    if source.length() > destination.len() as u64 {
        return Err(Errno::EINVAL);
    }
    crate::process::prepare_user_buffer(source, false)?;
    copy_from_user_present(destination, source)
}

/// Copy a syscall result after making its writable destination private where necessary.
pub(crate) fn copy_to_user_prepared(destination: UserSlice, source: &[u8]) -> Result<(), Errno> {
    if source.len() as u64 > destination.length() {
        return Err(Errno::EINVAL);
    }
    let destination = UserSlice::new(destination.address(), source.len() as u64)?;
    crate::process::prepare_user_buffer(destination, true)?;
    copy_to_user_present(destination, source)
}

/// Recheck the requested permissions and active root at the actual copy, without faulting in
/// pages. Endpoint callers have already prepared the chunk before taking their state lock.
fn with_present_user_buffer(
    slice: UserSlice,
    write: bool,
    copy: impl FnOnce() -> Result<(), Errno>,
) -> Result<(), Errno> {
    if slice.is_empty() {
        return copy();
    }
    let process = crate::process::current().ok_or(Errno::ESRCH)?;
    let mut slot = process.address_space.lock();
    let space = slot.as_mut().ok_or(Errno::EFAULT)?;
    if space.root().0 != crate::sched::context::read_cr3() {
        return Err(Errno::EFAULT);
    }
    slice.visit_pages(|page| {
        space
            .user_copy_page_ready(page, write)?
            .then_some(())
            .ok_or(Errno::EFAULT)
    })?;
    if !write {
        return copy();
    }
    let _critical = crate::sync::critical();
    let nofault = PREPARED_WRITE
        .get(crate::sched::smp::percpu::this_cpu())
        .ok_or(Errno::EFAULT)?;
    nofault.store(true, Ordering::Relaxed);
    let result = copy();
    nofault.store(false, Ordering::Relaxed);
    result
}

pub(crate) fn copy_from_user_present(
    destination: &mut [u8],
    source: UserSlice,
) -> Result<(), Errno> {
    with_present_user_buffer(source, false, || copy_from_user(destination, source))
}

pub(crate) fn copy_to_user_present(destination: UserSlice, source: &[u8]) -> Result<(), Errno> {
    with_present_user_buffer(destination, true, || copy_to_user(destination, source))
}

/// Copy into a kernel buffer that can contain uninitialized bytes.
///
/// # Safety
///
/// `destination` must be writable for `length` bytes and `length` must equal
/// the validated source length. A fault can leave the destination partly written.
pub(crate) unsafe fn copy_from_user_raw(
    destination: *mut u8,
    source: UserSlice,
    length: usize,
) -> Result<(), Errno> {
    if length == 0 {
        return Ok(());
    }
    #[cfg(target_arch = "x86_64")]
    {
        // CPL0 `rep movsb` reads a supervisor-only leaf; check the active user root before the
        // copy so `PROT_NONE` (and any other present non-user leaf) returns EFAULT.
        let root = crate::sched::context::read_cr3();
        if !crate::memory::uspace::user_range_user_accessible(
            root,
            source.address(),
            source.length(),
        ) {
            return Err(Errno::EFAULT);
        }
    }
    let mut shape = CopyShape::default();
    // SAFETY: the range was validated by `UserSlice` and the x86-64 leaf check above; the
    // assembly routine can still fault on a missing user page, in which case the fixup table
    // redirects it to `copy_from_user_fault`.
    let result = unsafe {
        copy_from_user_asm(
            destination,
            source.address() as *const u8,
            length,
            &mut shape,
        )
    };
    record_copy(length, (result >= 0).then_some(&shape));
    if result < 0 {
        Err(Errno::EFAULT)
    } else {
        Ok(())
    }
}

/// Copy kernel bytes into a user address.
pub fn copy_to_user(destination: UserSlice, source: &[u8]) -> Result<(), Errno> {
    if u64::try_from(source.len()).map_err(|_| Errno::EINVAL)? > destination.length() {
        return Err(Errno::EINVAL);
    }
    // SAFETY: the slice contains `source.len()` readable bytes.
    unsafe { copy_to_user_raw(destination, source.as_ptr(), source.len()) }
}

/// Copy from a kernel buffer without forming a Rust reference to it.
///
/// # Safety
///
/// `source` must be readable for `length` bytes and `length` must not exceed the
/// validated destination length. The caller must only expose bytes safe to
/// disclose to userspace, including any padding in the source.
pub(crate) unsafe fn copy_to_user_raw(
    destination: UserSlice,
    source: *const u8,
    length: usize,
) -> Result<(), Errno> {
    if length == 0 {
        return Ok(());
    }
    let mut shape = CopyShape::default();
    // SAFETY: the destination range was validated by `UserSlice`; the write can fault and is
    // redirected by the fixup table to `copy_to_user_fault`.
    let result =
        unsafe { copy_to_user_asm(destination.address() as *mut u8, source, length, &mut shape) };
    record_copy(length, (result >= 0).then_some(&shape));
    if result < 0 {
        Err(Errno::EFAULT)
    } else {
        Ok(())
    }
}

/// Probe-context transfer: hold the current VM stable without blocking and
/// never service a user page fault while the VM lock is held.
#[cfg(feature = "boot-modules")]
pub(crate) unsafe extern "C" fn probe_copy(
    user: u64,
    kernel: *mut u8,
    length: usize,
    write: bool,
    string: bool,
    fault: *mut u64,
) -> core::ffi::c_int {
    if length == 0 {
        return 0;
    }
    if fault.is_null() || kernel.is_null() {
        return core::ffi::c_int::from(Errno::EINVAL.0);
    }
    let result = crate::sched::with_current_thread_nosleep(|thread| {
        let range = UserSlice::new(user, length as u64).map_err(|error| (error, user))?;
        let mut space = thread
            .process
            .address_space
            .try_lock()
            .ok_or((Errno::EAGAIN, user))?;
        let space = space
            .as_mut()
            .filter(|space| space.root().0 == crate::sched::context::read_cr3())
            .ok_or((Errno::EFAULT, user))?;

        let cpu = crate::sched::smp::percpu::this_cpu();
        let fixup = PROBE_FAULTS.get(cpu).ok_or((Errno::EFAULT, user))?;
        fixup
            .compare_exchange(0, u64::MAX, Ordering::Relaxed, Ordering::Relaxed)
            .map_err(|_| (Errno::EAGAIN, user))?;
        // SAFETY: the module supplies the kernel buffer, the active user root is
        // pinned by the space lock, and this CPU's probe fixup slot is armed.
        let result = unsafe { transfer_probe_pages(space, range, kernel, write, string) };
        let fault_address = fixup.swap(0, Ordering::Relaxed);
        result.map_err(|address| {
            let address = if fault_address == u64::MAX {
                address
            } else {
                fault_address
            };
            (Errno::EFAULT, address)
        })
    })
    .unwrap_or(Err((Errno::EFAULT, user)));
    match result {
        Ok(()) => 0,
        Err((error, address)) => {
            // SAFETY: the module supplies aligned writable storage for the address.
            unsafe { fault.write(address) };
            core::ffi::c_int::from(error.0)
        }
    }
}

#[cfg(feature = "boot-modules")]
unsafe fn transfer_probe_pages(
    space: &mut crate::memory::uspace::UserAddressSpace,
    range: UserSlice,
    kernel: *mut u8,
    write: bool,
    string: bool,
) -> Result<(), u64> {
    const PAGE: u64 = raven_vma::PAGE_SIZE;
    let mut offset = 0u64;
    let mut buffer = [0u8; 64];
    while offset < range.length() {
        let address = range.address().saturating_add(offset);
        if !space.probe_user_page(address, write) {
            return Err(address);
        }
        let page_end = offset.saturating_add(PAGE.saturating_sub(address % PAGE));
        let chunk_end = range.length().min(page_end);
        let mut shape = CopyShape::default();
        while offset < chunk_end {
            let user = range.address().saturating_add(offset);
            let length = if string {
                1
            } else if write {
                chunk_end.saturating_sub(offset).min(buffer.len() as u64)
            } else {
                chunk_end.saturating_sub(offset)
            };
            // SAFETY: the module supplies the entire buffer, the chunk is within
            // a validated user page, and the assembly fixup is armed for faults.
            unsafe {
                let byte = kernel.add(offset as usize);
                let status = if write {
                    if crate::module::kernel_memory::read(
                        byte as usize,
                        buffer.as_mut_ptr().cast(),
                        length as usize,
                    ) != 0
                    {
                        return Err(byte as u64);
                    }
                    copy_to_user_asm(
                        user as *mut u8,
                        buffer.as_ptr(),
                        length as usize,
                        &mut shape,
                    )
                } else {
                    copy_from_user_asm(byte, user as *const u8, length as usize, &mut shape)
                };
                if status < 0 {
                    return Err(user);
                }
                if string {
                    let copied = if write {
                        buffer.first().copied()
                    } else {
                        Some(byte.read())
                    };
                    if copied == Some(0) {
                        return Ok(());
                    }
                }
            }
            offset = offset.saturating_add(length);
        }
    }
    Ok(())
}

/// Record a probe fault before the normal write-side COW handler can run.
#[inline]
fn probe_fault(address: u64) -> bool {
    #[cfg(feature = "boot-modules")]
    if let Some(slot) = PROBE_FAULTS.get(crate::sched::smp::percpu::this_cpu())
        && slot.load(Ordering::Relaxed) != 0
    {
        slot.store(address, Ordering::Relaxed);
        return true;
    }
    let _ = address;
    PREPARED_WRITE
        .get(crate::sched::smp::percpu::this_cpu())
        .is_some_and(|slot| slot.load(Ordering::Relaxed))
}

/// Copy a NUL-terminated user string into `buffer`, returning the UTF-8 view.
#[allow(dead_code)] // Path-taking syscalls added after S08 use this helper.
pub fn copy_cstr_from_user(address: u64, buffer: &mut [u8]) -> Result<&str, Errno> {
    if buffer.is_empty() {
        return Err(Errno::EINVAL);
    }
    let mut index = 0usize;
    while index < buffer.len() {
        let slice = UserSlice::new(address.checked_add(index as u64).ok_or(Errno::EFAULT)?, 1)?;
        let Some(byte) = buffer.get_mut(index) else {
            return Err(Errno::EFAULT);
        };
        copy_from_user(core::slice::from_mut(byte), slice)?;
        if *byte == 0 {
            let bytes = buffer.get(..index).ok_or(Errno::EFAULT)?;
            return core::str::from_utf8(bytes).map_err(|_| Errno::EINVAL);
        }
        index = index.saturating_add(1);
    }
    Err(Errno::ENAMETOOLONG)
}

/// Direction of the user access guarded by one fixup entry.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    /// The kernel reads from the user (`copy_from_user`).
    Read,
    /// The kernel writes to the user (`copy_to_user`).
    Write,
}

/// Return the fixup address and access direction when `return_address` is inside a usercopy
/// critical section.
///
/// The table is emitted in the order `copy_from_user`, `copy_to_user`; the parity of the entry
/// index therefore selects the direction.
fn fixup_for(return_address: u64) -> Option<(u64, Access)> {
    let start = core::ptr::addr_of!(__usercopy_fixup_start) as u64;
    let end = core::ptr::addr_of!(__usercopy_fixup_end) as u64;
    if end <= start {
        return None;
    }
    let count = end.saturating_sub(start) / FIXUP_ENTRY_BYTES;
    let mut index = 0u64;
    while index < count {
        let entry = start.saturating_add(index.saturating_mul(FIXUP_ENTRY_BYTES));
        // SAFETY: the linker-emitted table is an array of three u64 values per entry; the index is
        // bounded by the table size computed from its start and end symbols.
        let (entry_start, entry_end, fixup) = unsafe {
            (
                core::ptr::read_unaligned(entry as *const u64),
                core::ptr::read_unaligned(entry.saturating_add(8) as *const u64),
                core::ptr::read_unaligned(entry.saturating_add(16) as *const u64),
            )
        };
        if return_address >= entry_start && return_address < entry_end {
            let access = if index.is_multiple_of(2) {
                Access::Read
            } else {
                Access::Write
            };
            return Some((fixup, access));
        }
        index = index.saturating_add(1);
    }
    None
}

/// Handle a page fault that happened inside a usercopy critical section.
///
/// A write into a private copy-on-write mapping is logically writable: resolve the COW and let
/// the faulting instruction retry.  A read fault or a genuine permission violation is redirected
/// to the fixup label, which returns `EFAULT`.  Kernel-origin faults never reach this function
/// (the caller only calls it for a user address inside a usercopy range).
///
/// Returns true when the frame was either retried or moved to the fixup label.
#[cfg(target_arch = "x86_64")]
pub fn handle_page_fault(frame: &mut TrapFrame, cr2: u64) -> bool {
    if !is_user_address(cr2) {
        return false;
    }
    let Some((fixup, access)) = fixup_for(frame.rip) else {
        return false;
    };
    if !probe_fault(cr2) && access == Access::Write && crate::process::handle_page_fault(cr2) {
        // RIP is unchanged: the store/rep movsb retries against the now-private page.
        return true;
    }
    frame.rip = fixup;
    true
}

/// Handle an aarch64 same-EL data abort inside a usercopy critical section.
///
/// Same policy as the x86-64 handler: resolve COW for a write, otherwise redirect to the fixup
/// label so the routine delivers `-EFAULT` to its Rust wrapper.
#[cfg(target_arch = "aarch64")]
pub fn handle_fault_aarch64(frame: &mut TrapFrame) -> bool {
    if !is_user_address(frame.far) {
        return false;
    }
    let Some((fixup, access)) = fixup_for(frame.elr) else {
        return false;
    };
    if !probe_fault(frame.far)
        && access == Access::Write
        && crate::process::handle_page_fault(frame.far)
    {
        return true;
    }
    frame.elr = fixup;
    true
}

const _: () = assert!(FIXUP_ENTRY_BYTES == 24);
