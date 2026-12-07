// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! S881 rusage-counter fixture. It calls the public C entry points (`getrusage`, `fork`,
//! `waitpid`) and drives real kernel fault and scheduler events, so a literal zero cannot
//! satisfy the assertion: a newly mapped page must advance `ru_minflt`, a pager-backed absent
//! page must advance `ru_majflt`, a blocking sleep must advance `ru_nvcsw`, and a reaped child's
//! counters must roll into `RUSAGE_CHILDREN`.

#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, Ordering};

use raven_abi::types::{Handle, prot};
use raven_ipc::protocol::{self, Opcode, PACKET_SIZE};
use raven_libc as _;
use raven_libc_abi::structs::Rusage;
use raven_pager::{PAGE_IN, PagerPacket};
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys;

entry!(main);

const RUSAGE_SELF: i32 = 0;
const RUSAGE_CHILDREN: i32 = -1;
const EINVAL: i32 = 22;
const PAGE: usize = 4096;
const PAGER_STACK_SIZE: usize = 64 * 1024;
const CHILD_STACK_SIZE: usize = 64 * 1024;
const SLEEP_NS: u64 = 20_000_000;
/// Raw `proc_fork(src, flags) -> child handle` (kernel `process_ctl.rs`, S50b).
const PROC_FORK: usize = 0x39;
/// Raw `proc_wait(handle, *code) -> 0` (contract C21 predecessor).
const PROC_WAIT: usize = 0x31;

static PAGER_READY: AtomicBool = AtomicBool::new(false);

#[repr(align(16))]
struct PagerStack([u8; PAGER_STACK_SIZE]);

#[repr(align(16))]
struct ChildStack([u8; CHILD_STACK_SIZE]);

static mut PAGER_STACK: PagerStack = PagerStack([0; PAGER_STACK_SIZE]);
static mut CHILD_STACK: ChildStack = ChildStack([0; CHILD_STACK_SIZE]);

unsafe extern "C" {
    fn getrusage(who: i32, usage: *mut Rusage) -> i32;
    fn __errno_location() -> *mut i32;
}

fn errno() -> i32 {
    // SAFETY: ravenlibc returns the calling thread's live errno cell.
    unsafe { *__errno_location() }
}

fn usage(who: i32) -> Result<Rusage, i32> {
    let mut value = Rusage::ZERO;
    // SAFETY: `value` is a live writable record.
    let result = unsafe { getrusage(who, &mut value) };
    if result == 0 {
        Ok(value)
    } else {
        Err(errno())
    }
}

fn touch(address: usize, byte: u8) {
    // SAFETY: the fixture mapped this page read/write and owns the range.
    unsafe { core::ptr::write_volatile(address as *mut u8, byte) };
}

fn read(address: usize) -> u8 {
    // SAFETY: the fixture mapped this page readable and owns the range.
    unsafe { core::ptr::read_volatile(address as *const u8) }
}

fn proc_fork() -> Result<Handle, raven_abi::errno::Errno> {
    // SAFETY: PROC_FORK takes scalar arguments only.
    let raw = unsafe { sys::syscall2(PROC_FORK, Handle::SELF_PROC.0 as usize, 0) };
    raven_abi::errno::Errno::from_ret(raw).and_then(|value| {
        u32::try_from(value)
            .map(Handle)
            .map_err(|_| raven_abi::errno::Errno::EINVAL)
    })
}

fn proc_wait(child: Handle) -> Result<i32, raven_abi::errno::Errno> {
    let mut code = 0i32;
    // SAFETY: `code` is a live writable int.
    let raw = unsafe {
        sys::syscall2(
            PROC_WAIT,
            child.0 as usize,
            (&mut code as *mut i32) as usize,
        )
    };
    raven_abi::errno::Errno::from_ret(raw).map(|_| code)
}

/// Child body: take the COW fault on `cow`, block once, then report both counters.
extern "C" fn child_entry(cow: usize) -> ! {
    let before = match usage(RUSAGE_SELF) {
        Ok(value) => value,
        Err(_) => sys::exit(1),
    };
    touch(cow, 0x22);
    let _ = sys::nanosleep(SLEEP_NS);
    let after = match usage(RUSAGE_SELF) {
        Ok(value) => value,
        Err(_) => sys::exit(1),
    };
    let counters_advanced = after.ru_minflt > before.ru_minflt
        && (after.ru_nvcsw > before.ru_nvcsw || after.ru_nivcsw > before.ru_nivcsw);
    sys::exit(if counters_advanced { 0 } else { 1 });
}

fn spawn_child(cow: usize) -> Result<Handle, raven_abi::errno::Errno> {
    let child = proc_fork()?;
    // SAFETY: the fixture owns CHILD_STACK and only passes its top to THREAD_CREATE.
    let base = unsafe { core::ptr::addr_of_mut!(CHILD_STACK.0) as usize };
    let top = base.saturating_add(CHILD_STACK_SIZE);
    if let Err(error) = sys::thread_create(
        child,
        child_entry as *const () as usize,
        top,
        cow,
    ) {
        let _ = sys::handle_close(child);
        return Err(error);
    }
    Ok(child)
}

fn reap(child: Handle) -> i32 {
    let code = proc_wait(child).unwrap_or(-1);
    let _ = sys::handle_close(child);
    code
}

/// Serve page-in requests for the pager-backed object the main thread faults on.
extern "C" fn pager_thread(object: usize) -> ! {
    let object = Handle(u32::try_from(object).unwrap_or(0));
    let page = [0x5au8; PAGE];
    let mut bytes = [0u8; PACKET_SIZE];
    PAGER_READY.store(true, Ordering::Release);
    loop {
        let Ok(request) = sys::recv(&mut bytes) else {
            continue;
        };
        let Ok(mut packet) = protocol::decode(&bytes) else {
            continue;
        };
        if packet.opcode != Opcode::Call.as_u16() {
            packet.status = i32::from(raven_abi::errno::Errno::EPROTO.0);
        } else if let Ok(fault) = PagerPacket::decode(packet.data_bytes())
            && fault.kind == PAGE_IN
        {
            match usize::try_from(fault.offset) {
                Ok(offset) => match sys::pager_supply(object, offset, &page) {
                    Ok(()) => packet.status = 0,
                    Err(error) => packet.status = i32::from(error.0),
                },
                Err(_) => packet.status = i32::from(raven_abi::errno::Errno::EINVAL.0),
            }
        } else {
            packet.status = i32::from(raven_abi::errno::Errno::EPROTO.0);
        }
        packet.data_len = 0;
        let mut response = [0u8; PACKET_SIZE];
        if protocol::encode(&packet, &mut response).is_ok() {
            let _ = sys::send(request, &response);
        }
    }
}

fn spawn_pager(object: Handle) -> Result<(), ()> {
    // SAFETY: the fixture owns PAGER_STACK and only passes its top to THREAD_CREATE.
    let base = unsafe { core::ptr::addr_of_mut!(PAGER_STACK.0) as usize };
    let top = base.saturating_add(PAGER_STACK_SIZE);
    sys::thread_create(
        Handle::SELF_PROC,
        pager_thread as *const () as usize,
        top,
        object.0 as usize,
    )
    .map(|_| ())
    .map_err(|_| ())
}

fn main(_args: raven_rt::Args) -> i32 {
    if sys::scheme_register("s881-rusage-pager").is_err() {
        println!("s881-rusage: fail scheme-register");
        return 1;
    }

    // R01 minor fault: fork a COW page and let the child's first write take the copy fault.
    // Anonymous mappings are eager, so a COW fault is the minor path this kernel actually takes.
    let cow = match sys::map_anonymous(PAGE) {
        Ok(base) => base,
        Err(error) => {
            println!("s881-rusage: fail cow-map errno={}", error.0);
            return 1;
        }
    };
    touch(cow, 0x11);
    let minor_child = match spawn_child(cow) {
        Ok(child) => child,
        Err(error) => {
            println!("s881-rusage: fail cow-fork errno={}", error.0);
            return 1;
        }
    };
    let minor_status = reap(minor_child);
    if minor_status != 0 {
        println!("s881-rusage: fail minflt status={minor_status}");
        return 1;
    }

    // R01 major fault: read an absent page of a pager-backed object served by this process.
    let object = match sys::memobj_create_pager(PAGE) {
        Ok(object) => object,
        Err(error) => {
            println!("s881-rusage: fail memobj errno={}", error.0);
            return 1;
        }
    };
    if spawn_pager(object).is_err() {
        println!("s881-rusage: fail pager-thread");
        return 1;
    }
    let before_major = match usage(RUSAGE_SELF) {
        Ok(value) => value,
        Err(error) => {
            println!("s881-rusage: fail major-before errno={error}");
            return 1;
        }
    };
    let mapped = match sys::map_object(object, 0, PAGE, prot::READ as usize, false) {
        Ok(address) => address,
        Err(error) => {
            println!("s881-rusage: fail paged-map errno={}", error.0);
            return 1;
        }
    };
    let _ = read(mapped);
    let after_major = match usage(RUSAGE_SELF) {
        Ok(value) => value,
        Err(error) => {
            println!("s881-rusage: fail major-after errno={error}");
            return 1;
        }
    };
    if after_major.ru_majflt <= before_major.ru_majflt {
        println!(
            "s881-rusage: fail majflt {} -> {}",
            before_major.ru_majflt, after_major.ru_majflt
        );
        return 1;
    }

    // R02 voluntary context switch: a blocking sleep yields the CPU and is woken.
    let before_switch = match usage(RUSAGE_SELF) {
        Ok(value) => value,
        Err(error) => {
            println!("s881-rusage: fail switch-before errno={error}");
            return 1;
        }
    };
    if sys::nanosleep(SLEEP_NS).is_err() {
        println!("s881-rusage: fail nanosleep");
        return 1;
    }
    let after_switch = match usage(RUSAGE_SELF) {
        Ok(value) => value,
        Err(error) => {
            println!("s881-rusage: fail switch-after errno={error}");
            return 1;
        }
    };
    if after_switch.ru_nvcsw <= before_switch.ru_nvcsw
        && after_switch.ru_nivcsw <= before_switch.ru_nivcsw
    {
        println!(
            "s881-rusage: fail switches {} {} -> {} {}",
            before_switch.ru_nvcsw,
            before_switch.ru_nivcsw,
            after_switch.ru_nvcsw,
            after_switch.ru_nivcsw
        );
        return 1;
    }

    // R03 children roll-up: a child that faults and blocks contributes to RUSAGE_CHILDREN.
    let children_before = match usage(RUSAGE_CHILDREN) {
        Ok(value) => value,
        Err(error) => {
            println!("s881-rusage: fail children-before errno={error}");
            return 1;
        }
    };
    let cow_child = match sys::map_anonymous(PAGE) {
        Ok(base) => {
            touch(base, 0x33);
            base
        }
        Err(error) => {
            println!("s881-rusage: fail child-map errno={}", error.0);
            return 1;
        }
    };
    let child = match spawn_child(cow_child) {
        Ok(child) => child,
        Err(error) => {
            println!("s881-rusage: fail child-fork errno={}", error.0);
            return 1;
        }
    };
    let child_status = reap(child);
    if child_status != 0 {
        println!("s881-rusage: fail child-counters status={child_status}");
        return 1;
    }
    let children_after = match usage(RUSAGE_CHILDREN) {
        Ok(value) => value,
        Err(error) => {
            println!("s881-rusage: fail children-after errno={error}");
            return 1;
        }
    };
    if children_after.ru_minflt <= children_before.ru_minflt
        || (children_after.ru_nvcsw <= children_before.ru_nvcsw
            && children_after.ru_nivcsw <= children_before.ru_nivcsw)
    {
        println!(
            "s881-rusage: fail children minflt={} nvcsw={} nivcsw={}",
            children_after.ru_minflt, children_after.ru_nvcsw, children_after.ru_nivcsw
        );
        return 1;
    }

    // R03: the real time/maxrss fields stay real and the unknown selector stays EINVAL.
    let self_after = match usage(RUSAGE_SELF) {
        Ok(value) => value,
        Err(error) => {
            println!("s881-rusage: fail self-final errno={error}");
            return 1;
        }
    };
    if self_after.ru_maxrss <= 0 {
        println!("s881-rusage: fail maxrss={}", self_after.ru_maxrss);
        return 1;
    }
    let mut unknown = Rusage::ZERO;
    // SAFETY: `unknown` is a live writable record.
    let unknown_rc = unsafe { getrusage(2, &mut unknown) };
    let unknown_errno = errno();
    if unknown_rc != -1 || unknown_errno != EINVAL {
        println!("s881-rusage: fail selector rc={unknown_rc} errno={unknown_errno}");
        return 1;
    }

    println!(
        "s881-rusage: minflt=ok majflt {}->{} nvcsw {}->{} children minflt={}",
        before_major.ru_majflt,
        after_major.ru_majflt,
        before_switch.ru_nvcsw,
        after_switch.ru_nvcsw,
        children_after.ru_minflt
    );
    println!("s881-rusage: ok");
    let _ = PAGER_READY.load(Ordering::Acquire);
    0
}
