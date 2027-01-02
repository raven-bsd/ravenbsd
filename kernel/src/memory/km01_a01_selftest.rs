// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `selftest=km01-a01`: software page-table reader lifetime on live objects.
//!
//! The test suspends the production x86-64 software usercopy walk after it has read the parent
//! descriptor naming a child table and immediately before it dereferences that child. Another
//! CPU detaches the child with a one-page unmap, delivers a fixed TLB IPI or an NMI completion,
//! and must remain blocked from releasing the detached table frames until the suspended reader
//! leaves its `TableReaderGuard`. A third CPU observes the release gate and proves the detached
//! frames were not allocator-reusable while the reader was still suspended.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};

use raven_abi::errno::Errno;
use raven_abi::types::prot;
use raven_rmm::{PhysAddr, VirtAddr, X86_64Encoding};
use raven_usercopy::UserSlice;

use crate::boot;
use crate::kprintln;
use crate::memory::aspace::AddressSpace;
use crate::memory::frame;
use crate::memory::paging;
use crate::memory::table_reader;
use crate::memory::uspace::{self, UserAddressSpace};
use crate::process::robust;
use crate::sched;
use crate::sched::sleep;
use crate::sched::thread::ThreadState;
use crate::time;

const PAGE: u64 = 4096;
const USER_BASE: u64 = 0x0000_0000_5000_0000;
/// One GiB keeps each phase in a distinct lower-half root entry (and therefore a distinct
/// detachable level-2 child table).
const PHASE_STRIDE: u64 = 0x0000_0001_0000_0000;
const ROBUST_HEAD_SIZE: u64 = 24;
const WAIT_NS: u64 = 3_000_000_000;

const MODE_ORDINARY_IPI: u8 = 0;
const MODE_ORDINARY_NMI: u8 = 1;
const MODE_ROBUST_NMI: u8 = 2;
const MODE_PREPARED_OK: u8 = 3;
const MODE_PREPARED_ERR: u8 = 4;
const MODE_FAULT_READ: u8 = 5;
const MODE_NEW_CHILD_WALK: u8 = 6;

static CASE_ADDRESS: AtomicU64 = AtomicU64::new(0);
static READER_MODE: AtomicU32 = AtomicU32::new(0);
static CASE_START: AtomicBool = AtomicBool::new(false);
static CONTROLLER_READY: AtomicBool = AtomicBool::new(false);
static CONTROLLER_DONE: AtomicBool = AtomicBool::new(false);
static READER_DONE: AtomicBool = AtomicBool::new(false);
static READER_STATUS: AtomicI32 = AtomicI32::new(i32::MIN);
/// Deliberately Relaxed coordination for the new-child-publication row. The monitor writes
/// `PUBLISH_GO` after mapping and a separate releaser thread consumes it before calling the
/// production pause-release helper. Both receiving CPUs keep local interrupts disabled across
/// their receiving windows, excluding timer/work-stealing scheduler-mutex acquisitions as well as
/// keeping Relaxed atomics from establishing a happens-before edge from the mapping writes to the
/// reader. The descriptors' own Release/Acquire ordering is what orders child initialization
/// with the resumed traversal.
static PUBLISH_RELEASER_READY: AtomicBool = AtomicBool::new(false);
static PUBLISH_GO: AtomicBool = AtomicBool::new(false);
static FROZEN_FREE: AtomicU64 = AtomicU64::new(0);
static DETACHED_FRAMES: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];
fn fail(step: u32) -> ! {
    kprintln!("km01-a01: failed step={step}");
    boot::exit_qemu(0x11);
}

fn kernel_process() -> alloc::sync::Arc<crate::process::Process> {
    match sched::kernel_process() {
        Some(process) => process,
        None => fail(1),
    }
}

fn map_page(address: u64, protection: u8, step: u32) {
    let process = kernel_process();
    let mut guard = process.address_space.lock();
    let Some(space) = guard.as_mut() else {
        fail(step);
    };
    if space.map_anonymous(address, PAGE, protection).is_err() {
        fail(step.saturating_add(1));
    }
}

fn write_user(address: u64, bytes: &[u8], step: u32) {
    let process = kernel_process();
    let mut guard = process.address_space.lock();
    let Some(space) = guard.as_mut() else {
        fail(step);
    };
    if space.write_user(address, bytes).is_err() {
        fail(step.saturating_add(1));
    }
}

fn space_binding(step: u32) -> (u64, crate::memory::root_lifecycle::RootIncarnation) {
    let process = kernel_process();
    let guard = process.address_space.lock();
    let Some(space) = guard.as_ref() else {
        fail(step);
    };
    (space.root().0, space.root_incarnation())
}

fn unmap_page(address: u64, step: u32) -> crate::memory::uspace::UnmapDeferred {
    let process = kernel_process();
    let mut guard = process.address_space.lock();
    let Some(space) = guard.as_mut() else {
        fail(step);
    };
    match space.unmap(address, PAGE) {
        Ok(deferred) => deferred,
        Err(_) => fail(step.saturating_add(1)),
    }
}

/// Collect the three intermediate table frames that a last-leaf unmap detaches.
fn table_path(root: PhysAddr, address: u64, step: u32) -> [u64; 3] {
    if VirtAddr::new(address).is_none() {
        fail(step);
    }
    let (path, error) = paging::collect_table_path::<X86_64Encoding>(root, address);
    if error.is_some() || path.len() != 3 {
        fail(step.saturating_add(1));
    }
    let mut frames = [0u64; 3];
    for (slot, child) in frames.iter_mut().zip(path.iter()) {
        *slot = child.0;
    }
    frames
}

fn reset_case() {
    CASE_START.store(false, Ordering::Release);
    CONTROLLER_READY.store(false, Ordering::Release);
    CONTROLLER_DONE.store(false, Ordering::Release);
    READER_DONE.store(false, Ordering::Release);
    READER_STATUS.store(i32::MIN, Ordering::Release);
    FROZEN_FREE.store(0, Ordering::Release);
    for slot in &DETACHED_FRAMES {
        slot.store(0, Ordering::Release);
    }
}

fn wait_until(step: u32, mut condition: impl FnMut() -> bool) {
    let start = time::now_ns();
    while !condition() {
        if time::now_ns().saturating_sub(start) > WAIT_NS {
            fail(step);
        }
        sleep::sleep_ns(1_000_000);
    }
}

fn fail_if_negative_status(step: u32) {
    if table_reader::pause_timed_out() {
        fail(step);
    }
}

fn controller_entry() {
    CONTROLLER_READY.store(true, Ordering::Release);
    let start = time::now_ns();
    while !CASE_START.load(Ordering::Acquire) {
        if time::now_ns().saturating_sub(start) > WAIT_NS {
            fail(110);
        }
        core::hint::spin_loop();
    }
    loop {
        let (_, waited, done) = table_reader::trace_snapshot();
        if waited != 0 {
            let frozen = FROZEN_FREE.load(Ordering::Acquire);
            // `UnmapDeferred::finish` releases the one private data frame before it enters the
            // page-table release path; the three detached table frames are still retained by
            // the reader quiescence gate at this point.
            if frame::stats().free_bytes != frozen.saturating_add(PAGE) {
                fail(120);
            }
            // Probe the allocator while the reader is still suspended. None of the detached
            // table frames may be handed out; the hardware-completed data-frame release is not
            // gated by the software reader and may already be reusable.
            let mut probes = [frame::PhysAddr(0); 8];
            let mut count = 0usize;
            while count < probes.len() {
                let Some(probe) = frame::alloc_zeroed_frame() else {
                    break;
                };
                if let Some(slot) = probes.get_mut(count) {
                    *slot = probe;
                }
                count = count.saturating_add(1);
                if DETACHED_FRAMES
                    .iter()
                    .any(|slot| slot.load(Ordering::Acquire) == probe.0)
                {
                    fail(121);
                }
            }
            for probe in probes.iter().take(count) {
                let _ = frame::free_frame(*probe);
            }
            table_reader::release_reader_pause();
            CONTROLLER_DONE.store(true, Ordering::Release);
            sched::exit_thread(0);
        }
        if done != 0 {
            // Quiescence completed without waiting for the registered reader. This is the
            // negative-control failure: the detached frames were released while the software
            // walk was still suspended.
            fail(122);
        }
        if time::now_ns().saturating_sub(start) > WAIT_NS {
            fail(123);
        }
        core::hint::spin_loop();
    }
}

fn translate_mapping(
    root: u64,
    address: u64,
) -> Result<Option<(PhysAddr, raven_rmm::PageFlags)>, ()> {
    let virt = VirtAddr::new(address).ok_or(())?;
    paging::with_root_mapper(PhysAddr(root), |mapper| {
        mapper.translate(virt).map(|(phys, flags, _)| (phys, flags))
    })
    .map_err(|_| ())
}

fn publication_releaser_entry() {
    // Isolate this receiving CPU from timer ticks and work stealing before readiness through
    // pause release. Otherwise a timer-driven `try_steal` could acquire CPU 0's scheduler mutex
    // and accidentally relay the mapping writes into this CPU.
    let flags = crate::sync::disable_interrupts();
    PUBLISH_RELEASER_READY.store(true, Ordering::Relaxed);
    while !PUBLISH_GO.load(Ordering::Relaxed) {
        core::hint::spin_loop();
    }
    table_reader::release_reader_pause();
    crate::sync::restore_interrupts(flags);
    sched::exit_thread(0);
}

fn reader_entry() {
    let mode = READER_MODE.load(Ordering::Acquire) as u8;
    let address = CASE_ADDRESS.load(Ordering::Acquire);
    let mut restore_flags = None;
    let status = match mode {
        MODE_ORDINARY_IPI | MODE_ORDINARY_NMI | MODE_FAULT_READ => {
            let disable = mode == MODE_ORDINARY_NMI;
            let flags = if disable {
                Some(crate::sync::disable_interrupts())
            } else {
                None
            };
            let mut byte = [0u8; 1];
            let result = UserSlice::new(address, 1)
                .and_then(|slice| crate::usercopy::copy_from_user(&mut byte, slice));
            if let Some(flags) = flags {
                crate::sync::restore_interrupts(flags);
            }
            match result {
                Ok(()) => 0,
                Err(error) => i32::from(error.0),
            }
        }
        MODE_ROBUST_NMI => {
            let process = kernel_process();
            robust::walk_process(&process);
            0
        }
        MODE_PREPARED_OK | MODE_PREPARED_ERR => {
            let mut byte = [0u8; 1];
            let result = UserSlice::new(address, 1)
                .and_then(|slice| crate::usercopy::copy_from_user_prepared(&mut byte, slice));
            match result {
                Ok(()) => 0,
                Err(error) => i32::from(error.0),
            }
        }
        MODE_NEW_CHILD_WALK => {
            // Isolate this receiving CPU from timer ticks and work stealing before the guard
            // and pause through the final translation assertions. The isolated interval has no
            // scheduler-mutex acquisition that could relay CPU 0's mapping writes into it.
            let flags = crate::sync::disable_interrupts();
            restore_flags = Some(flags);
            let root = crate::sched::context::read_cr3();
            // Hold one outer reader section across both production walker calls and the
            // explicit state checks so this is one already-active reader observation.
            let _outer = table_reader::TableReaderGuard::enter();
            let mapped_address = address.saturating_sub(PAGE);
            let sibling_walk = uspace::user_range_user_accessible(root, address, PAGE);
            let mapped_walk = uspace::user_range_user_accessible(root, mapped_address, PAGE);
            let sibling_state = translate_mapping(root, address);
            let mapped_state = translate_mapping(root, mapped_address);
            let mapped_user_present = matches!(
                mapped_state,
                Ok(Some((_, flags))) if flags.is_present() && flags.is_user()
            );
            if !sibling_walk {
                1
            } else if !mapped_walk {
                2
            } else if !matches!(sibling_state, Ok(None)) {
                3
            } else if !mapped_user_present {
                4
            } else {
                0
            }
        }
        _ => 99,
    };
    READER_STATUS.store(status, Ordering::Release);
    READER_DONE.store(true, Ordering::Release);
    if let Some(flags) = restore_flags {
        crate::sync::restore_interrupts(flags);
    }
    sched::exit_thread(0);
}

fn run_race_case(phase: u64, mode: u8, drop_nmi: bool, expected_status: i32, step: u32) {
    run_race_case_with_setup(phase, mode, drop_nmi, expected_status, step, false);
}

fn validate_a08_event_order(
    root: u64,
    incarnation: crate::memory::root_lifecycle::RootIncarnation,
    tables: [u64; 3],
    step: u32,
) {
    let Some(subject) = tables.first().copied().map(PhysAddr) else {
        fail(step);
    };
    let frame_number = subject.0 / PAGE;
    frame::set_percpu_enabled(false);
    let reused = frame::alloc_contiguous_range(1, 1, frame_number, frame_number.saturating_add(1));
    frame::set_percpu_enabled(true);
    if reused.map(|physical| physical.0) != Some(subject.0) {
        fail(step);
    }
    let mut events = Vec::new();
    let lost = frame::take_retirement_events(&mut events);
    let operation = events
        .iter()
        .find(|event| {
            event.kind == frame::RetirementEventKind::AllocatorRelease && event.frame == subject.0
        })
        .map(|event| event.operation)
        .unwrap_or(0);
    if operation == 0 || lost != 0 {
        fail(step.saturating_add(1));
    }
    if let Err(error) = frame::validate_retirement_operation(&events, operation, subject.0) {
        kprintln!("km01-a01: event-order error={error} operation={operation}");
        fail(step.saturating_add(2));
    }
    if events.iter().any(|event| {
        event.operation == operation
            && (event.root != root || event.incarnation != incarnation.raw())
    }) {
        fail(step.saturating_add(3));
    }
    if frame::free_frame(reused.unwrap_or(frame::PhysAddr(subject.0))).is_err() {
        fail(step.saturating_add(4));
    }
}

fn run_race_case_with_setup(
    phase: u64,
    mode: u8,
    drop_nmi: bool,
    expected_status: i32,
    step: u32,
    robust_setup: bool,
) {
    let address = USER_BASE.saturating_add(phase.saturating_mul(PHASE_STRIDE));
    map_page(address, (prot::READ | prot::WRITE) as u8, step);
    if robust_setup {
        let mut head = [0u8; 16];
        if let Some(range) = head.get_mut(..8) {
            range.copy_from_slice(&address.to_le_bytes());
        }
        if let Some(range) = head.get_mut(8..16) {
            range.copy_from_slice(&0i64.to_le_bytes());
        }
        write_user(address, &head, step.saturating_add(1));
        if robust::set(address, ROBUST_HEAD_SIZE).is_err() {
            fail(step.saturating_add(2));
        }
    }
    let (root, root_incarnation) = space_binding(step.saturating_add(1));
    let tables = table_path(PhysAddr(root), address, step.saturating_add(2));

    reset_case();
    READER_MODE.store(u32::from(mode), Ordering::Release);
    CASE_ADDRESS.store(address, Ordering::Release);
    for (slot, value) in DETACHED_FRAMES.iter().zip(tables.iter()) {
        slot.store(*value, Ordering::Release);
    }
    table_reader::arm_reader_pause(PhysAddr(tables[0]));

    let controller = match sched::spawn_kernel_on(2, "km01-a01-ctl", controller_entry) {
        Ok(thread) => thread,
        Err(_) => fail(step.saturating_add(4)),
    };
    wait_until(step.saturating_add(5), || {
        CONTROLLER_READY.load(Ordering::Acquire)
    });

    let reader = match super::selftest_roots::spawn_on_root(
        1,
        "km01-a01-reader",
        reader_entry,
        root,
        root_incarnation,
    ) {
        Ok(thread) => thread,
        Err(_) => fail(step.saturating_add(6)),
    };
    wait_until(step.saturating_add(7), table_reader::pause_entered);
    fail_if_negative_status(step.saturating_add(8));

    FROZEN_FREE.store(frame::stats().free_bytes, Ordering::Release);
    table_reader::trace_arm();
    let flush_before = crate::sched::smp::shootdown::flush_count(1);
    if drop_nmi {
        crate::sched::smp::shootdown::arm_nmi_drop(1);
    }
    if phase == 0 && mode == MODE_ORDINARY_IPI {
        frame::arm_retirement_trace();
    }
    CASE_START.store(true, Ordering::Release);

    let deferred = unmap_page(address, step.saturating_add(9));
    let completed = deferred.finish();
    let flush_after = crate::sched::smp::shootdown::flush_count(1);
    wait_until(step.saturating_add(10), || {
        CONTROLLER_DONE.load(Ordering::Acquire)
    });
    wait_until(step.saturating_add(11), || {
        READER_DONE.load(Ordering::Acquire)
    });
    wait_until(step.saturating_add(12), || {
        reader.state() == ThreadState::Dead && controller.state() == ThreadState::Dead
    });
    let (_, waited, done) = table_reader::trace_snapshot();
    table_reader::trace_disarm();
    table_reader::disarm_reader_pause();

    if !completed
        || waited == 0
        || done == 0
        || table_reader::pause_timed_out()
        || flush_after <= flush_before
    {
        fail(step.saturating_add(13));
    }
    if READER_STATUS.load(Ordering::Acquire) != expected_status {
        fail(step.saturating_add(14));
    }
    let released = frame::stats().free_bytes;
    if released < FROZEN_FREE.load(Ordering::Acquire).saturating_add(4 * PAGE) {
        fail(step.saturating_add(15));
    }
    if phase == 0 && mode == MODE_ORDINARY_IPI {
        validate_a08_event_order(root, root_incarnation, tables, step.saturating_add(16));
    }
    drop(reader);
    drop(controller);
}

fn run_reader_only(address: u64, mode: u8, expected_status: i32, step: u32) {
    let (root, root_incarnation) = space_binding(step);
    reset_case();
    READER_MODE.store(u32::from(mode), Ordering::Release);
    CASE_ADDRESS.store(address, Ordering::Release);
    let reader = match super::selftest_roots::spawn_on_root(
        1,
        "km01-a01-copy",
        reader_entry,
        root,
        root_incarnation,
    ) {
        Ok(thread) => thread,
        Err(_) => fail(step.saturating_add(1)),
    };
    wait_until(step.saturating_add(2), || {
        READER_DONE.load(Ordering::Acquire)
    });
    wait_until(step.saturating_add(3), || {
        reader.state() == ThreadState::Dead
    });
    if READER_STATUS.load(Ordering::Acquire) != expected_status {
        fail(step.saturating_add(4));
    }
    drop(reader);
}

fn run_robust_race(phase: u64, step: u32) {
    run_race_case_with_setup(phase, MODE_ROBUST_NMI, false, 0, step, true);
}

fn run_new_child_publication(phase: u64, step: u32) {
    let region = USER_BASE.saturating_add(phase.saturating_mul(PHASE_STRIDE));
    let anchor = region;
    let mapped = region.saturating_add(0x20_0000);
    let sibling = mapped.saturating_add(PAGE);
    map_page(anchor, (prot::READ | prot::WRITE) as u8, step);
    let (root, root_incarnation) = space_binding(step.saturating_add(1));
    let tables = table_path(PhysAddr(root), anchor, step.saturating_add(2));

    reset_case();
    PUBLISH_RELEASER_READY.store(false, Ordering::Relaxed);
    PUBLISH_GO.store(false, Ordering::Relaxed);
    READER_MODE.store(u32::from(MODE_NEW_CHILD_WALK), Ordering::Release);
    CASE_ADDRESS.store(sibling, Ordering::Release);
    // The existing level-1 (PD) table is shared by the anchor and the target 2 MiB region;
    // the target's leaf-table link in that table is absent. Pause the production walker before
    // it reads that parent slot, then create and release-publish only the new leaf table.
    table_reader::arm_reader_pause(PhysAddr(tables[1]));
    let reader = match super::selftest_roots::spawn_on_root(
        1,
        "km01-a01-pub",
        reader_entry,
        root,
        root_incarnation,
    ) {
        Ok(thread) => thread,
        Err(_) => fail(step.saturating_add(3)),
    };
    wait_until(step.saturating_add(4), table_reader::pause_entered);
    fail_if_negative_status(step.saturating_add(5));

    // The releaser is started before the mapping and observes PUBLISH_GO with Relaxed
    // ordering. Its later Release store on PAUSE_RELEASE therefore orders no mapping writes
    // into the reader's Acquire load; only the page-table link publication orders them.
    let releaser = match sched::spawn_kernel_on(2, "km01-a01-rel", publication_releaser_entry) {
        Ok(thread) => thread,
        Err(_) => fail(step.saturating_add(6)),
    };
    wait_until(step.saturating_add(7), || {
        PUBLISH_RELEASER_READY.load(Ordering::Relaxed)
    });

    map_page(
        mapped,
        (prot::READ | prot::WRITE) as u8,
        step.saturating_add(8),
    );
    // Compiler-only ordering keeps this Relaxed wake-up after the mapping calls; it does not
    // create an inter-thread synchronizes-with edge from the mapping to the releaser/reader.
    core::sync::atomic::compiler_fence(Ordering::SeqCst);
    PUBLISH_GO.store(true, Ordering::Relaxed);

    wait_until(step.saturating_add(9), || {
        READER_DONE.load(Ordering::Acquire)
    });
    wait_until(step.saturating_add(10), || {
        reader.state() == ThreadState::Dead && releaser.state() == ThreadState::Dead
    });
    let timed_out = table_reader::pause_timed_out();
    table_reader::disarm_reader_pause();
    if timed_out {
        fail(step.saturating_add(11));
    }
    let status = READER_STATUS.load(Ordering::Acquire);
    if status != 0 {
        fail(
            step.saturating_add(12)
                .saturating_add(u32::try_from(status).unwrap_or(90)),
        );
    }
    drop(reader);
    drop(releaser);
}

fn monitor() {
    if sched::smp::online_cpus() < 3 {
        fail(2);
    }
    let aspace = match AddressSpace::new() {
        Ok(aspace) => aspace,
        Err(_) => fail(3),
    };
    let space = match UserAddressSpace::try_new(aspace) {
        Ok(space) => space,
        Err(_) => fail(4),
    };
    let process = kernel_process();
    let previous = process.address_space.lock().replace(space);
    if previous.is_some() {
        fail(5);
    }

    // 1. Ordinary usercopy, interruptible reader: only the fixed IPI completes the shootdown.
    run_race_case(0, MODE_ORDINARY_IPI, true, i32::from(Errno::EFAULT.0), 20);
    kprintln!("km01-a01: ordinary-usercopy ipi ok");
    kprintln!("km01-a01: retirement-event-order ok");

    // 2. Ordinary usercopy, non-interruptible reader: the NMI fallback completes the shootdown.
    run_race_case(1, MODE_ORDINARY_NMI, false, i32::from(Errno::EFAULT.0), 40);
    kprintln!("km01-a01: ordinary-usercopy nmi ok");

    // 3. Robust-futex temporary-root walk: copy_from_user runs under a critical section (IF=0)
    //    and still registers as a software reader.
    run_robust_race(2, 60);
    kprintln!("km01-a01: robust-futex read ok");

    // 4. Prepared usercopy success and EFAULT path, with the active root matching the test space.
    let prepared_base = USER_BASE.saturating_add(3 * PHASE_STRIDE);
    map_page(prepared_base, (prot::READ | prot::WRITE) as u8, 80);
    run_reader_only(prepared_base, MODE_PREPARED_OK, 0, 84);
    let unmapped = USER_BASE.saturating_add(4 * PHASE_STRIDE);
    run_reader_only(unmapped, MODE_PREPARED_ERR, i32::from(Errno::EFAULT.0), 88);
    kprintln!("km01-a01: prepared-usercopy ok");

    // 5. A faulting usercopy read reaches the fixup handler after the reader guard exits.
    run_reader_only(
        USER_BASE.saturating_add(5 * PHASE_STRIDE),
        MODE_FAULT_READ,
        i32::from(Errno::EFAULT.0),
        92,
    );
    kprintln!("km01-a01: fault-handling ok");

    // 6. An already-active software reader traverses a child table that did not exist when it
    //    entered the guard. The writer initializes and release-publishes the new subtree; the
    //    reader acquires the new link and reads an untouched sibling slot that must still be
    //    zero (absent), as well as the published mapped slot.
    run_new_child_publication(6, 100);
    kprintln!("km01-a01: new-child-publication ok");

    let taken = process.address_space.lock().take();
    drop(taken);
    kprintln!("km01-a01: ok");
    boot::exit_qemu(0x10);
}

/// Run the KM01-A01 software reader lifetime self-test; exits QEMU on success or failure.
pub fn run() -> ! {
    if sched::spawn_kernel_on(0, "km01-a01-monitor", monitor).is_err() {
        fail(6);
    }
    sched::start()
}
