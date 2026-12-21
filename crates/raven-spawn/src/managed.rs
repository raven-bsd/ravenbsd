// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! FreeBSD imgact_elf.c / NetBSD exec_elf.c: map complete private file
//! ranges, initialize a partial boundary privately, then allocate BSS.

use super::*;
use raven_proto_fs::{FILE_MAP_LEN, FileMapRequest, PROT_EXEC, PROT_READ};

/// The returned attachment belongs to the calling process. After MAP the
/// child VMA retains the same grant, including the underlying open file.
struct Grant(Handle);

impl Drop for Grant {
    fn drop(&mut self) {
        let _ = close_handle(self.0.0);
    }
}

fn grant(file: Handle, offset: u64, len: u64, protection: u32) -> Result<Grant, SpawnError> {
    let mut request = [0; FILE_MAP_LEN];
    FileMapRequest::new(offset, len, false, protection)
        .encode(&mut request)
        .map_err(|_| SpawnError::Sys(Errno::EINVAL))?;
    let mut reply = [0; 8];
    let n = Client::new()
        .call(file, &request, &mut reply)
        .map_err(SpawnError::Sys)?;
    if n != reply.len() {
        return Err(SpawnError::Sys(Errno::EPROTO));
    }
    let handle = Handle(u32::from_le_bytes([reply[0], reply[1], reply[2], reply[3]]));
    if handle == Handle::NONE {
        return Err(SpawnError::Sys(Errno::EPROTO));
    }
    Ok(Grant(handle))
}

fn read_at(file: Handle, mut offset: u64, target: &mut [u8]) -> Result<(), SpawnError> {
    let client = Client::new();
    read_exact_into(target, |buf| {
        let n = client.pread(file, offset, buf)?;
        offset = offset.checked_add(n as u64).ok_or(Errno::EOVERFLOW)?;
        Ok(n)
    })
}

fn metadata(file: Handle, size: usize) -> Result<Vec<u8>, SpawnError> {
    let mut bytes = Vec::new();
    let mut need = size.min(PAGE as usize);
    while bytes.len() < need {
        let old = bytes.len();
        bytes
            .try_reserve_exact(need - old)
            .map_err(|_| SpawnError::Sys(Errno::ENOMEM))?;
        bytes.resize(need, 0);
        read_at(file, old as u64, &mut bytes[old..])?;
        need = raven_elf::metadata_len(&bytes, size as u64, STAGE_HEADER)
            .map_err(SpawnError::BadElf)?;
    }
    Ok(bytes)
}

/// Install a static image from a managed filesystem without elevating IDs.
/// The caller owns `file` and must retain it until this call returns. Acquire
/// text before fstat and parsing, including for a file with only partial loads.
/// No compatibility retry is performed on a denied or failed grant.
pub fn spawn_managed_file<S: Sys>(
    file: Handle,
    path: &str,
    options: &SpawnOptions<'_>,
    cwd: &[u8],
    fdmap: &[SpawnFd],
    sys: &mut S,
) -> Result<Handle, SpawnError> {
    let _hold = grant(file, 0, PAGE, PROT_READ | PROT_EXEC)?;
    let size = image_size(&Client::new(), file)?;
    let bytes = metadata(file, size)?;
    let (main, steps, bias) = plan_metadata(sys, &bytes, size as u64, false)?;
    if main.interp().is_some() {
        return Err(SpawnError::Sys(Errno::ENOTSUP));
    }
    spawn_elf(
        &main,
        steps,
        ImageSource::Managed(file),
        bias,
        None,
        None,
        cwd,
        path,
        options,
        fdmap,
        Some((file, true)),
        sys,
    )
}

pub(super) fn install<S: Sys>(
    sys: &mut S,
    child: Handle,
    file: Handle,
    steps: LoadPlan,
) -> Result<(), SpawnError> {
    for step in steps {
        let address = usize::try_from(step.vaddr).map_err(|_| SpawnError::TooLarge)?;
        let size = usize::try_from(step.len).map_err(|_| SpawnError::TooLarge)?;
        let flags = map::pack(usize::from(step.prot), map::FIXED);
        match step.kind {
            StepKind::File { offset } => {
                let window = grant(file, offset, step.len, u32::from(step.prot))?;
                let start = usize::try_from(offset).map_err(|_| SpawnError::TooLarge)?;
                sys.map(child, window.0, start, address, size, flags)
                    .map_err(SpawnError::Sys)?;
            }
            StepKind::Zero => {
                sys.map(child, Handle::NONE, 0, address, size, flags)
                    .map_err(SpawnError::Sys)?;
            }
            StepKind::CopyTail { offset, len } => {
                // A failed read must return an errno while the old process
                // remains runnable. Never fault a parent user pointer into
                // an untrusted provider to initialize a boundary.
                let count = usize::try_from(len).map_err(|_| SpawnError::TooLarge)?;
                if count == 0 || count >= size || step.len != PAGE {
                    return Err(SpawnError::BadElf(ElfError::BadPhdr));
                }
                let mut bytes = Vec::new();
                bytes
                    .try_reserve_exact(count)
                    .map_err(|_| SpawnError::Sys(Errno::ENOMEM))?;
                bytes.resize(count, 0);
                read_at(file, offset, &mut bytes)?;
                let (source, object) = prepare_source(ImageSource::Bytes(&bytes), sys)?;
                let mapped = map_step(
                    sys,
                    child,
                    source,
                    MapStep {
                        kind: StepKind::File { offset: 0 },
                        ..step
                    },
                );
                close_objects(sys, object, None);
                mapped?;
            }
        }
    }
    Ok(())
}
