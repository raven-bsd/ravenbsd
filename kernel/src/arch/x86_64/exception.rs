// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Exception and interrupt stubs and reporting.

use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::x86_64::syscall::{deliver_fault, terminate_fault};
use crate::arch::x86_64::trapframe::TrapFrame;
use crate::{backtrace, kprintln_emergency};
use raven_abi::layout::x86_64::HHDM_BASE;
use raven_abi::signal;

/// One-shot `log-lock-fault` injection marker.
static LOG_LOCK_INJECTED: AtomicBool = AtomicBool::new(false);

/// Direct-map window above [`HHDM_BASE`] valid for PC/return-address checks.
const HHDM_WINDOW: u64 = 1 << 47;

/// `log-lock-fault` boot flag: hold the log lock before the fatal exception transcript.
fn log_lock_fault() -> bool {
    crate::memory::paging::cmdline()
        .split_ascii_whitespace()
        .any(|token| token == "log-lock-fault")
}

const NAMES: [&str; 32] = [
    "divide error",
    "debug",
    "nmi",
    "breakpoint",
    "overflow",
    "bound range",
    "invalid opcode",
    "device not available",
    "double fault",
    "coprocessor segment overrun",
    "invalid tss",
    "segment not present",
    "stack-segment fault",
    "general protection",
    "page fault",
    "reserved",
    "x87 floating-point",
    "alignment check",
    "machine check",
    "simd floating-point",
    "virtualization",
    "control protection",
    "reserved",
    "reserved",
    "reserved",
    "reserved",
    "reserved",
    "reserved",
    "reserved",
    "reserved",
    "reserved",
    "reserved",
];

unsafe extern "C" {
    static ISR_TABLE: [u64; 256];
    static __kernel_start: u8;
    static __kernel_end: u8;
}

core::arch::global_asm!(
    r#"
    .section .text
    .global isr_common
    .type isr_common, @function
isr_common:
    /* Saved CS is at [rsp+24] for both error-code and dummy-error stubs. */
    test byte ptr [rsp+24], 3
    jz 1f
    swapgs
1:
    cld
    push rax
    push rbx
    push rcx
    push rdx
    push rsi
    push rdi
    push rbp
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15
    mov rbp, rsp
    and rsp, -16
    mov rdi, rbp
    call exception_dispatch
    mov rdi, rbp
    call exception_exit_check
    mov rsp, rbp
    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rbp
    pop rdi
    pop rsi
    pop rdx
    pop rcx
    pop rbx
    pop rax
    add rsp, 16
    /* Saved CS is at [rsp+8] now; pair the entry swapgs for ring 3. */
    test byte ptr [rsp+8], 3
    jz 2f
    swapgs
2:
    iretq

    .macro isr n
    .global isr_\n
isr_\n:
    .if (\n == 8) || (\n == 10) || (\n == 11) || (\n == 12) || (\n == 13) || (\n == 14) || (\n == 17) || (\n == 21) || (\n == 29) || (\n == 30)
    push \n
    .else
    push 0
    push \n
    .endif
    jmp isr_common
    .endm

    .irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63,64,65,66,67,68,69,70,71,72,73,74,75,76,77,78,79,80,81,82,83,84,85,86,87,88,89,90,91,92,93,94,95,96,97,98,99,100,101,102,103,104,105,106,107,108,109,110,111,112,113,114,115,116,117,118,119,120,121,122,123,124,125,126,127,128,129,130,131,132,133,134,135,136,137,138,139,140,141,142,143,144,145,146,147,148,149,150,151,152,153,154,155,156,157,158,159,160,161,162,163,164,165,166,167,168,169,170,171,172,173,174,175,176,177,178,179,180,181,182,183,184,185,186,187,188,189,190,191,192,193,194,195,196,197,198,199,200,201,202,203,204,205,206,207,208,209,210,211,212,213,214,215,216,217,218,219,220,221,222,223,224,225,226,227,228,229,230,231,232,233,234,235,236,237,238,239,240,241,242,243,244,245,246,247,248,249,250,251,252,253,254,255
    isr \n
    .endr

    .section .rodata
    .global ISR_TABLE
ISR_TABLE:
    .irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63,64,65,66,67,68,69,70,71,72,73,74,75,76,77,78,79,80,81,82,83,84,85,86,87,88,89,90,91,92,93,94,95,96,97,98,99,100,101,102,103,104,105,106,107,108,109,110,111,112,113,114,115,116,117,118,119,120,121,122,123,124,125,126,127,128,129,130,131,132,133,134,135,136,137,138,139,140,141,142,143,144,145,146,147,148,149,150,151,152,153,154,155,156,157,158,159,160,161,162,163,164,165,166,167,168,169,170,171,172,173,174,175,176,177,178,179,180,181,182,183,184,185,186,187,188,189,190,191,192,193,194,195,196,197,198,199,200,201,202,203,204,205,206,207,208,209,210,211,212,213,214,215,216,217,218,219,220,221,222,223,224,225,226,227,228,229,230,231,232,233,234,235,236,237,238,239,240,241,242,243,244,245,246,247,248,249,250,251,252,253,254,255
    .quad isr_\n
    .endr
"#
);

/// Address of the stub for `vector`, or zero for an out-of-range vector.
pub fn isr_address(vector: u16) -> u64 {
    if vector as usize >= 256 {
        return 0;
    }
    // SAFETY: `vector` was bounds checked and the table has 256 entries.
    unsafe {
        core::ptr::addr_of!(ISR_TABLE)
            .cast::<u64>()
            .add(vector as usize)
            .read()
    }
}

/// Exit a retiring user thread before the stub can return to ring 3.
#[unsafe(no_mangle)]
pub extern "C" fn exception_exit_check(frame: &TrapFrame) {
    if frame.cs & 3 == 3 && crate::sched::current_thread_retiring() {
        crate::sched::exit_thread(0);
    }
}

/// Rust side of the exception stubs.
#[unsafe(no_mangle)]
pub extern "C" fn exception_dispatch(frame: &mut TrapFrame) {
    let from_user = frame.cs & 3 == 3;
    #[cfg(feature = "boot-modules")]
    if from_user {
        crate::module::registers::with_user_frame(frame, |frame| {
            exception_dispatch_inner(frame, from_user);
        });
        return;
    }
    exception_dispatch_inner(frame, from_user);
}

fn exception_dispatch_inner(frame: &mut TrapFrame, from_user: bool) {
    let vector = frame.vector as usize;
    if from_user && crate::sched::current_thread_retiring() {
        crate::sched::exit_thread(0);
    }
    if vector == 3 {
        if from_user {
            if deliver_fault(frame, signal::FAULT_BREAKPOINT, frame.rip) {
                return;
            }
            terminate_fault(signal::FAULT_BREAKPOINT);
        }
        kprintln_emergency!("EXCEPTION: breakpoint");
        return;
    }
    if vector == 0 && from_user {
        if deliver_fault(frame, signal::FAULT_DIVIDE, frame.rip) {
            return;
        }
        terminate_fault(signal::FAULT_DIVIDE);
    }
    if vector == 6 && from_user {
        if deliver_fault(frame, signal::FAULT_ILLEGAL, frame.rip) {
            return;
        }
        terminate_fault(signal::FAULT_ILLEGAL);
    }
    if vector == 17 && from_user {
        if deliver_fault(frame, signal::FAULT_MISALIGN, frame.rip) {
            return;
        }
        terminate_fault(signal::FAULT_MISALIGN);
    }
    if vector == 14 {
        #[cfg(feature = "boot-modules")]
        if !from_user
            && frame.error_code & 0x10 == 0
            && crate::module::kernel_memory::fixup(&mut frame.rip)
        {
            return;
        }
        let cr2 = read_cr2();
        if crate::usercopy::handle_page_fault(frame, cr2) {
            return;
        }
        if from_user {
            let access = if frame.error_code & 0x10 != 0 {
                raven_pager::FaultAccess::Execute
            } else if frame.error_code & 2 != 0 {
                raven_pager::FaultAccess::Write
            } else {
                raven_pager::FaultAccess::Read
            };
            if crate::process::handle_page_fault_access(cr2, access) {
                return;
            }
            if crate::sched::current_thread_retiring() {
                crate::sched::exit_thread(0);
            }
            let pager_kind = crate::process::take_fault_kind();
            if pager_kind != 0 {
                if deliver_fault(frame, pager_kind, cr2) {
                    return;
                }
                terminate_fault(pager_kind);
            }
            let kind = if frame.error_code & 1 == 0 {
                signal::FAULT_PAGE_NOMAP
            } else {
                signal::FAULT_PAGE_PERM
            };
            if deliver_fault(frame, kind, cr2) {
                return;
            }
            // K495 rev181: the fault RIP alone cannot identify the null/data source. Print the
            // general registers next to the fault line so the owner can map the instruction.
            let pid = crate::process::current().map_or(0, |process| process.id);
            crate::kprintln!(
                "process: fault-regs pid={} rip=0x{:x} rsp=0x{:x} rax=0x{:x} rbx=0x{:x} \
                 rcx=0x{:x} rdx=0x{:x} rsi=0x{:x} rdi=0x{:x} rbp=0x{:x} r8=0x{:x} \
                 r9=0x{:x} r10=0x{:x} r11=0x{:x} r12=0x{:x} r13=0x{:x} r14=0x{:x} \
                 r15=0x{:x} cr2=0x{:x} err=0x{:x}",
                pid,
                frame.rip,
                frame.rsp,
                frame.rax,
                frame.rbx,
                frame.rcx,
                frame.rdx,
                frame.rsi,
                frame.rdi,
                frame.rbp,
                frame.r8,
                frame.r9,
                frame.r10,
                frame.r11,
                frame.r12,
                frame.r13,
                frame.r14,
                frame.r15,
                cr2,
                frame.error_code
            );
            crate::process::page_fault(cr2, frame.rip);
        }
    }
    if vector >= 32 {
        if crate::driver::irq::handle_interrupt(vector as u8) {
            return;
        }
        // An interrupt outside the driver pool.  Do not take the serial lock here: record the
        // vector and let the next IRQ syscall report it from process context.
        crate::driver::irq::note_unexpected(vector as u8);
        return;
    }
    if from_user {
        crate::process::user_exception(vector);
    }

    if !from_user && log_lock_fault() && !LOG_LOCK_INJECTED.swap(true, Ordering::AcqRel) {
        crate::log::hold_lock_for_test();
    }

    let name = NAMES.get(vector).copied().unwrap_or("unknown");
    kprintln_emergency!(
        "EXCEPTION: {} (vector {}, error {:#x})",
        name,
        vector,
        frame.error_code
    );
    kprintln_emergency!(
        "r15={:016x} r14={:016x} r13={:016x} r12={:016x} r11={:016x} r10={:016x}",
        frame.r15,
        frame.r14,
        frame.r13,
        frame.r12,
        frame.r11,
        frame.r10
    );
    kprintln_emergency!(
        "r9={:016x} r8={:016x} rbp={:016x} rdi={:016x} rsi={:016x} rdx={:016x}",
        frame.r9,
        frame.r8,
        frame.rbp,
        frame.rdi,
        frame.rsi,
        frame.rdx
    );
    kprintln_emergency!(
        "rcx={:016x} rbx={:016x} rax={:016x} vector={} error={:#x}",
        frame.rcx,
        frame.rbx,
        frame.rax,
        frame.vector,
        frame.error_code
    );
    kprintln_emergency!(
        "rip={:016x} cs={:016x} rflags={:016x} rsp={:016x} ss={:016x}",
        frame.rip,
        frame.cs,
        frame.rflags,
        frame.rsp,
        frame.ss
    );

    if vector == 14 {
        kprintln_emergency!("cr2=0x{:016x}", read_cr2());
        let error = frame.error_code;
        kprintln_emergency!(
            "page-fault: present={} write={} user={} reserved={} instruction={}",
            error & 1,
            (error >> 1) & 1,
            (error >> 2) & 1,
            (error >> 3) & 1,
            (error >> 4) & 1
        );
    }
    kprintln_emergency!("cr3=0x{:016x}", read_cr3());
    kprintln_emergency!("handler_rsp=0x{:016x}", frame as *const TrapFrame as u64);
    dump_backtrace(frame);

    if crate::log::test_exit() {
        crate::boot::exit_qemu(0x11);
    }
    crate::arch::halt();
}

fn read_cr2() -> u64 {
    let value: u64;
    // SAFETY: reading CR2 is a ring-0 operation with no memory side effects.
    unsafe {
        core::arch::asm!("mov {}, cr2", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

fn read_cr3() -> u64 {
    let value: u64;
    // SAFETY: reading CR3 is a ring-0 operation with no memory side effects.
    unsafe {
        core::arch::asm!("mov {}, cr3", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

fn valid_backtrace_address(address: u64) -> bool {
    let kernel_start = core::ptr::addr_of!(__kernel_start) as u64;
    let kernel_end = core::ptr::addr_of!(__kernel_end) as u64;
    let hhdm_end = HHDM_BASE.saturating_add(HHDM_WINDOW);
    (address >= kernel_start && address < kernel_end)
        || (address >= HHDM_BASE && address < hhdm_end)
}

fn dump_backtrace(frame: &TrapFrame) {
    let read = |address: u64| -> Option<u64> {
        let end = address.checked_add(8)?;
        if !valid_backtrace_address(address) || !valid_backtrace_address(end) {
            return None;
        }
        // SAFETY: both ends of the 8-byte read are inside the kernel image or HHDM window.
        unsafe { Some(core::ptr::read_volatile(address as *const u64)) }
    };
    kprintln_emergency!("backtrace:");
    let count = backtrace::walk(
        frame.rbp,
        read,
        valid_backtrace_address,
        |depth, rbp, rip| {
            kprintln_emergency!("bt[{}] rip=0x{:016x} rbp=0x{:016x}", depth, rip, rbp);
        },
    );
    if count == 0 {
        kprintln_emergency!("bt[] <no frame>");
    }
}
