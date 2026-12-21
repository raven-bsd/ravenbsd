// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Same-pid image replacement (`PROC_EXEC`).
//!
//! The new image is parsed and mapped into a fresh address space before the caller's live space
//! is touched. On success the process keeps its pid, ids, credentials, file-creation mask,
//! namespace and handle table; the old address space is freed, the current thread's cached root
//! is updated, and the syscall-return path installs the new entry/stack. Any failure drops the
//! temporary space and returns the error with the old image and registers intact.
//!
//! The loader uses the kernel's `raven-elf` planner and the C8 stack builder used by `/init`.
//! Only the ELF header, program headers and `PT_INTERP` string are copied into kernel memory;
//! each `PT_LOAD` page is copied directly from the caller's still-live image, so the 4 MiB kernel
//! heap never holds the multi-MiB image.

use alloc::collections::VecDeque;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, Rights, prot};
use raven_elf::{Elf, LoadMode, StepKind};

use super::handle::{MemObject, Object};
use super::{
    AddressSpace, PendingSignal, Process, ProcessError, ProcessState, SIG_IGN, SigActs, StackAuxv,
    UserAddressSpace,
};
use crate::ipc::{SchemeFile, router};
use crate::sched::thread::Thread;

/// Largest exec image accepted from the caller.
///
/// The image stays in the caller's address space; the kernel copies only the ELF header,
/// program-header table and `PT_INTERP` string (bounded separately) and streams each `PT_LOAD`
/// segment into fresh frames. The bound covers the staged 8.3 MiB OpenSSH helpers with headroom;
/// it is an input limit, not a kernel-heap allocation.
pub const MAX_EXEC_IMAGE: usize = 16 * 1024 * 1024;

/// `ET_EXEC`: a fixed-address executable.
const ET_EXEC: u16 = 2;
/// `ET_DYN`: a position-independent executable or shared object.
const ET_DYN: u16 = 3;
/// Largest `PT_INTERP` image read from the initfs for one exec.
const MAX_INTERP_IMAGE: usize = 2 * 1024 * 1024;

/// The user context a successful exec installs on syscall return.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecContext {
    /// New user entry point.
    pub entry: u64,
    /// New user stack pointer (the C8 block).
    pub stack: u64,
}

struct ExecCommit<'a>(&'a Process);

impl Drop for ExecCommit<'_> {
    fn drop(&mut self) {
        self.0.exec_committing.store(false, Ordering::Release);
    }
}

fn begin_commit<'a>(
    process: &'a Process,
    current: &Arc<Thread>,
) -> Result<(ExecCommit<'a>, Vec<Arc<Thread>>), Errno> {
    let state = process.state.lock();
    if *state != ProcessState::Running || process.address_space.lock().is_none() {
        return Err(Errno::ESRCH);
    }
    if process.exec_committing.load(Ordering::Acquire) {
        return Err(Errno::EBUSY);
    }
    let threads = process.threads_live.lock();
    let mut siblings = Vec::new();
    siblings
        .try_reserve_exact(threads.len())
        .map_err(|_| Errno::ENOMEM)?;
    siblings.extend(
        threads
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|thread| !thread.idle && !Arc::ptr_eq(current, thread)),
    );
    // THREAD_CREATE holds the same state guard until the new thread is admitted.
    process.exec_committing.store(true, Ordering::Release);
    Ok((ExecCommit(process), siblings))
}

/// Replace `caller`'s image from the still-live user range.
///
/// `header` contains the ELF header, the complete program-header table and any `PT_INTERP`
/// string; `image_base`/`image_len` name the caller's full image. Segments are copied directly
/// from that range. `argv`/`envp` are already copied into kernel storage; `path` is the
/// `AT_EXECFN` spelling. `close` is the caller's CLOEXEC handle list; pipe ends created with
/// `O_CLOEXEC` are added automatically.
// `PROC_EXEC` supplies eight distinct inputs (caller, header, image range, path, argv, envp and
// the close list) and has one caller in `kernel/src/syscall/exec.rs`. Grouping them into a context
// would change that cross-module API, which is outside K418's Owns; the ticket permits this
// narrowly scoped exception. No other lint is suppressed.
#[allow(clippy::too_many_arguments)]
pub fn replace_image_from_user(
    caller: &Arc<Process>,
    header: &[u8],
    image_base: u64,
    image_len: u64,
    path: &[u8],
    argv: &[Vec<u8>],
    envp: &[Vec<u8>],
    close: &[Handle],
    cwd: &[u8],
) -> Result<(), Errno> {
    if header.is_empty() || image_len == 0 || image_len > MAX_EXEC_IMAGE as u64 {
        return Err(Errno::EFBIG);
    }
    if *caller.state.lock() != ProcessState::Running {
        return Err(Errno::ESRCH);
    }
    let thread = crate::sched::current_thread().ok_or(Errno::ESRCH)?;

    let kind = elf_type(header).ok_or(Errno::ENOEXEC)?;
    let range = if kind == ET_DYN {
        0..super::USER_END
    } else {
        super::USER_MIN..super::USER_END
    };
    let elf = Elf::parse_with_len(header, image_len, super::TARGET_MACHINE, range)
        .map_err(|_| Errno::ENOEXEC)?;
    let main_bias = match kind {
        ET_EXEC => 0,
        ET_DYN => crate::memory::aslr::pie_bias(),
        _ => return Err(Errno::ENOEXEC),
    };
    let main_entry = elf.entry().checked_add(main_bias).ok_or(Errno::ENOEXEC)?;
    let (interpreter, interpreter_data) = match elf.interp() {
        Some(path) => {
            if !path.starts_with('/') {
                return Err(Errno::ENOEXEC);
            }
            let entry = crate::initfs::lookup(path).ok_or(Errno::ENOENT)?;
            if entry.data.len() > MAX_INTERP_IMAGE {
                return Err(Errno::EFBIG);
            }
            if elf_type(entry.data) != Some(ET_DYN) {
                return Err(Errno::ENOEXEC);
            }
            let parsed = Elf::parse(entry.data, super::TARGET_MACHINE, 0..super::USER_END)
                .map_err(|_| Errno::ENOEXEC)?;
            if parsed.interp().is_some() {
                return Err(Errno::ENOEXEC);
            }
            (Some(parsed), Some(entry.data))
        }
        None => (None, None),
    };
    let interpreter_bias = if interpreter.is_some() {
        crate::memory::aslr::interp_bias()
    } else {
        0
    };
    let initial_entry = match &interpreter {
        Some(interp) => interp
            .entry()
            .checked_add(interpreter_bias)
            .ok_or(Errno::ENOEXEC)?,
        None => main_entry,
    };
    let phdr = elf
        .phdr_vaddr()
        .and_then(|value| value.checked_add(main_bias));
    if interpreter.is_some() && phdr.is_none() {
        return Err(Errno::ENOEXEC);
    }
    let aux = super::StackAuxv {
        phdr: phdr.unwrap_or(0),
        base: interpreter_bias,
        entry: main_entry,
        phnum: elf.phnum() as u64,
        // The bootstrap initfs carries the dynamic libc next to the loader. Publishing its
        // archive offset lets the loader map it zero-copy instead of asking the post-pivot file
        // server for a path the UFS root may not have.
        libc: match &interpreter {
            Some(_) => crate::initfs::lookup("/lib/libc.so.1")
                .map(|entry| entry.data_offset)
                .unwrap_or(0),
            None => 0,
        },
    };
    let ids = *caller.ids.lock();
    let address_space = AddressSpace::new().map_err(|_| Errno::ENOMEM)?;
    let mut new_space = UserAddressSpace::new(address_space);
    if let (Some(interp), Some(data)) = (&interpreter, interpreter_data) {
        super::load_segments(&mut new_space, interp, data, interpreter_bias)
            .map_err(process_errno)?;
    }
    // The legacy request supplies caller-owned memory and preserves credentials.
    // The kernel uses the already-owned, validated header for every mapping
    // decision; copying payload bytes never consults a mutable user header.
    let image_end =
        super::load_segments_from_user(&mut new_space, &elf, image_base, image_len, main_bias)
            .map_err(process_errno)?;
    let argv_refs: Vec<&[u8]> = argv.iter().map(Vec::as_slice).collect();
    let envp_refs: Vec<&[u8]> = envp.iter().map(Vec::as_slice).collect();
    let stack = super::build_stack(&mut new_space, path, &argv_refs, &envp_refs, cwd, &ids, aux)
        .map_err(process_errno)?;

    commit_prepared_image(
        caller,
        &thread,
        new_space,
        image_end,
        initial_entry,
        stack,
        path,
        argv,
        close,
    )
}

/// Prepare and install an image from one held open file.
///
/// A provider text grant is acquired before metadata is read so writers are excluded while the
/// image identity and plan are validated. The main load is mapped as managed private file
/// ranges through the E03 planner; no image bytes are copied into kernel heap or an anonymous
/// text mapping. Every fallible preparation step precedes the destructive commit.
#[allow(clippy::too_many_arguments)]
pub fn replace_image_from_file(
    caller: &Arc<Process>,
    file: Arc<SchemeFile>,
    path: &[u8],
    argv: &[Vec<u8>],
    envp: &[Vec<u8>],
    close: &[Handle],
    cwd: &[u8],
) -> Result<(), Errno> {
    if *caller.state.lock() != ProcessState::Running {
        return Err(Errno::ESRCH);
    }
    let thread = crate::sched::current_thread().ok_or(Errno::ESRCH)?;

    // E02 authority first: acquire a private text hold before FSTAT and metadata reads.
    let (text_hold, text_rights) = router::map_file_kernel(
        caller,
        &file,
        0,
        super::PAGE,
        u32::try_from(prot::READ | prot::EXEC).map_err(|_| Errno::EINVAL)?,
    )?;
    validate_file_grant(
        &text_hold,
        text_rights,
        0,
        super::PAGE,
        (prot::READ | prot::EXEC) as u8,
    )?;
    let _text_hold = text_hold;

    let stat = router::fstat_kernel(caller, &file)?;
    let size = stat_u64(&stat, 8)?;
    let mode = stat_u32(&stat, 48)?;
    const S_IFMT: u32 = 0o170000;
    const S_IFREG: u32 = 0o100000;
    if mode & S_IFMT != S_IFREG {
        return Err(Errno::EACCES);
    }
    if size == 0 {
        return Err(Errno::ENOEXEC);
    }

    let metadata = read_file_metadata(caller, &file, size)?;
    let kind = elf_type(&metadata).ok_or(Errno::ENOEXEC)?;
    let parse_range = if kind == ET_DYN {
        0..super::USER_END
    } else {
        super::USER_MIN..super::USER_END
    };
    let elf = Elf::parse_with_len(&metadata, size, super::TARGET_MACHINE, parse_range)
        .map_err(|_| Errno::ENOEXEC)?;
    let main_bias = match kind {
        ET_EXEC => 0,
        ET_DYN => crate::memory::aslr::pie_bias(),
        _ => return Err(Errno::ENOEXEC),
    };
    let main_entry = elf.entry().checked_add(main_bias).ok_or(Errno::ENOEXEC)?;
    let (interpreter, interpreter_entry) = match elf.interp() {
        Some(interp_path) => {
            if !interp_path.starts_with('/') {
                return Err(Errno::ENOEXEC);
            }
            let entry = crate::initfs::lookup(interp_path).ok_or(Errno::ENOENT)?;
            if entry.data.len() > MAX_INTERP_IMAGE {
                return Err(Errno::EFBIG);
            }
            if elf_type(entry.data) != Some(ET_DYN) {
                return Err(Errno::ENOEXEC);
            }
            let parsed = Elf::parse(entry.data, super::TARGET_MACHINE, 0..super::USER_END)
                .map_err(|_| Errno::ENOEXEC)?;
            if parsed.interp().is_some() {
                return Err(Errno::ENOEXEC);
            }
            (Some(parsed), Some(entry))
        }
        None => (None, None),
    };
    let interpreter_bias = if interpreter.is_some() {
        crate::memory::aslr::interp_bias()
    } else {
        0
    };
    let initial_entry = match &interpreter {
        Some(interp) => interp
            .entry()
            .checked_add(interpreter_bias)
            .ok_or(Errno::ENOEXEC)?,
        None => main_entry,
    };
    let phdr = elf
        .phdr_vaddr()
        .and_then(|value| value.checked_add(main_bias));
    if interpreter.is_some() && phdr.is_none() {
        return Err(Errno::ENOEXEC);
    }
    let aux = StackAuxv {
        phdr: phdr.unwrap_or(0),
        base: interpreter_bias,
        entry: main_entry,
        phnum: elf.phnum() as u64,
        libc: match &interpreter {
            Some(_) => crate::initfs::lookup("/lib/libc.so.1")
                .map(|entry| entry.data_offset)
                .unwrap_or(0),
            None => 0,
        },
    };
    let ids = *caller.ids.lock();
    let address_space = AddressSpace::new().map_err(|_| Errno::ENOMEM)?;
    let mut new_space = UserAddressSpace::new(address_space);
    if let (Some(interp), Some(entry)) = (&interpreter, interpreter_entry) {
        load_initfs_interpreter(&mut new_space, &entry, interp, interpreter_bias)?;
    }

    let mut image_end = 0u64;
    let plan = raven_elf::plan_load_in(
        &elf,
        super::PAGE,
        main_bias,
        LoadMode::Copy,
        super::USER_MIN..super::USER_END,
    )
    .map_err(|_| Errno::ENOEXEC)?;
    for step in plan.ranges() {
        image_end = image_end.max(step.vaddr.checked_add(step.len).ok_or(Errno::ENOEXEC)?);
        match step.kind {
            StepKind::File { offset } => {
                let end = offset.checked_add(step.len).ok_or(Errno::EFBIG)?;
                if end > MAX_EXEC_IMAGE as u64 {
                    return Err(Errno::EFBIG);
                }
                let (grant, rights) =
                    router::map_file_kernel(caller, &file, offset, step.len, u32::from(step.prot))?;
                let ceiling = validate_file_grant(&grant, rights, offset, step.len, step.prot)?;
                let object = Arc::clone(grant.backing.object());
                new_space.map_memobj(
                    step.vaddr,
                    step.len,
                    offset,
                    step.prot,
                    ceiling,
                    object,
                    false,
                    Some(grant),
                )?;
            }
            StepKind::CopyTail { offset, len } => {
                let end = offset.checked_add(len).ok_or(Errno::EFBIG)?;
                if end > MAX_EXEC_IMAGE as u64 || len == 0 || len >= super::PAGE {
                    return Err(if end > MAX_EXEC_IMAGE as u64 {
                        Errno::EFBIG
                    } else {
                        Errno::ENOEXEC
                    });
                }
                let bytes = router::pread_kernel(caller, &file, offset, len)?;
                if bytes.len() as u64 != len {
                    return Err(Errno::EIO);
                }
                let object = MemObject::from_bytes(&bytes)?;
                new_space.map_memobj(
                    step.vaddr, step.len, 0, step.prot, step.prot, object, false, None,
                )?;
            }
            StepKind::Zero => {
                new_space.map_anonymous(step.vaddr, step.len, step.prot)?;
            }
        }
    }
    let argv_refs: Vec<&[u8]> = argv.iter().map(Vec::as_slice).collect();
    let envp_refs: Vec<&[u8]> = envp.iter().map(Vec::as_slice).collect();
    let stack = super::build_stack(&mut new_space, path, &argv_refs, &envp_refs, cwd, &ids, aux)
        .map_err(process_errno)?;

    commit_prepared_image(
        caller,
        &thread,
        new_space,
        image_end,
        initial_entry,
        stack,
        path,
        argv,
        close,
    )
}

fn stat_u32(bytes: &[u8; 64], offset: usize) -> Result<u32, Errno> {
    let end = offset.checked_add(4).ok_or(Errno::ENOEXEC)?;
    let value = bytes.get(offset..end).ok_or(Errno::ENOEXEC)?;
    Ok(u32::from_le_bytes(
        value.try_into().map_err(|_| Errno::ENOEXEC)?,
    ))
}

fn stat_u64(bytes: &[u8; 64], offset: usize) -> Result<u64, Errno> {
    let end = offset.checked_add(8).ok_or(Errno::ENOEXEC)?;
    let value = bytes.get(offset..end).ok_or(Errno::ENOEXEC)?;
    Ok(u64::from_le_bytes(
        value.try_into().map_err(|_| Errno::ENOEXEC)?,
    ))
}

fn read_file_metadata(
    caller: &Arc<Process>,
    file: &Arc<SchemeFile>,
    size: u64,
) -> Result<Vec<u8>, Errno> {
    const LIMIT: usize = 64 * 1024;
    let first = usize::try_from(size.min(super::PAGE)).map_err(|_| Errno::ENOEXEC)?;
    let mut metadata = router::pread_kernel(caller, file, 0, first as u64)?;
    if metadata.len() != first {
        return Err(Errno::EIO);
    }
    loop {
        let required =
            raven_elf::metadata_len(&metadata, size, LIMIT).map_err(|_| Errno::ENOEXEC)?;
        if required <= metadata.len() {
            return Ok(metadata);
        }
        if required as u64 > size {
            return Err(Errno::ENOEXEC);
        }
        let want = required.saturating_sub(metadata.len());
        let offset = u64::try_from(metadata.len()).map_err(|_| Errno::EFBIG)?;
        let extra = router::pread_kernel(caller, file, offset, want as u64)?;
        if extra.len() != want {
            return Err(Errno::EIO);
        }
        metadata.try_reserve(want).map_err(|_| Errno::ENOMEM)?;
        metadata.extend_from_slice(&extra);
    }
}

fn validate_file_grant(
    grant: &crate::syscall::file_backing::FileMapGrant,
    rights: Rights,
    offset: u64,
    len: u64,
    protection: u8,
) -> Result<u8, Errno> {
    if !rights.contains(Rights::READ.union(Rights::MAP)) {
        return Err(Errno::EACCES);
    }
    let mut ceiling = u8::try_from(grant.max_prot).map_err(|_| Errno::EACCES)?;
    if !rights.contains(Rights::EXEC) {
        ceiling &= !(prot::EXEC as u8);
    }
    if !grant.admits(offset, len, false, protection) || (protection & !ceiling) != 0 {
        return Err(Errno::EACCES);
    }
    Ok(ceiling)
}

fn load_initfs_interpreter(
    space: &mut UserAddressSpace,
    entry: &raven_initfs::Entry<'_>,
    elf: &Elf<'_>,
    bias: u64,
) -> Result<(), Errno> {
    let plan = raven_elf::plan_load_in(
        elf,
        super::PAGE,
        bias,
        LoadMode::Copy,
        super::USER_MIN..super::USER_END,
    )
    .map_err(|_| Errno::ENOEXEC)?;
    for step in plan.ranges() {
        match step.kind {
            StepKind::File { offset } => {
                let file_offset = entry
                    .data_offset
                    .checked_add(offset)
                    .ok_or(Errno::ENOEXEC)?;
                space.map_initfs(step.vaddr, step.len, file_offset, step.prot, step.prot)?;
            }
            StepKind::CopyTail { offset, len } => {
                let start = usize::try_from(offset).map_err(|_| Errno::ENOEXEC)?;
                let length = usize::try_from(len).map_err(|_| Errno::ENOEXEC)?;
                let end = start.checked_add(length).ok_or(Errno::ENOEXEC)?;
                let bytes = entry.data.get(start..end).ok_or(Errno::ENOEXEC)?;
                let object = MemObject::from_bytes(bytes)?;
                space.map_memobj(
                    step.vaddr, step.len, 0, step.prot, step.prot, object, false, None,
                )?;
            }
            StepKind::Zero => space.map_anonymous(step.vaddr, step.len, step.prot)?,
        }
    }
    Ok(())
}

/// Commit one fully prepared replacement at the single fallible boundary.
///
/// Nothing after `begin_commit` may return an error while preserving recoverable preparation;
/// sibling retirement occurs only after every allocation, mapping and stack copy succeeded.
#[allow(clippy::too_many_arguments)]
fn commit_prepared_image(
    caller: &Arc<Process>,
    thread: &Arc<Thread>,
    new_space: UserAddressSpace,
    image_end: u64,
    initial_entry: u64,
    stack: u64,
    path: &[u8],
    argv: &[Vec<u8>],
    close: &[Handle],
) -> Result<(), Errno> {
    let new_root = new_space.root();
    let aliases = new_space.alias_snapshot();
    let command = super::command_from_argv(argv, path);
    #[cfg(feature = "boot-modules")]
    let metadata = {
        let argv: Vec<&[u8]> = argv.iter().map(Vec::as_slice).collect();
        Arc::new(crate::module::exec_metadata::ExecMetadata::new(path, &argv))
    };

    // FreeBSD post_execve upgrades to SINGLE_EXIT only after successful
    // preparation. No recoverable failure below this point may retire siblings.
    let (_commit, siblings) = begin_commit(caller, thread)?;
    crate::sched::quiesce_exec(caller, &siblings);
    drop(siblings);
    if caller.exiting.load(Ordering::Acquire) {
        return Err(Errno::ESRCH);
    }
    #[cfg(feature = "boot-modules")]
    crate::module::process_hooks::retire(caller);
    let lifecycle = crate::memory::uspace::backing_lifecycle();
    let state = caller.state.lock();
    // A concurrent process exit can still win; there is then no original
    // user image to resume. Keep a dead process's slot empty.
    if *state == ProcessState::Exited {
        return Err(Errno::ESRCH);
    }
    let mut old = {
        let mut slot = caller.address_space.lock();
        let old = slot.take().ok_or(Errno::ESRCH)?;
        crate::memory::uspace::forget_mem_aliases(caller.id);
        crate::memory::uspace::publish_mem_aliases(caller.id, aliases);
        *slot = Some(new_space);
        old
    };

    // The kernel stack and code are present in the new root's kernel half.
    let asid = u16::try_from(caller.id & 0xff).unwrap_or(0);
    // SAFETY: `new_root` is the live root just installed in `caller.address_space`; the caller is
    // running on the shared kernel half, so switching CR3/TTBR0 cannot fault this code path.
    unsafe {
        crate::memory::uspace::activate_user_root(new_root.0, asid);
    }
    // SAFETY: this is the current thread, pinned to CPU 0 by the scheduler, and no other thread
    // can observe its `cr3` until the next scheduling point. The store keeps the cached root in
    // step with the active CR3/TTBR0.
    unsafe {
        let raw = Arc::as_ptr(thread).cast_mut();
        (*raw).cr3 = new_root.0;
    }
    drop(state);
    old.free_user_frames();
    drop(old);
    drop(lifecycle);
    for &handle in close {
        let _ = crate::event::close_handle(caller, handle);
    }
    close_cloexec_pipes(caller);
    // C19/FreeBSD `execsigs`: a pending signal caught by the old image is dropped because its
    // disposition is about to become `SIG_DFL`; held, ignored and default signals stay queued
    // (FreeBSD `sig_drop_caught`). The blocked mask is preserved across exec (`td_sigmask`).
    {
        let mut sigacts = caller.sigacts.lock();
        retain_pending_signals(&sigacts, &mut caller.pending_signals.lock());
        retain_pending_signals(&sigacts, &mut thread.pending_signals.lock());
        sigacts.exec_reset();
        // FreeBSD `execsigs` clears the no-zombies state: an ignored SIGCHLD becomes default.
        if sigacts.get(crate::process::status::SIGCHLD).handler == SIG_IGN {
            sigacts.set(
                crate::process::status::SIGCHLD,
                crate::process::SigAction::default_action(),
            );
        }
    }
    thread.signal_entry.store(0, Ordering::Release);
    thread.signal_ctx_offset.store(0, Ordering::Release);
    thread.signal_ctx_abs.store(0, Ordering::Release);
    thread.signal_flags.store(0, Ordering::Release);
    thread.signal_active_ctx.store(0, Ordering::Release);
    thread.signal_depth.store(0, Ordering::Release);
    thread.resend.store(false, Ordering::Release);
    thread.kick_bits.store(0, Ordering::Release);
    thread.sig_alt_sp.store(0, Ordering::Release);
    thread.sig_alt_size.store(0, Ordering::Release);
    thread
        .sig_alt_flags
        .store(crate::process::SS_DISABLE, Ordering::Release);
    thread.sig_on_altstack.store(false, Ordering::Release);
    caller.exec_done.store(true, Ordering::Release);
    *caller.command.lock() = command;
    #[cfg(feature = "boot-modules")]
    {
        *caller.exec_metadata.lock() = metadata;
    }
    // The new image owns a fresh heap: the break restarts at the first page after the main
    // image, discarding the old image's heap (NetBSD `exec` rebuilds `vm_daddr`/`vm_dsize`).
    caller.reset_program_break(image_end);
    caller.pending_exec.lock().replace(ExecContext {
        entry: initial_entry,
        stack,
    });
    Ok(())
}

fn close_cloexec_pipes(process: &Arc<Process>) {
    let mut index = 0;
    loop {
        let next = process
            .handles
            .lock()
            .live_from(index)
            .find_map(|(handle, object, _, _)| {
                let cloexec = match object {
                    Object::Pipe(end) => end.is_cloexec(),
                    Object::Duplex(end) => end.is_cloexec(),
                    _ => false,
                };
                cloexec.then_some(handle)
            });
        let Some(handle) = next else {
            break;
        };
        index = (handle.index() as usize).saturating_add(1);
        let _ = crate::event::close_handle(process, handle);
    }
}

/// Read `e_type` from an ELF64 header.
fn elf_type(image: &[u8]) -> Option<u16> {
    image
        .get(16..18)
        .and_then(|bytes| <[u8; 2]>::try_from(bytes).ok())
        .map(u16::from_le_bytes)
}

/// Take the pending exec context for the current process, if any.
pub fn take_pending() -> Option<ExecContext> {
    super::current()?.pending_exec.lock().take()
}

/// Drop only the pending signals whose old disposition was caught.
///
/// FreeBSD `sig_drop_caught` removes a pending caught signal because `execsigs` is about to
/// reset that disposition to `SIG_DFL`; held, ignored and default signals remain queued.
fn retain_pending_signals(sigacts: &SigActs, pending: &mut VecDeque<PendingSignal>) {
    pending.retain(|signal| !sigacts.get(signal.signo).is_caught());
}

#[cfg(test)]
#[path = "exec_ut.rs"]
mod tests;

fn process_errno(error: ProcessError) -> Errno {
    match error {
        ProcessError::Elf(_) | ProcessError::Interpreter => Errno::ENOEXEC,
        ProcessError::OutOfFrames
        | ProcessError::Map(_)
        | ProcessError::Handle(_)
        | ProcessError::Sched(_) => Errno::ENOMEM,
        ProcessError::ArgTooLong => Errno::E2BIG,
        ProcessError::BadAddress => Errno::EINVAL,
        ProcessError::NoInit => Errno::ENOENT,
    }
}
