// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! PROC_EXEC_CRED load mode. Build off-line, then publish to an empty child.

use super::*;
use crate::memory::uspace;
use crate::process::{self, ExecImage, ProcessIds, status};
use raven_usercopy::UserSlice;

use super::spawn_policy::{self, SET_GID, SET_UID};

/// The caller can suppress a transition but cannot override the mount.
#[inline(never)]
pub(crate) fn install(
    caller: &Arc<Process>,
    child: &Arc<Process>,
    file: &ExecFile,
    nosuid: bool,
    output: UserSlice,
) -> Result<(), Errno> {
    let ids = *caller.ids.lock();
    let authority = FileAuthority::acquire(caller, file, &ids)?;
    let stat = &authority.stat;
    let mount_nosuid = authority
        .origin
        .as_ref()
        .is_some_and(|(mount, _)| mount.exec_policy & raven_abi::exec::MOUNT_NOSUID != 0);
    let trusted = || crate::ipc::registry::file_source_trusted(&authority.source.server);
    let transition = spawn_policy::transition(
        stat.mode,
        stat.mode & (SET_UID | SET_GID) == 0 || trusted(),
        nosuid,
        mount_nosuid,
    )?;
    let secure = transition != 0;
    let mut space = UserAddressSpace::try_new(AddressSpace::new().map_err(|_| Errno::ENOMEM)?)?;
    process::install_sigcode(&mut space).map_err(process_errno)?;
    let metadata = read_file_metadata(caller, &authority.target, stat.size)?;
    let (elf, bias) = parse_file(&metadata, stat.size)?;
    let image_end = spawn_policy::image_end(bias, elf.segments().map(|s| (s.vaddr, s.memsz)))?;
    let main_entry = elf.entry().checked_add(bias).ok_or(Errno::ENOEXEC)?;
    let phdr = elf.phdr_vaddr().and_then(|v| v.checked_add(bias));
    if elf.interp().is_some() && phdr.is_none() {
        return Err(Errno::ENOEXEC);
    }
    let (image, objects) = if secure {
        authenticated_image(caller, &authority, &metadata, &elf, bias, &mut space)?
    } else {
        let (entry, base, _) = match elf.interp() {
            Some(path) => load_initfs_interpreter(&mut space, path)?,
            None => (main_entry, 0, 0),
        };
        load_file_ranges(&mut space, caller, &authority, &elf, bias)?;
        (
            ExecImage {
                entry,
                main_entry,
                phdr: phdr.unwrap_or(0),
                phnum: elf.phnum() as u64,
                base,
            },
            Vec::new(),
        )
    };
    let libc = spawn_policy::bootstrap(
        image.base,
        elf.interp()
            .and_then(|_| crate::initfs::lookup("/usr/lib/libc.so.1"))
            .map(|entry| entry.data_offset),
    );
    let values: raven_abi::syscall::SpawnImage = [
        image.entry,
        image.main_entry,
        image.phdr,
        image.phnum,
        image.base,
        libc,
        u64::from(secure),
    ];
    let mut bytes = [0; core::mem::size_of::<raven_abi::syscall::SpawnImage>()];
    for (word, value) in bytes.chunks_exact_mut(8).zip(values) {
        word.copy_from_slice(&value.to_le_bytes());
    }
    // The result is informational. Even a modified buffer cannot influence
    // the kernel's seal, entry point or authenticated auxiliary vector.
    crate::usercopy::copy_to_user_prepared(output, &bytes)?;
    let aliases = space.alias_snapshot()?;
    let limit = child
        .limits
        .lock()
        .get(status::RLIMIT_AS)
        .map_or(status::RLIM_INFINITY, |l| l.cur);
    let mapped = space
        .vmas()
        .iter()
        .fold(0u64, |total, vma| total.saturating_add(vma.len()));
    if !status::address_space_admits(limit, 0, mapped) {
        return Err(Errno::ENOMEM);
    }
    if secure && !trusted() {
        return Err(Errno::EPERM);
    }
    let _lifecycle = uspace::backing_lifecycle();
    let state = child.state.lock();
    if *state != ProcessState::Created
        || child.threads.load(Ordering::Acquire) != 0
        || child.is_exec_sealed()
        || child.fork_signal.lock().is_some()
    {
        return Err(Errno::EBUSY);
    }
    if secure && child.personality.lock().handler.is_some() {
        return Err(Errno::EPERM);
    }
    let mut brk = child.program_break.lock();
    let mut slot = child.address_space.lock();
    let old = slot.as_ref().ok_or(Errno::ESRCH)?;
    // PROC_CREATE installs sigcode and reserves the IPC capture window.
    // Neither belongs to the constructor; reject any other existing VMA.
    if old.vmas().iter().any(|vma| {
        let sigcode = vma.start() == process::SIGCODE_BASE
            && vma.len() == process::PAGE
            && vma.prot() == (prot::READ | prot::EXEC) as u8;
        let capture = vma.start() == uspace::capture_window::BASE
            && vma.len() == uspace::capture_window::SIZE
            && vma.prot() == 0;
        !sigcode && !capture
    }) {
        return Err(Errno::EBUSY);
    }
    let current_ids = caller.ids.lock();
    let mut child_ids = child.ids.lock();
    if *current_ids != ids || *child_ids != ProcessIds::inherited(&ids, caller.id) {
        return Err(Errno::EAGAIN);
    }
    uspace::reserve_exec_aliases(child.id)?;
    let _authority = EXEC_AUTHORITY.lock();
    authority.validate_authority()?;
    if secure {
        child.seal_exec_authority(&space, &objects, image)?;
        if transition & SET_UID != 0 {
            child_ids.euid = stat.uid;
            child_ids.suid = stat.uid;
        }
        if transition & SET_GID != 0 {
            child_ids.egid = stat.gid;
            child_ids.sgid = stat.gid;
        }
    }
    let old = slot.replace(space);
    brk.reset(image_end);
    uspace::replace_exec_aliases(child.id, aliases);
    drop(_authority);
    drop(child_ids);
    drop(current_ids);
    drop(slot);
    drop(brk);
    drop(state);
    drop(_lifecycle);
    drop(old);
    Ok(())
}

/// Keep S882's independent reread, per-page verification, private rebind
/// and first-start seal. The temporary objects never enter the parent's table.
#[inline(never)]
fn authenticated_image(
    caller: &Arc<Process>,
    authority: &FileAuthority,
    metadata: &[u8],
    elf: &Elf<'_>,
    bias: u64,
    space: &mut UserAddressSpace,
) -> Result<(ExecImage, Vec<u64>), Errno> {
    let size = usize::try_from(authority.stat.size).map_err(|_| Errno::EFBIG)?;
    if size > MAX_EXEC_IMAGE {
        return Err(Errno::EFBIG);
    }
    let mut bytes = Vec::new();
    read_file_exact(caller, &authority.target, &mut bytes, 0, size)?;
    if !bytes.starts_with(metadata) {
        return Err(Errno::ESTALE);
    }
    let main = stage_private(space, elf, &bytes, bias)?;
    let interp = if let Some(path) = elf.interp() {
        let (file, loader) = trusted_interpreter(path)?;
        Some(stage_private(
            space,
            &loader,
            file.data,
            crate::memory::aslr::interp_bias(),
        )?)
    } else {
        None
    };
    let (objects, deferred, image) =
        process::bind_exec_image(space, &bytes, &main, interp.as_ref())?;
    for change in deferred {
        let _ = change.finish();
    }
    // Private rebind must not release writer exclusion for live text.
    let mut plan = raven_elf::plan_load_in(
        elf,
        process::PAGE,
        bias,
        LoadMode::Copy,
        process::USER_MIN..process::USER_END,
    )
    .map_err(|_| Errno::ENOEXEC)?;
    for step in &mut plan {
        if step.prot & prot::EXEC as u8 != 0 {
            space.hold_exec_tail(step.vaddr, authority.grant.clone())?;
        }
    }
    Ok((image, objects))
}

#[inline(never)]
fn stage_private(
    space: &mut UserAddressSpace,
    elf: &Elf<'_>,
    bytes: &[u8],
    bias: u64,
) -> Result<Shared<MemObject>, Errno> {
    let image = MemObject::from_bytes(bytes)?;
    let plan = raven_elf::plan_load_in(
        elf,
        process::PAGE,
        bias,
        LoadMode::Copy,
        process::USER_MIN..process::USER_END,
    )
    .map_err(|_| Errno::ENOEXEC)?;
    for step in plan {
        let (object, offset) = match step.kind {
            StepKind::File { offset } => (image.clone(), offset),
            // S882 fills the final private tail from the authenticated data.
            StepKind::CopyTail { .. } | StepKind::Zero => (MemObject::new(1)?, 0),
        };
        space.map_memobj(
            step.vaddr, step.len, offset, step.prot, step.prot, object, false, None,
        )?;
    }
    Ok(image)
}
