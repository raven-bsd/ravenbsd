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
//! Held files map full `PT_LOAD` pages through their managed backing. The legacy memory-image
//! request streams those pages directly from the caller. Neither route stages the main image
//! in the kernel heap.

use alloc::collections::VecDeque;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, Rights, prot};
use raven_elf::{Elf, LoadMode, StepKind};
use raven_kmem::Shared;
use raven_proto_fs::{S_IFMT, S_IFREG, Stat};

use super::handle::{MemObject, Object};
use super::{
    AddressSpace, PendingSignal, Process, ProcessError, ProcessState, SIG_IGN, SigActs, StackAuxv,
    UserAddressSpace,
};
use crate::ipc::{SchemeFile, router};
use crate::sched::thread::Thread;
use crate::syscall::file_backing::FileMapGrant;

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

pub(crate) mod resources;
pub(crate) mod spawn;
pub(crate) mod spawn_policy;
pub(crate) mod stack_audit;
mod transition;
pub use transition::ExecContext;
pub(crate) use transition::{ExitDecision, Transition};

/// Serializes final authorization with provider, mount, rights and metadata
/// changes. No provider I/O or sibling wait may run while this is held.
pub(crate) static EXEC_AUTHORITY: spin::Mutex<()> = spin::Mutex::new(());
/// Native references to discard and, for the explicit action ABI, public
/// descriptor closes. The legacy list treats every actual close as public.
#[derive(Default)]
pub(crate) struct ExecCloses {
    pub(crate) release: Vec<Handle>,
    pub(crate) public_aliases: Option<Vec<Handle>>,
}

impl ExecCloses {
    fn public(&self) -> &[Handle] {
        self.public_aliases.as_deref().unwrap_or(&self.release)
    }
}

fn string_views(strings: &[Vec<u8>]) -> Result<Vec<&[u8]>, Errno> {
    let mut views = Vec::new();
    views
        .try_reserve_exact(strings.len())
        .map_err(|_| Errno::ENOMEM)?;
    views.extend(strings.iter().map(Vec::as_slice));
    Ok(views)
}

// This guard keeps normal allocation independent of the current thread. The
// per-thread counter follows a committing caller across SMP switch-outs.
static AUDITS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// Deterministic preparation failures on the qtest boot only. Each site
/// returns through the ordinary error path, exercising all earlier owners.
fn failpoint(argv0: Option<&[u8]>, stage: u8) -> Result<(), Errno> {
    if argv0.and_then(|arg| arg.strip_prefix(b"e06-fail:")) == Some(&[stage][..])
        && super::cmdline_has("e06-audit")
    {
        return Err(Errno::ENOMEM);
    }
    Ok(())
}

/// Under the explicit test boot option, the fixture passes a tagged ordinal
/// in the unused second register. A probe that reaches the commit boundary
/// unwinds with EAGAIN. It must never retire the calling image.
pub(crate) struct PreparationProbe(Arc<Thread>);

impl PreparationProbe {
    pub(crate) fn arm(tag: u64) -> Option<Self> {
        let ordinal = (tag & 0xffff) as usize;
        if tag >> 16 != 0xe06a110c || ordinal == 0 || !super::cmdline_has("e06-audit") {
            return None;
        }
        let thread = crate::sched::current_thread()?;
        AUDITS.fetch_add(1, Ordering::AcqRel);
        thread.exec_refuse.store(ordinal, Ordering::Release);
        Some(Self(thread))
    }
}

impl Drop for PreparationProbe {
    fn drop(&mut self) {
        self.0.exec_refuse.store(0, Ordering::Release);
        AUDITS.fetch_sub(1, Ordering::AcqRel);
    }
}

#[inline]
pub(crate) fn refuse_allocation() -> bool {
    if AUDITS.load(Ordering::Relaxed) == 0 {
        return false;
    }
    crate::sched::with_current_thread_nosleep(|thread| {
        if thread.exec_allocs.load(Ordering::Relaxed) != 0 {
            thread.exec_allocs.fetch_add(1, Ordering::Relaxed);
        }
        // MAX marks a consumed fault: cleanup must not receive another one.
        match thread.exec_refuse.load(Ordering::Relaxed) {
            0 | usize::MAX => false,
            1 => {
                thread.exec_refuse.store(usize::MAX, Ordering::Relaxed);
                true
            }
            n => {
                thread
                    .exec_refuse
                    .store(n.saturating_sub(1), Ordering::Relaxed);
                false
            }
        }
    })
    .unwrap_or(false)
}

struct ExecAdmission<'a> {
    expected_ids: &'a super::ProcessIds,
    files: [Option<&'a FileAuthority>; 2],
    has_aliases: bool,
    close: &'a ExecCloses,
    has_lock_plan: bool,
    argv0: Option<&'a [u8]>,
}

fn begin_commit(
    process: &Process,
    current: &Arc<Thread>,
    admission: ExecAdmission<'_>,
) -> Result<Vec<Arc<Thread>>, Errno> {
    let ExecAdmission {
        expected_ids,
        files,
        has_aliases,
        close,
        has_lock_plan,
        argv0,
    } = admission;
    let state = process.state.lock();
    if *state != ProcessState::Running || process.address_space.lock().is_none() {
        return Err(Errno::ESRCH);
    }
    if process.pending_exec.lock().busy() {
        return Err(Errno::EBUSY);
    }
    if files[0].is_some() {
        let handles = process.handles.lock();
        for &handle in close.release.iter().chain(close.public()) {
            handles.get(handle, Rights::NONE)?;
        }
    }
    if !has_lock_plan && crate::syscall::record_lock::has_locks_for(process.id) {
        return Err(Errno::EAGAIN);
    }
    let threads = process.threads_live.lock();
    failpoint(argv0, b'M')?;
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
    let ids = process.ids.lock();
    if *ids != *expected_ids {
        return Err(Errno::EAGAIN);
    }
    // Reserve the index entry before retirement. Concurrent unmaps can empty it, but only
    // process exit removes the entry before publication.
    if has_aliases {
        failpoint(argv0, b'N')?;
        crate::memory::uspace::reserve_exec_aliases(process.id)?;
    }
    match current.exec_refuse.load(Ordering::Acquire) {
        0 => (),
        // A swallowed allocation failure must be distinguishable from
        // reaching the end of the sequence without refusing anything.
        usize::MAX => return Err(Errno::EPROTO),
        _ => return Err(Errno::EAGAIN),
    }
    let _authority = EXEC_AUTHORITY.lock();
    for file in files.into_iter().flatten() {
        file.validate_authority()?;
    }
    // THREAD_CREATE holds the state guard, and SETCRED_EX the ids guard, when
    // checking the gate. Publish it while both guards exclude admission.
    if super::cmdline_has("e06-audit") {
        AUDITS.fetch_add(1, Ordering::AcqRel);
        current.exec_allocs.store(1, Ordering::Release);
    }
    *process.pending_exec.lock() = Transition::Retiring(current.id);
    Ok(siblings)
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
pub(crate) fn replace_image_from_user(
    caller: &Arc<Process>,
    header: &[u8],
    image_base: u64,
    image_len: u64,
    path: &[u8],
    argv: &[Vec<u8>],
    envp: &[Vec<u8>],
    close: &ExecCloses,
    cwd: &[u8],
) -> Result<ExecContext, Errno> {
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
    let interpreter = elf.interp().map(trusted_interpreter).transpose()?;
    let interpreter_bias = if interpreter.is_some() {
        crate::memory::aslr::interp_bias()
    } else {
        0
    };
    let initial_entry = match &interpreter {
        Some((_, interp)) => interp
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
            Some(_) => crate::initfs::lookup("/usr/lib/libc.so.1")
                .map(|entry| entry.data_offset)
                .unwrap_or(0),
            None => 0,
        },
    };
    let ids = *caller.ids.lock();
    let address_space = AddressSpace::new().map_err(|_| Errno::ENOMEM)?;
    let mut new_space = UserAddressSpace::try_new(address_space)?;
    if let Some((entry, interp)) = &interpreter {
        super::load_segments(&mut new_space, interp, entry.data, interpreter_bias)
            .map_err(process_errno)?;
    }
    // The legacy request supplies caller-owned memory and preserves credentials.
    // The kernel uses the already-owned, validated header for every mapping
    // decision; copying payload bytes never consults a mutable user header.
    let image_end =
        super::load_segments_from_user(&mut new_space, &elf, image_base, image_len, main_bias)
            .map_err(process_errno)?;
    if resources::enabled() {
        resources::load(caller.id, "stage", &elf, image_len);
        crate::log::marker_line(format_args!(
            "e06-load: pid={} mode=stage image_bytes={image_len} staged={image_len} metadata={} file_tail_bytes=0 eager_rx={}",
            caller.id,
            header.len(),
            new_space.exec_resident_rx_bytes(),
        ));
    }
    let argv_refs = string_views(argv)?;
    let envp_refs = string_views(envp)?;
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
        &argv_refs,
        close,
        &ids,
        [None, None],
    )
}

/// Prepare and install an image from one held open file.
///
/// A provider text grant is acquired before metadata is read so writers are excluded while the
/// image identity and plan are validated. The main load is mapped as managed private file
/// ranges through the E03 planner. Bounded metadata and private partial pages
/// are copied. Complete text pages stay in the managed file backing.
#[allow(clippy::too_many_arguments)]
pub(crate) fn replace_image_from_file(
    caller: &Arc<Process>,
    file: ExecFile,
    script: Option<ExecScript>,
    path: &[u8],
    argv: &[Vec<u8>],
    envp: &[Vec<u8>],
    close: &ExecCloses,
    cwd: &[u8],
) -> Result<ExecContext, Errno> {
    if *caller.state.lock() != ProcessState::Running {
        return Err(Errno::ESRCH);
    }
    let thread = crate::sched::current_thread().ok_or(Errno::ESRCH)?;

    let argv0 = argv.first().map(Vec::as_slice);
    failpoint(argv0, b'A')?;
    let ids = *caller.ids.lock();
    let script_authority = script
        .as_ref()
        .map(|script| script.authorize(caller, &ids))
        .transpose()?;
    failpoint(argv0, b'B')?;
    let authority = FileAuthority::acquire(caller, &file, &ids)?;
    let size = authority.stat.size;

    failpoint(argv0, b'C')?;
    let metadata = read_file_metadata(caller, &authority.target, size)?;
    let (elf, main_bias) = parse_file(&metadata, size)?;
    let main_entry = elf.entry().checked_add(main_bias).ok_or(Errno::ENOEXEC)?;
    let interp_path = elf.interp();
    let phdr = elf
        .phdr_vaddr()
        .and_then(|value| value.checked_add(main_bias));
    if interp_path.is_some() && phdr.is_none() {
        return Err(Errno::ENOEXEC);
    }
    failpoint(argv0, b'D')?;
    let address_space = AddressSpace::new().map_err(|_| Errno::ENOMEM)?;
    failpoint(argv0, b'E')?;
    let mut new_space = UserAddressSpace::try_new(address_space)?;
    failpoint(argv0, b'F')?;
    let (initial_entry, interpreter_bias, libc) = match interp_path {
        Some(path) => load_initfs_interpreter(&mut new_space, path)?,
        None => (main_entry, 0, 0),
    };
    let aux = StackAuxv {
        phdr: phdr.unwrap_or(0),
        base: interpreter_bias,
        entry: main_entry,
        phnum: elf.phnum() as u64,
        libc,
    };
    failpoint(argv0, b'G')?;
    let (image_end, tail_bytes) =
        load_file_ranges(&mut new_space, caller, &authority, &elf, main_bias)?;
    if resources::enabled() {
        resources::load(caller.id, "file", &elf, size);
        crate::log::marker_line(format_args!(
            "e06-load: pid={} mode=file image_bytes={size} staged=0 metadata={} file_tail_bytes={tail_bytes} eager_rx={}",
            caller.id,
            metadata.len(),
            new_space.exec_resident_rx_bytes(),
        ));
    }
    if argv0.is_some_and(|arg| arg == b"e06-fail:M")
        && argv.get(1).is_some_and(|arg| arg == b"e06-tail-split")
        && super::cmdline_has("e06-audit")
    {
        let scratch = AddressSpace::new().map_err(|_| Errno::ENOMEM)?;
        UserAddressSpace::try_new(scratch)?.audit_exec_tail_split(&authority.grant)?;
        crate::log::marker_line(format_args!(
            "e06: executable tail split retained both holds"
        ));
    }
    failpoint(argv0, b'H')?;
    let argv_refs = string_views(argv)?;
    let envp_refs = string_views(envp)?;
    failpoint(argv0, b'I')?;
    let stack = super::build_stack(&mut new_space, path, &argv_refs, &envp_refs, cwd, &ids, aux)
        .map_err(process_errno)?;

    failpoint(argv0, b'J')?;
    commit_prepared_image(
        caller,
        &thread,
        new_space,
        image_end,
        initial_entry,
        stack,
        path,
        &argv_refs,
        close,
        &ids,
        [Some(&authority), script_authority.as_ref()],
    )
}

fn parse_file(metadata: &[u8], size: u64) -> Result<(Elf<'_>, u64), Errno> {
    let (start, bias) = match elf_type(metadata) {
        Some(ET_EXEC) => (super::USER_MIN, 0),
        Some(ET_DYN) => (0, crate::memory::aslr::pie_bias()),
        _ => return Err(Errno::ENOEXEC),
    };
    let elf = Elf::parse_with_len(
        metadata,
        size,
        super::TARGET_MACHINE,
        start..super::USER_END,
    )
    .map_err(|_| Errno::ENOEXEC)?;
    Ok((elf, bias))
}

// Keep the fixed-size ELF plan out of the parent frame during metadata IPC and interpreter
// mapping. Debug AArch64 kernels keep several plan temporaries in this frame.
#[inline(never)]
fn load_file_ranges(
    new_space: &mut UserAddressSpace,
    caller: &Arc<Process>,
    authority: &FileAuthority,
    elf: &Elf<'_>,
    main_bias: u64,
) -> Result<(u64, u64), Errno> {
    let mut image_end = 0u64;
    let mut tail_bytes = 0u64;
    let mut plan = match raven_elf::plan_load_in(
        elf,
        super::PAGE,
        main_bias,
        LoadMode::Copy,
        super::USER_MIN..super::USER_END,
    ) {
        Ok(plan) => plan,
        Err(_) => return Err(Errno::ENOEXEC),
    };
    for step in plan.ranges_mut() {
        image_end = image_end.max(step.vaddr.checked_add(step.len).ok_or(Errno::ENOEXEC)?);
        match step.kind {
            StepKind::File { offset } => {
                let end = offset.checked_add(step.len).ok_or(Errno::EFBIG)?;
                if end > MAX_EXEC_IMAGE as u64 {
                    return Err(Errno::EFBIG);
                }
                let (grant, ceiling) = router::map_file_kernel(
                    caller,
                    &authority.target,
                    offset,
                    step.len,
                    u32::from(step.prot),
                )?;
                if !Shared::ptr_eq(grant.backing.object(), authority.grant.backing.object()) {
                    return Err(Errno::ESTALE);
                }
                grant.retain_origin(&authority.source);
                let object = grant.backing.object().clone();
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
                let mut bytes = Vec::new();
                read_file_exact(caller, &authority.target, &mut bytes, offset, len as usize)?;
                tail_bytes = tail_bytes.checked_add(len).ok_or(Errno::EFBIG)?;
                let object = MemObject::from_bytes(&bytes)?;
                new_space.map_memobj(
                    step.vaddr, step.len, 0, step.prot, step.prot, object, false, None,
                )?;
                if step.prot & prot::EXEC as u8 != 0 {
                    new_space.hold_exec_tail(step.vaddr, authority.grant.clone())?;
                }
            }
            StepKind::Zero => {
                new_space.map_anonymous(step.vaddr, step.len, step.prot)?;
            }
        }
    }
    Ok((image_end, tail_bytes))
}

pub(crate) struct ExecScript {
    pub(crate) file: ExecFile,
    pub(crate) prefix: Vec<u8>,
}

pub(crate) struct ExecFile {
    pub(crate) description: Shared<SchemeFile>,
    pub(crate) lineage: Shared<raven_handles::LineageNode>,
    pub(crate) required: Rights,
}

impl ExecScript {
    fn authorize(
        &self,
        caller: &Arc<Process>,
        ids: &super::ProcessIds,
    ) -> Result<FileAuthority, Errno> {
        if self.file.description.execute_only {
            return Err(Errno::EACCES);
        }
        let authority = FileAuthority::acquire(caller, &self.file, ids)?;
        let mut current = Vec::new();
        if !self.prefix.starts_with(b"#!") || self.prefix.len() as u64 > authority.stat.size {
            return Err(Errno::ENOEXEC);
        }
        read_file_exact(
            caller,
            &authority.target,
            &mut current,
            0,
            self.prefix.len(),
        )?;
        if current != self.prefix {
            return Err(Errno::ESTALE);
        }
        Ok(authority)
    }
}

pub(crate) struct FileAuthority {
    pub(crate) grant: Shared<FileMapGrant>,
    lineage: Shared<raven_handles::LineageNode>,
    stat: Stat,
    managed: crate::process::handle::ManagedBacking,
    generation: u64,
    source: Shared<SchemeFile>,
    target: Shared<SchemeFile>,
    origin: Option<(
        Arc<crate::ipc::mount::MountControl>,
        Shared<raven_handles::LineageNode>,
    )>,
    required: Rights,
}

impl FileAuthority {
    fn acquire(
        caller: &Arc<Process>,
        source: &ExecFile,
        ids: &super::ProcessIds,
    ) -> Result<Self, Errno> {
        // Take the E02 write-exclusion hold before reading authorization or ELF metadata.
        let authority = Self::window(
            caller,
            source,
            0,
            super::PAGE,
            (prot::READ | prot::EXEC) as u8,
        )?;
        let stat = &authority.stat;
        if !crate::syscall::process_ctl::executable(ids, stat.mode, stat.uid, stat.gid) {
            return Err(Errno::EACCES);
        }
        Ok(authority)
    }

    /// A library requires readable bytes. Unlike a main program, a shared
    /// object need not have an executable mode bit. File and mount authority,
    /// immutable text grants and provider identity are checked in both cases.
    pub(crate) fn library(
        caller: &Arc<Process>,
        source: &ExecFile,
        offset: u64,
        len: u64,
        protection: u8,
        prefix: u64,
    ) -> Result<(Self, Option<Shared<MemObject>>), Errno> {
        if source.description.execute_only || !source.lineage.effective().contains(Rights::READ) {
            return Err(Errno::EACCES);
        }
        let authority = Self::window(caller, source, offset, len, protection)?;
        if !raven_abi::types::map::elf_file_extent(offset, len, prefix, authority.stat.size) {
            return Err(Errno::ENOEXEC);
        }
        let tail = if prefix == 0 {
            None
        } else {
            let mut bytes = Vec::new();
            read_file_exact(
                caller,
                &authority.target,
                &mut bytes,
                offset,
                prefix as usize,
            )?;
            Some(MemObject::from_bytes(&bytes)?)
        };
        Ok((authority, tail))
    }

    fn window(
        caller: &Arc<Process>,
        source: &ExecFile,
        offset: u64,
        len: u64,
        protection: u8,
    ) -> Result<Self, Errno> {
        let (target, origin) = {
            let origin = source.description.exec_origin.lock();
            if let Some(origin) = origin.as_ref() {
                if origin.mount.exec_policy & raven_abi::exec::MOUNT_NOEXEC != 0 {
                    return Err(Errno::EACCES);
                }
                (
                    origin.file.clone(),
                    Some((Arc::clone(&origin.mount), origin.lineage.clone())),
                )
            } else {
                (source.description.clone(), None)
            }
        };
        let file = &target;
        let (grant, _) = router::map_file_kernel(caller, file, offset, len, u32::from(protection))
            .map_err(|error| {
                if error == Errno::ENODEV {
                    Errno::EACCES
                } else {
                    error
                }
            })?;
        let object = grant.backing.object();
        let managed = object.managed().ok_or(Errno::ESTALE)?;
        let generation = grant
            .backing
            .exec_generation(managed.clone(), object.content_size())
            .map_err(|_| Errno::ESTALE)?;
        let stat = stat_file(caller, file)?;
        if stat.mode & S_IFMT != S_IFREG {
            return Err(Errno::EACCES);
        }
        if managed.key.provider.get() != target.provider
            || !object.is_pager(&target.server)
            || managed.key.ino != stat.ino
            || object.content_size() != stat.size
        {
            return Err(Errno::ESTALE);
        }
        if stat.size == 0 {
            return Err(Errno::ENOEXEC);
        }
        grant.retain_origin(&source.description);
        Ok(Self {
            grant,
            lineage: source.lineage.clone(),
            stat,
            managed,
            generation,
            source: source.description.clone(),
            target,
            origin,
            required: source.required,
        })
    }

    pub(crate) fn validate_authority(&self) -> Result<(), Errno> {
        if !self.lineage.effective().contains(self.required) {
            return Err(Errno::EBADF);
        }
        if let Some((mount, lineage)) = &self.origin {
            if mount.detached() {
                return Err(Errno::ESTALE);
            }
            if mount.exec_policy & raven_abi::exec::MOUNT_NOEXEC != 0
                || !lineage.effective().contains(self.required)
            {
                return Err(Errno::EACCES);
            }
            // MOUNT_NOSUID is part of the held mount policy. This route
            // keeps the original IDs even on mounts that permit set-ID.
        }
        if self.source.server.exiting.load(Ordering::Acquire)
            || self.target.server.exiting.load(Ordering::Acquire)
            || self
                .grant
                .backing
                .exec_generation(self.managed.clone(), self.stat.size)
                .map_err(|_| Errno::ESTALE)?
                != self.generation
        {
            return Err(Errno::ESTALE);
        }
        Ok(())
    }
}

fn stat_file(caller: &Arc<Process>, file: &Shared<SchemeFile>) -> Result<Stat, Errno> {
    Stat::decode(&router::fstat_kernel(caller, file)?).map_err(|_| Errno::EPROTO)
}

fn read_file_metadata(
    caller: &Arc<Process>,
    file: &Shared<SchemeFile>,
    size: u64,
) -> Result<Vec<u8>, Errno> {
    const LIMIT: usize = 64 * 1024;
    let first = usize::try_from(size.min(super::PAGE)).map_err(|_| Errno::ENOEXEC)?;
    let mut metadata = Vec::new();
    read_file_exact(caller, file, &mut metadata, 0, first)?;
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
        read_file_exact(caller, file, &mut metadata, offset, want)?;
    }
}

/// Append an exact bounded file range, accepting positive partial transfers.
fn read_file_exact(
    caller: &Arc<Process>,
    file: &Shared<SchemeFile>,
    target: &mut Vec<u8>,
    offset: u64,
    len: usize,
) -> Result<(), Errno> {
    let end = offset.checked_add(len as u64).ok_or(Errno::EOVERFLOW)?;
    target.try_reserve_exact(len).map_err(|_| Errno::ENOMEM)?;
    let mut cursor = offset;
    while cursor < end {
        let remaining = end.saturating_sub(cursor);
        let bytes = router::pread_kernel(caller, file, cursor, remaining.min(64 * 1024))?;
        if bytes.is_empty() {
            return Err(Errno::EIO);
        }
        cursor = cursor.saturating_add(bytes.len() as u64);
        target.extend_from_slice(&bytes);
    }
    Ok(())
}

/// Both request forms use the same verified-initfs lookup and ELF policy.
fn trusted_interpreter(path: &str) -> Result<(raven_initfs::Entry<'static>, Elf<'static>), Errno> {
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
    let elf = Elf::parse(entry.data, super::TARGET_MACHINE, 0..super::USER_END)
        .map_err(|_| Errno::ENOEXEC)?;
    if elf.interp().is_some() {
        return Err(Errno::ENOEXEC);
    }
    Ok((entry, elf))
}

#[inline(never)]
fn load_initfs_interpreter(
    space: &mut UserAddressSpace,
    path: &str,
) -> Result<(u64, u64, u64), Errno> {
    let (entry, elf) = trusted_interpreter(path)?;
    let bias = crate::memory::aslr::interp_bias();
    let pc = elf.entry().checked_add(bias).ok_or(Errno::ENOEXEC)?;
    map_initfs_interpreter(space, &entry, &elf, bias)?;
    let libc = crate::initfs::lookup("/usr/lib/libc.so.1").map_or(0, |entry| entry.data_offset);
    Ok((pc, bias, libc))
}

#[inline(never)]
fn map_initfs_interpreter(
    space: &mut UserAddressSpace,
    entry: &raven_initfs::Entry<'_>,
    elf: &Elf<'_>,
    bias: u64,
) -> Result<(), Errno> {
    let mut plan = match raven_elf::plan_load_in(
        elf,
        super::PAGE,
        bias,
        LoadMode::Copy,
        super::USER_MIN..super::USER_END,
    ) {
        Ok(plan) => plan,
        Err(_) => return Err(Errno::ENOEXEC),
    };
    for step in plan.ranges_mut() {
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
    argv: &[&[u8]],
    close: &ExecCloses,
    ids: &super::ProcessIds,
    files: [Option<&FileAuthority>; 2],
) -> Result<ExecContext, Errno> {
    let context = ExecContext {
        entry: initial_entry,
        stack,
    };
    let new_root = new_space.root();
    let new_root_incarnation = new_space.root_incarnation();
    failpoint(argv.first().copied(), b'K')?;
    let aliases = new_space.alias_snapshot()?;
    failpoint(argv.first().copied(), b'L')?;
    let command = super::command_from_argv(argv, path)?;
    #[cfg(feature = "boot-modules")]
    let metadata = crate::module::exec_metadata::ExecMetadata::try_new(path, argv)?;
    let locks =
        crate::syscall::record_lock::prepare_exec(caller, close.public(), files[0].is_some())?;

    let control = super::cmdline_has("e06-transition")
        .then(|| transition_control(caller))
        .flatten();
    if let Some(page) = &control
        && argv.first().is_some_and(|s| *s == b"exit-first")
    {
        transition_barrier(caller, page);
    }
    // FreeBSD post_execve upgrades to SINGLE_EXIT only after successful
    // preparation. No recoverable failure below this point may retire siblings.
    let siblings = begin_commit(
        caller,
        thread,
        ExecAdmission {
            expected_ids: ids,
            files,
            has_aliases: !aliases.is_empty(),
            close,
            has_lock_plan: locks.is_some(),
            argv0: argv.first().copied(),
        },
    )?;
    if let Some(page) = &control
        && argv.first().is_some_and(|s| *s == b"exec-first")
    {
        transition_barrier(caller, page);
    }
    crate::sched::quiesce_exec(caller, &siblings);
    // The scheduler cannot unlink filtered siblings under a CPU slot lock.
    // Admission is still closed, so there is exactly one live thread.
    caller
        .threads_live
        .lock()
        .retain(|weak| weak.as_ptr() == Arc::as_ptr(thread));
    drop(siblings);
    if matches!(*caller.pending_exec.lock(), Transition::Exit(..)) {
        // Unwind every temporary owner before exiting on the syscall frame.
        return Ok(context);
    }
    #[cfg(feature = "boot-modules")]
    crate::module::process_hooks::retire(caller);
    // Robust futex list heads and clear_tid addresses refer to the outgoing
    // vmspace. Complete owner-death processing before the root switch.
    super::robust::walk_process(caller);
    thread.clear_tid.store(0, Ordering::Release);
    let lifecycle = crate::memory::uspace::backing_lifecycle();
    let state = caller.state.lock();
    debug_assert!(*state == ProcessState::Running);
    let old = {
        let mut slot = caller.address_space.lock();
        // Only this owner can replace or detach the live space.
        let old = slot.replace(new_space);
        crate::memory::uspace::replace_exec_aliases(caller.id, aliases);
        old
    };

    // The kernel stack and code are present in the new root's kernel half.
    let asid = u16::try_from(caller.id & 0xff).unwrap_or(0);
    // SAFETY: `new_root` is the live root just installed in `caller.address_space`; the caller is
    // running on the shared kernel half, so switching CR3/TTBR0 cannot fault this code path.
    if !unsafe { crate::memory::uspace::activate_user_root(new_root.0, new_root_incarnation, asid) }
    {
        crate::arch::halt();
    }
    // This is the current thread and there is no scheduling point between the root switch and
    // updating its cached binding; the atomic fields make the update safe through `&Thread`.
    thread.set_root(new_root.0, new_root_incarnation);
    drop(state);
    drop(old);
    drop(lifecycle);
    if let Some(locks) = locks {
        crate::syscall::record_lock::commit_exec(caller.id, &locks);
    }
    for &handle in &close.release {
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
    thread.set_tls_base(0);
    #[cfg(target_arch = "x86_64")]
    crate::sched::context::install_tls_base(0);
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
    caller.pending_exec.lock().ready();
    if let Some(page) = &control
        && argv.first().is_some_and(|s| *s == b"return-frame")
    {
        transition_barrier(caller, page);
    }
    Ok(context)
}

/// The S17 fixture's shared anonymous control object outlives the old root.
/// Require a writable handle and exclude revocable pager frames.
#[inline(never)]
fn transition_control(process: &Process) -> Option<Shared<MemObject>> {
    let (id, 0) = process
        .address_space
        .lock()
        .as_ref()?
        .shared_futex_key(0x6600_0000)
        .ok()??
    else {
        return None;
    };
    let handles = process.handles.lock();
    handles
        .live_from(0)
        .find_map(|(handle, object, _, _)| match object {
            Object::Memory(page) if page.id() == id && !page.is_paged() => {
                handles
                    .get(handle, Rights::READ.union(Rights::WRITE))
                    .ok()?;
                Some(page.clone())
            }
            _ => None,
        })
}

/// Never hold an admission lock while waiting for the controller. Sleep so
/// the controller can run even if scheduled below the subject's priority.
#[inline(never)]
fn transition_barrier(process: &Process, page: &MemObject) {
    use crate::memory::frame;
    use core::sync::atomic::AtomicU32;
    let Some(address) = page.frame_at(0) else {
        crate::kprintln!("e06: barrier failed");
        return;
    };
    let words = frame::phys_to_virt(frame::PhysAddr(address)).cast::<AtomicU32>();
    // SAFETY: the live non-paged object owns this aligned RAM frame throughout
    // the rendezvous. The fixture uses aligned atomic words at offsets 0, 4.
    let (ready, release) = unsafe { (&*words, &*words.add(1)) };
    ready.store(1, Ordering::Release);
    let end = crate::time::now_ns().saturating_add(5_000_000_000);
    while crate::time::now_ns() < end {
        if process.exiting.load(Ordering::Acquire)
            || matches!(*process.pending_exec.lock(), Transition::Exit(..))
            || release.load(Ordering::Acquire) != 0
        {
            return;
        }
        crate::sched::sleep_until(crate::time::now_ns().saturating_add(1_000_000));
    }
    crate::kprintln!("e06: barrier failed");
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

/// Keep admission closed until the owning syscall has installed the entire
/// register frame. No thread reference or lock may survive onto a dead stack.
pub fn finish(context: ExecContext, install: impl FnOnce(ExecContext)) {
    let Some(thread) = crate::sched::current_thread() else {
        crate::arch::halt();
    };
    let result = thread
        .process
        .pending_exec
        .lock()
        .finish(thread.id, context, install);
    let measured = thread.exec_allocs.swap(0, Ordering::AcqRel);
    if measured != 0 {
        AUDITS.fetch_sub(1, Ordering::AcqRel);
        crate::kprintln!(
            "e06: commit pid={} allocations={}",
            thread.process.id,
            measured.saturating_sub(1)
        );
    }
    drop(thread);
    match result {
        Ok(true) => (),
        // Never resume the old frame after its address space was retired.
        Ok(false) => super::exit_process((super::status::SIGKILL as i32).saturating_neg()),
        Err(code) => super::exit_process(code),
    }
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
