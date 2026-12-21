// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Fixture-only process staging and shared release barrier.

#![no_std]

use core::sync::atomic::AtomicU32;
use raven_abi::{
    errno::Errno,
    types::{Handle, map, prot},
};
use raven_trace_demo::{STACK_BASE, STACK_SCRATCH, STACK_SIZE, map_memory, memobj_create};

/// Shared fixture barriers, never interpreted by production code.
pub const GATE_VA: usize = 0x6000_0000;

/// Whether this initfs enables the managed forward-fill lifecycle case.
pub fn forward_mode() -> bool {
    raven_rt::map_initfs()
        .ok()
        .and_then(|image| raven_initfs::Initfs::parse(image).ok())
        .is_some_and(|image| image.get("/pager-forward-mode").is_some())
}

/// Map the initialized shared barrier object transferred as the first dynamic handle.
pub fn map_gate(handle: Handle) -> Result<&'static [AtomicU32; 4], Errno> {
    let address = map_memory(
        Handle::SELF_PROC,
        handle,
        0,
        GATE_VA,
        4096,
        map::pack(prot::READ | prot::WRITE, map::FIXED | map::SHARED),
    )?;
    if address != GATE_VA {
        return Err(Errno::EINVAL);
    }
    // SAFETY: the retained shared mapping is page aligned, read/write, and at least 16 bytes.
    // All participants exclusively access these zero-initialized words through AtomicU32.
    Ok(unsafe { &*(address as *const [AtomicU32; 4]) })
}

/// Replace the staged child stack with an initialized argv/auxv on a shared object.
pub fn command_stack(child: Handle, args: &[&str]) -> Result<usize, Errno> {
    raven_trace_demo::unmap(child, STACK_BASE, STACK_SIZE)?;
    let object = memobj_create(STACK_SIZE)?;
    let scratch = map_memory(
        Handle::SELF_PROC,
        object,
        0,
        STACK_SCRATCH,
        STACK_SIZE,
        map::pack(prot::READ | prot::WRITE, map::FIXED | map::SHARED),
    )?;
    map_memory(
        child,
        object,
        0,
        STACK_BASE,
        STACK_SIZE,
        map::pack(prot::READ | prot::WRITE, map::FIXED | map::SHARED),
    )?;
    let stack_offset = STACK_SIZE - 4096;
    let mut strings = stack_offset + 1024;
    let mut pointers = alloc::vec::Vec::new();
    for arg in args {
        let next = strings.checked_add(arg.len() + 1).ok_or(Errno::E2BIG)?;
        if next > STACK_SIZE {
            return Err(Errno::E2BIG);
        }
        // SAFETY: the checked destination is inside the scratch mapping. No child is running yet.
        unsafe {
            core::ptr::copy_nonoverlapping(arg.as_ptr(), (scratch + strings) as *mut u8, arg.len());
            ((scratch + next - 1) as *mut u8).write(0);
        }
        pointers.push(STACK_BASE + strings);
        strings = next;
    }
    let words = core::iter::once(args.len())
        .chain(pointers)
        .chain([0, 0, 6, 4096, 0, 0]);
    for (index, word) in words.enumerate() {
        if index >= 128 {
            return Err(Errno::E2BIG);
        }
        // SAFETY: checked word index is inside the first page; strings start on the second.
        unsafe { ((scratch + stack_offset + index * 8) as *mut u64).write(word as u64) };
    }
    raven_trace_demo::unmap(Handle::SELF_PROC, scratch, STACK_SIZE)?;
    raven_trace_demo::handle_close(object);
    Ok(STACK_BASE + stack_offset)
}

/// Start a C-runtime entry with its initial stack in the entry argument register.
pub fn start(staged: &raven_trace_demo::Staged) -> Result<Handle, Errno> {
    let thread =
        raven_trace_demo::thread_create(staged.process, staged.entry, staged.stack, staged.stack)?;
    raven_trace_demo::handle_close(thread);
    Ok(staged.process)
}

extern crate alloc;
