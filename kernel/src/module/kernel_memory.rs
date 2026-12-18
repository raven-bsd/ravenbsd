// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Copy from ordinary kernel memory at a single recoverable load instruction.

use core::{
    arch::global_asm,
    ffi::{c_int, c_void},
    ptr,
};

use raven_abi::errno::Errno;
#[cfg(target_arch = "aarch64")]
use raven_abi::layout::aarch64::KERNEL_HEAP_BASE;
#[cfg(target_arch = "x86_64")]
use raven_abi::layout::x86_64::KERNEL_HEAP_BASE;
use raven_bootinfo::MemoryKind;

use super::{HHDM_BASE, MODULE_BASE};
use crate::memory::{heap, paging};

unsafe extern "C" {
    static __kernel_end: u8;
    static raven_probe_kernel_load: u8;
    static raven_probe_kernel_fixup: u8;
    fn raven_probe_kernel_read(address: usize, target: *mut c_void, length: usize) -> c_int;
}

#[cfg(target_arch = "x86_64")]
global_asm!(
    r#"
    .section .text
    .global raven_probe_kernel_read
    .type raven_probe_kernel_read,@function
raven_probe_kernel_read:
    xor eax, eax
    test rdx, rdx
    jz 2f
    .global raven_probe_kernel_load
raven_probe_kernel_load:
    mov cl, byte ptr [rdi]
    mov byte ptr [rsi], cl
    inc rdi
    inc rsi
    dec rdx
    jnz raven_probe_kernel_load
2:
    ret
    .global raven_probe_kernel_fixup
raven_probe_kernel_fixup:
    mov eax, -1
    ret
    .size raven_probe_kernel_read, .-raven_probe_kernel_read
"#
);

#[cfg(target_arch = "aarch64")]
global_asm!(
    r#"
    .section .text
    .global raven_probe_kernel_read
    .type raven_probe_kernel_read,%function
raven_probe_kernel_read:
    cbz x2, 2f
    .global raven_probe_kernel_load
raven_probe_kernel_load:
    ldrb w3, [x0], #1
    strb w3, [x1], #1
    subs x2, x2, #1
    b.ne raven_probe_kernel_load
2:
    mov w0, #0
    ret
    .global raven_probe_kernel_fixup
raven_probe_kernel_fixup:
    mov w0, #-1
    ret
    .size raven_probe_kernel_read, .-raven_probe_kernel_read
"#
);

pub(super) extern "C" fn range(address: usize, length: usize) -> bool {
    if length == 0 {
        return true;
    }
    let address = address as u64;
    let Some(end) = address.checked_add(length as u64) else {
        return false;
    };
    if address >= MODULE_BASE && end <= ptr::addr_of!(__kernel_end) as u64 {
        return true;
    }
    if address >= KERNEL_HEAP_BASE
        && end <= KERNEL_HEAP_BASE.saturating_add(heap::MMIO_WINDOW_OFFSET)
    {
        return true;
    }
    if address < HHDM_BASE || end > KERNEL_HEAP_BASE {
        return false;
    }
    let first = address.saturating_sub(HHDM_BASE);
    let end = end.saturating_sub(HHDM_BASE);
    paging::memory_map().iter().any(|region| {
        matches!(
            region.kind(),
            Some(
                MemoryKind::Usable
                    | MemoryKind::LoaderReclaimable
                    | MemoryKind::KernelAndModules
                    | MemoryKind::AcpiReclaimable
            )
        ) && region.base <= first
            && region.end().is_some_and(|last| end <= last)
    })
}

pub(crate) unsafe extern "C" fn read(address: usize, target: *mut c_void, length: usize) -> c_int {
    if length == 0 {
        return 0;
    }
    if target.is_null() || !range(address, length) {
        return c_int::from(Errno::EFAULT.0);
    }
    // SAFETY: the module supplies a writable kernel buffer. The source is in an
    // ordinary kernel range; its load has an exact instruction-pointer fixup.
    if unsafe { raven_probe_kernel_read(address, target, length) } == 0 {
        0
    } else {
        c_int::from(Errno::EFAULT.0)
    }
}

/// Recover a data fault only at the guarded kernel load.
pub(crate) fn fixup(ip: &mut u64) -> bool {
    if *ip != ptr::addr_of!(raven_probe_kernel_load) as u64 {
        return false;
    }
    *ip = ptr::addr_of!(raven_probe_kernel_fixup) as u64;
    true
}
