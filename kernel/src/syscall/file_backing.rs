// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Provider-owned `FILE_BACKING_CTL` for the R06 managed file cut.
//!
//! The provider registers one instance per mounted filesystem, grants exact file ranges to the
//! namespace broker, and services pages as the provider. The kernel owns the backing pages,
//! grants, leases and the fault admission; this module is the selector `0x101` glue around the
//! pure `raven_pager::file_backing_ctl` transaction model. The FreeBSD donor contract is
//! `sys/vm/vnode_pager.c::vnode_pager_alloc`/`vnode_pager_setsize` (BSD-4-Clause, behaviour only)
//! and `sys/vm/vm_object.c::vm_object_reference/deallocate` (BSD-3-Clause AND MIT-CMU); the Rust
//! records, grants and page staging are Raven-specific.

use alloc::collections::BTreeMap;
use alloc::sync::{Arc, Weak};
use alloc::vec;

use core::sync::atomic::{AtomicU64, Ordering};

use spin::Mutex;

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, Rights, prot};
use raven_pager::backing::{FileKey, LeaseToken, ProviderId};
use raven_pager::file_backing_ctl::{
    BEGIN_RESIZE, BEGIN_WRITE, BackingCtl, CTL_GRANT, CTL_PAGE_BYTES, CTL_REGISTER, CtlError,
    CtlRecord, FINISH_COMMIT, GRANT_PRIVATE, GRANT_SHARED, GrantAccess, PAGE_BYTES_LEN,
};
use raven_usercopy::UserSlice;

use crate::memory::frame;
use crate::process::handle::{ManagedBacking, MemObject, Object, PagerRelease};
use crate::process::{self, Process};
use crate::syscall::SyscallFrame;
use crate::usercopy::{copy_from_user, copy_to_user};

/// `FILE_BACKING_CTL` native selector.
pub const FILE_BACKING_CTL: usize = 0x101;

/// Largest candidate write captured by one `BEGIN`.
const MAX_TRANSFER: u64 = 4 * 1024 * 1024;

/// One provider transaction awaiting `FINISH`.
struct PendingTransaction {
    backing: u64,
    kind: u32,
    first: u64,
    bytes: alloc::vec::Vec<u8>,
}

/// One provider instance registered by its scheme publisher.
///
/// The control table is the only authority for `GRANT`/`BEGIN`/`FINISH`/`REVOKE`; the provider
/// process is the page owner and receives every managed page request directly.
pub struct ProviderCtl {
    /// Kernel-assigned provider instance (the scheme registration identity).
    id: u64,
    /// Publishing process, also the page owner.
    owner: Arc<Process>,
    /// Bit 0 of the registration flags.
    read_only: bool,
    /// Pure backing/sequence/lease transaction table.
    table: Mutex<BackingCtl>,
    /// Weak live backing objects by backing id; the grants and mappings own the strong refs.
    backings: Mutex<BTreeMap<u64, Weak<FileBacking>>>,
    /// Input bytes captured by an open `BEGIN_WRITE`, keyed by token.
    transactions: Mutex<BTreeMap<u64, PendingTransaction>>,
}

impl ProviderCtl {
    /// The provider instance identity.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The page-owning process.
    pub fn owner(&self) -> &Arc<Process> {
        &self.owner
    }

    /// True for a read-only registration.
    pub fn read_only(&self) -> bool {
        self.read_only
    }

    /// True when `process` is the registered publisher.
    pub fn is_owner(&self, process: &Arc<Process>) -> bool {
        Arc::ptr_eq(&self.owner, process)
    }

    fn backing(&self, id: u64) -> Option<Arc<FileBacking>> {
        self.backings.lock().get(&id).and_then(Weak::upgrade)
    }

    fn revoke(&self) {
        self.table.lock().revoke();
        self.backings.lock().clear();
        self.transactions.lock().clear();
    }
}

/// One live file backing: identity, pages and the provider lease.
pub struct FileBacking {
    /// Backing identity in the provider table.
    id: u64,
    /// Provider that owns the bytes.
    ctl: Arc<ProviderCtl>,
    /// Sparse paged object indexed by absolute file page.
    object: Arc<MemObject>,
    /// Published logical size.
    size: AtomicU64,
    /// Published content sequence.
    seq: AtomicU64,
    /// Exact lease token.
    lease: LeaseToken,
}

impl FileBacking {
    /// The backing id.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The page object.
    pub fn object(&self) -> &Arc<MemObject> {
        &self.object
    }

    /// The published size.
    pub fn size(&self) -> u64 {
        self.size.load(Ordering::Acquire)
    }

    /// The published sequence.
    pub fn seq(&self) -> u64 {
        self.seq.load(Ordering::Acquire)
    }

    /// The lease token.
    pub fn lease(&self) -> LeaseToken {
        self.lease
    }

    /// Publish a committed size/sequence and update the VM content bound.
    pub fn publish(&self, size: u64, seq: u64) {
        self.size.store(size, Ordering::Release);
        self.seq.store(seq, Ordering::Release);
        self.object.set_content_size(size);
    }
}

impl Drop for FileBacking {
    fn drop(&mut self) {
        {
            // Serialize final retirement with lookup/creation. Never allow
            // a new object for this id while its old lease is being retired.
            let mut index = self.ctl.backings.lock();
            let mut table = self.ctl.table.lock();
            index.remove(&self.id);
            if table.close(self.id).is_ok() {
                let _ = table.release(self.id, self.lease);
            }
        }
        self.object.remove_client_ref();
    }
}

/// One exact range grant on a file backing.
pub struct FileMapGrant {
    /// The backing and its pages.
    pub backing: Arc<FileBacking>,
    /// Absolute byte offset of the granted window.
    pub offset: u64,
    /// Window length.
    pub len: u64,
    /// Shared (`true`) or private COW (`false`) view.
    pub shared: bool,
    /// Protection ceiling.
    pub max_prot: u32,
    access: GrantAccess,
    /// Origin namespace OFD, retained by the grant/mappings after the client fd closes.
    /// Its existing broker lease is the mount pin; no additional lease is minted.
    origin: Mutex<Option<Arc<crate::ipc::SchemeFile>>>,
}

impl FileMapGrant {
    /// Keep the first namespace origin when a provider grant is relayed to its client.
    ///
    /// Direct provider replies need no namespace pin. The kernel-stamped request file,
    /// not a server-supplied path or mount id, identifies the broker OFD. Retaining it is
    /// the vnode reference held by NetBSD's `uvn_reference` until `uvn_detach`.
    pub fn retain_origin(&self, file: &Arc<crate::ipc::SchemeFile>) {
        if !self.backing.ctl.is_owner(&file.server) {
            self.origin.lock().get_or_insert_with(|| Arc::clone(file));
        }
    }

    /// True when `[offset, offset + len)` is inside this grant with the same mode.
    pub fn admits(&self, offset: u64, len: u64, shared: bool, protection: u8) -> bool {
        if self.shared != shared || u32::from(protection) & !self.max_prot != 0 {
            return false;
        }
        let Some(end) = offset.checked_add(len) else {
            return false;
        };
        offset >= self.offset && end <= self.offset.saturating_add(self.len)
    }
}

impl Drop for FileMapGrant {
    fn drop(&mut self) {
        if self.access != GrantAccess::Read {
            self.backing
                .ctl
                .table
                .lock()
                .unhold(self.backing.id, self.access);
        }
        self.backing.object.remove_client_ref();
    }
}

/// One kernel-issued managed page request bound to its backing object.
#[derive(Clone)]
pub struct ManagedPageRequest {
    /// Backing object that owns the staging frame.
    pub object: Arc<MemObject>,
    /// Absolute file page index.
    pub page: u64,
    /// Exact lease token the provider must present.
    pub token: u64,
    /// Managed operation (`FILE_PAGE_IN` or `FILE_PAGE_OUT`).
    pub op: u16,
    /// Published logical size at admission.
    pub size: u64,
}

/// Decoded `FILE_BACKING_CTL` call.
pub fn dispatch(frame: &SyscallFrame) -> Result<usize, Errno> {
    let op = u16::try_from(frame.rdi).map_err(|_| Errno::EINVAL)?;
    let len = usize::try_from(frame.rdx).map_err(|_| Errno::EINVAL)?;
    let expected = raven_pager::file_backing_ctl::record_len(op).ok_or(Errno::EINVAL)?;
    if len != expected {
        return Err(Errno::EINVAL);
    }
    // All native records fit in the largest (GRANT) record. Never allocate
    // from an untrusted syscall length, even before usercopy rejects it.
    let mut storage = [0u8; raven_pager::file_backing_ctl::GRANT_LEN];
    let record = storage.get_mut(..len).ok_or(Errno::EINVAL)?;
    copy_from_user(record, UserSlice::new(frame.rsi, len as u64)?)?;
    let decoded = CtlRecord::decode(record).map_err(ctl_errno)?;
    if decoded.op() != op {
        return Err(Errno::EINVAL);
    }
    let caller = process::current().ok_or(Errno::ESRCH)?;
    let result = match decoded {
        CtlRecord::Register {
            scheme_server,
            flags,
        } => register(&caller, scheme_server, flags),
        CtlRecord::Grant {
            ctl,
            mode,
            ino,
            incarnation,
            size,
            offset,
            len,
            max_prot,
            reserved: _,
            lease_out,
        } => grant(
            &caller,
            Handle(ctl),
            mode,
            ino,
            incarnation,
            size,
            offset,
            len,
            max_prot,
            lease_out,
        ),
        CtlRecord::Begin {
            ctl,
            kind,
            backing,
            expected_seq,
            first,
            end,
            in_ptr,
            in_len,
        } => begin(
            &caller,
            Handle(ctl),
            kind,
            backing,
            expected_seq,
            first,
            end,
            in_ptr,
            in_len,
        ),
        CtlRecord::Finish {
            ctl,
            outcome,
            token,
            size,
            count,
        } => finish(&caller, Handle(ctl), outcome, token, size, count),
        CtlRecord::ReadResident {
            ctl,
            mode,
            id,
            seq,
            offset,
            len,
            dst,
            next_out,
        } => read_resident(
            &caller,
            Handle(ctl),
            mode,
            id,
            seq,
            offset,
            len,
            dst,
            next_out,
        ),
        CtlRecord::PageBytes {
            request,
            reserved: _,
            token,
            data_ptr,
            len,
        } => page_bytes(&caller, Handle(request), token, data_ptr, len),
        CtlRecord::CheckWrite { ctl, backing } => ctl_for(&caller, Handle(ctl))
            .and_then(|owner| owner.table.lock().check_write(backing))
            .map(|()| 0),
        CtlRecord::Revoke { ctl, errno } => revoke(&caller, Handle(ctl), errno),
    };
    result.map_err(ctl_errno)
}

fn ctl_errno(error: CtlError) -> Errno {
    match error {
        CtlError::TooShort | CtlError::BadVersion | CtlError::BadOp | CtlError::BadReserved => {
            Errno::EINVAL
        }
        CtlError::Invalid => Errno::EINVAL,
        CtlError::Overflow => Errno::EOVERFLOW,
        CtlError::Stale => Errno::ESTALE,
        CtlError::Draining => Errno::EAGAIN,
        CtlError::Removed => Errno::ENODEV,
        CtlError::WrongLease => Errno::EPERM,
        CtlError::Busy => Errno::EBUSY,
        CtlError::TextBusy => Errno::ETXTBSY,
    }
}

fn register(caller: &Arc<Process>, scheme_server: u32, flags: u32) -> Result<usize, CtlError> {
    if flags & !1 != 0 {
        return Err(CtlError::BadReserved);
    }
    let server = {
        let handles = caller.handles.lock();
        match handles.get(Handle(scheme_server), Rights::NONE) {
            Ok(Object::SchemeServer(server)) => Arc::clone(server),
            _ => return Err(CtlError::Invalid),
        }
    };
    let Some(owner) = server.owner.upgrade() else {
        return Err(CtlError::Stale);
    };
    let Some(table) = BackingCtl::new(server.provider_id()) else {
        return Err(CtlError::Invalid);
    };
    let ctl = Arc::new(ProviderCtl {
        id: server.provider_id(),
        owner,
        read_only: flags & 1 != 0,
        table: Mutex::new(table),
        backings: Mutex::new(BTreeMap::new()),
        transactions: Mutex::new(BTreeMap::new()),
    });
    let rights = Rights::READ.union(Rights::WRITE).union(Rights::DUP);
    caller
        .handles
        .lock()
        .insert(Object::ProviderCtl(ctl), rights)
        .map(|handle| handle.0 as usize)
        .map_err(|_| CtlError::Busy)
}

#[allow(clippy::too_many_arguments)]
fn grant(
    caller: &Arc<Process>,
    handle: Handle,
    mode: u32,
    ino: u64,
    incarnation: u64,
    size: u64,
    offset: u64,
    len: u64,
    max_prot: u32,
    lease_out: u64,
) -> Result<usize, CtlError> {
    if max_prot as u8 as u32 != max_prot || max_prot & !(raven_abi::types::prot::MASK as u32) != 0 {
        return Err(CtlError::Invalid);
    }
    let ctl = {
        let handles = caller.handles.lock();
        match handles.get(handle, Rights::WRITE) {
            Ok(Object::ProviderCtl(ctl)) => Arc::clone(ctl),
            _ => return Err(CtlError::Invalid),
        }
    };
    if !ctl.is_owner(caller) {
        return Err(CtlError::WrongLease);
    }
    let Some(provider) = ProviderId::new(ctl.id()) else {
        return Err(CtlError::Invalid);
    };
    let Some(key) = FileKey::new(provider, ino, incarnation) else {
        return Err(CtlError::Invalid);
    };
    if ctl.read_only()
        && mode == GRANT_SHARED
        && max_prot & (raven_abi::types::prot::WRITE as u32) != 0
    {
        return Err(CtlError::Invalid);
    }
    let access = if max_prot & prot::EXEC as u32 != 0 {
        if mode != GRANT_PRIVATE || max_prot & prot::WRITE as u32 != 0 {
            return Err(CtlError::Invalid);
        }
        GrantAccess::Text
    } else if mode == GRANT_SHARED && max_prot & prot::WRITE as u32 != 0 {
        GrantAccess::Writer
    } else {
        GrantAccess::Read
    };
    // Lock order: provider index, then transaction table. Never hold the
    // index across a user copy, page wait or the last drop of a FileBacking.
    let mut index = ctl.backings.lock();
    let (backing_id, seq, lease) = ctl
        .table
        .lock()
        .grant(key, mode, size, offset, len, max_prot)?;
    let mut tuple = [0u8; 24];
    tuple[..8].copy_from_slice(&backing_id.to_le_bytes());
    tuple[8..16].copy_from_slice(&seq.to_le_bytes());
    tuple[16..].copy_from_slice(&lease.get().to_le_bytes());
    let backing = match index.get(&backing_id) {
        Some(weak) => {
            let backing = weak.upgrade().ok_or(CtlError::Draining)?;
            drop(index);
            if backing.size() != size || backing.seq() != seq || backing.lease() != lease {
                return Err(CtlError::Stale);
            }
            backing
                .object
                .reserve_pages(
                    size.max(offset.saturating_add(len))
                        .div_ceil(frame::PAGE_SIZE)
                        .max(1),
                )
                .map_err(|_| CtlError::Busy)?;
            backing
        }
        None => {
            let pages = size
                .max(offset.saturating_add(len))
                .div_ceil(frame::PAGE_SIZE)
                .max(1);
            let object = MemObject::new_paged(pages, ctl.owner()).map_err(|_| CtlError::Busy)?;
            object.set_managed(ManagedBacking {
                key,
                backing: backing_id,
                seq,
                lease,
            });
            object.set_content_size(size);
            object
                .set_release(PagerRelease {
                    provider: ctl.id(),
                    ino,
                    incarnation,
                    backing: backing_id,
                    seq,
                    token: lease.get(),
                })
                .map_err(|_| CtlError::Busy)?;
            let backing = Arc::new(FileBacking {
                id: backing_id,
                ctl: Arc::clone(&ctl),
                object,
                size: AtomicU64::new(size),
                seq: AtomicU64::new(seq),
                lease,
            });
            backing.object.add_client_ref();
            index.insert(backing.id(), Arc::downgrade(&backing));
            drop(index);
            backing
        }
    };
    // A failed copyout must never close a backing shared by earlier grants.
    // Keep an owning reference through every fallible step.
    copy_to_user(
        UserSlice::new(lease_out, tuple.len() as u64).map_err(|_| CtlError::Invalid)?,
        &tuple,
    )
    .map_err(|_| CtlError::Invalid)?;
    ctl.table.lock().hold(backing_id, seq, access)?;
    if access == GrantAccess::Text && backing.object.has_writable_pages() {
        ctl.table.lock().unhold(backing_id, access);
        return Err(CtlError::TextBusy);
    }
    backing.object.add_client_ref();
    let grant = Arc::new(FileMapGrant {
        backing,
        offset,
        len,
        shared: mode == GRANT_SHARED,
        max_prot,
        access,
        origin: Mutex::new(None),
    });
    let mut rights = Rights::READ
        .union(Rights::MAP)
        .union(Rights::DUP)
        .union(Rights::TRANSFER);
    match access {
        GrantAccess::Text => rights = rights.union(Rights::EXEC),
        GrantAccess::Writer => rights = rights.union(Rights::WRITE),
        GrantAccess::Read => {}
    }
    caller
        .handles
        .lock()
        .insert(Object::FileMapGrant(grant), rights)
        .map(|handle| handle.0 as usize)
        .map_err(|_| CtlError::Busy)
}

/// Resolve an owner-only provider control handle.
fn ctl_for(caller: &Arc<Process>, handle: Handle) -> Result<Arc<ProviderCtl>, CtlError> {
    let ctl = {
        let handles = caller.handles.lock();
        match handles.get(handle, Rights::WRITE) {
            Ok(Object::ProviderCtl(ctl)) => Arc::clone(ctl),
            _ => return Err(CtlError::Invalid),
        }
    };
    if !ctl.is_owner(caller) {
        return Err(CtlError::WrongLease);
    }
    Ok(ctl)
}

/// `BEGIN`: reserve a provider write/resize/flush transaction.
#[allow(clippy::too_many_arguments)]
fn begin(
    caller: &Arc<Process>,
    handle: Handle,
    kind: u32,
    backing: u64,
    expected_seq: u64,
    first: u64,
    end: u64,
    in_ptr: u64,
    in_len: u64,
) -> Result<usize, CtlError> {
    let ctl = ctl_for(caller, handle)?;
    if in_len > MAX_TRANSFER {
        return Err(CtlError::Invalid);
    }
    let mut bytes = vec![0u8; usize::try_from(in_len).map_err(|_| CtlError::Invalid)?];
    if in_len != 0 {
        copy_from_user(
            &mut bytes,
            UserSlice::new(in_ptr, in_len).map_err(|_| CtlError::Invalid)?,
        )
        .map_err(|_| CtlError::Invalid)?;
    }
    let token = ctl
        .table
        .lock()
        .begin(backing, kind, expected_seq, first, end, in_len)?;
    ctl.transactions.lock().insert(
        token,
        PendingTransaction {
            backing,
            kind,
            first,
            bytes,
        },
    );
    usize::try_from(token).map_err(|_| CtlError::Overflow)
}

/// `FINISH`: commit or abort a prepared provider transaction exactly once.
fn finish(
    caller: &Arc<Process>,
    handle: Handle,
    outcome: u32,
    token: u64,
    size: u64,
    count: u64,
) -> Result<usize, CtlError> {
    let ctl = ctl_for(caller, handle)?;
    let pending = ctl.transactions.lock().remove(&token);
    let seq = ctl.table.lock().finish(token, outcome, size, count)?;
    if outcome == FINISH_COMMIT
        && let Some(pending) = pending
        && let Some(backing) = ctl.backing(pending.backing)
    {
        match pending.kind {
            BEGIN_WRITE => {
                let n = usize::try_from(count.min(pending.bytes.len() as u64))
                    .map_err(|_| CtlError::Invalid)?;
                let bytes = pending.bytes.get(..n).ok_or(CtlError::Invalid)?;
                backing
                    .object
                    .write_resident(pending.first, bytes)
                    .map_err(|_| CtlError::Busy)?;
                backing.publish(size, seq);
            }
            BEGIN_RESIZE => {
                crate::memory::uspace::revoke_backing_pages(&backing.object, size);
                backing
                    .object
                    .truncate_from(size)
                    .map_err(|_| CtlError::Busy)?;
                backing.publish(size, seq);
            }
            _ => {}
        }
    }
    usize::try_from(seq).map_err(|_| CtlError::Overflow)
}

/// `READ_RESIDENT`: copy the resident prefix of a backing range.
#[allow(clippy::too_many_arguments)]
fn read_resident(
    caller: &Arc<Process>,
    handle: Handle,
    mode: u32,
    id: u64,
    seq: u64,
    offset: u64,
    len: u64,
    dst: u64,
    next_out: u64,
) -> Result<usize, CtlError> {
    if mode != 0 || len > MAX_TRANSFER {
        return Err(CtlError::Invalid);
    }
    let ctl = ctl_for(caller, handle)?;
    let backing = ctl.backing(id).ok_or(CtlError::Stale)?;
    if backing.seq() != seq {
        return Err(CtlError::Stale);
    }
    let mut out = vec![0u8; usize::try_from(len).map_err(|_| CtlError::Invalid)?];
    let (copied, next) = backing
        .object
        .read_resident(offset, &mut out)
        .map_err(|_| CtlError::Busy)?;
    let copied_bytes = out.get(..copied).ok_or(CtlError::Invalid)?;
    copy_to_user(
        UserSlice::new(dst, copied as u64).map_err(|_| CtlError::Invalid)?,
        copied_bytes,
    )
    .map_err(|_| CtlError::Invalid)?;
    copy_to_user(
        UserSlice::new(next_out, 8).map_err(|_| CtlError::Invalid)?,
        &next.to_le_bytes(),
    )
    .map_err(|_| CtlError::Invalid)?;
    Ok(copied)
}

fn revoke(caller: &Arc<Process>, handle: Handle, errno: u32) -> Result<usize, CtlError> {
    let ctl = {
        let handles = caller.handles.lock();
        match handles.get(handle, Rights::WRITE) {
            Ok(Object::ProviderCtl(ctl)) => Arc::clone(ctl),
            _ => return Err(CtlError::Invalid),
        }
    };
    if !ctl.is_owner(caller) {
        return Err(CtlError::WrongLease);
    }
    if i32::try_from(errno).is_err() {
        return Err(CtlError::Invalid);
    }
    ctl.revoke();
    Ok(0)
}

/// `PAGE_BYTES`: stage one page body into or out of the kernel request's backing frame.
fn page_bytes(
    caller: &Arc<Process>,
    request: Handle,
    token: u64,
    data_ptr: u64,
    len: u64,
) -> Result<usize, CtlError> {
    let request = {
        let handles = caller.handles.lock();
        match handles.get(request, Rights::WRITE) {
            Ok(Object::SchemeRequest(request)) => Arc::clone(request),
            _ => return Err(CtlError::Invalid),
        }
    };
    if !Arc::ptr_eq(&request.server, caller) {
        return Err(CtlError::WrongLease);
    }
    let managed = request
        .managed
        .lock()
        .as_ref()
        .cloned()
        .ok_or(CtlError::Stale)?;
    if managed.token != token {
        return Err(CtlError::WrongLease);
    }
    let page_start = managed.page.saturating_mul(frame::PAGE_SIZE);
    let valid = managed
        .size
        .saturating_sub(page_start)
        .min(frame::PAGE_SIZE);
    if len != valid || len > frame::PAGE_SIZE {
        return Err(CtlError::Invalid);
    }
    let mut buffer = vec![0u8; len as usize];
    match managed.op {
        raven_pager::managed::FILE_PAGE_IN => {
            copy_from_user(
                &mut buffer,
                UserSlice::new(data_ptr, len).map_err(|_| CtlError::Invalid)?,
            )
            .map_err(|_| CtlError::Invalid)?;
            managed
                .object
                .supply_page(managed.page, &buffer)
                .map_err(|_| CtlError::Busy)?;
        }
        raven_pager::managed::FILE_PAGE_OUT => {
            managed
                .object
                .copy_page_out(managed.page, &mut buffer)
                .map_err(|_| CtlError::Stale)?;
            copy_to_user(
                UserSlice::new(data_ptr, len).map_err(|_| CtlError::Invalid)?,
                &buffer,
            )
            .map_err(|_| CtlError::Invalid)?;
        }
        _ => return Err(CtlError::Invalid),
    }
    Ok(0)
}

/// Resolve one grant handle for `MAP`; the caller owns the handle and must hold `MAP`.
pub fn resolve_grant(
    caller: &Arc<Process>,
    handle: Handle,
    offset: u64,
    len: u64,
    shared: bool,
    protection: u8,
) -> Result<(Arc<FileMapGrant>, u8), Errno> {
    let (grant, rights) = {
        let handles = caller.handles.lock();
        match handles.get(handle, Rights::MAP.union(Rights::READ)) {
            Ok(Object::FileMapGrant(grant)) => (Arc::clone(grant), handles.rights(handle)?),
            Ok(_) => return Err(Errno::EBADF),
            Err(error) => return Err(error),
        }
    };
    if !grant.admits(offset, len, shared, protection) {
        return Err(Errno::EINVAL);
    }
    let mut ceiling = grant.max_prot as u8;
    if !rights.contains(Rights::EXEC) {
        ceiling &= !(prot::EXEC as u8);
    }
    if shared && !rights.contains(Rights::WRITE) {
        ceiling &= !(prot::WRITE as u8);
    }
    if protection & !ceiling != 0 {
        return Err(Errno::EACCES);
    }
    Ok((grant, ceiling))
}

/// Live backing count (leak evidence).
#[allow(dead_code)] // the managed-leak qtest row reads this through the provider state.
pub fn live_backings(ctl: &ProviderCtl) -> usize {
    ctl.table.lock().len()
}

#[cfg(test)]
#[path = "file_backing_ut.rs"]
mod tests;

const _: () = {
    assert!(FILE_BACKING_CTL == raven_pager::file_backing_ctl::FILE_BACKING_CTL as usize);
    assert!(CTL_REGISTER == raven_pager::file_backing_ctl::CTL_REGISTER);
    assert!(CTL_GRANT == raven_pager::file_backing_ctl::CTL_GRANT);
    assert!(CTL_PAGE_BYTES == raven_pager::file_backing_ctl::CTL_PAGE_BYTES);
    assert!(PAGE_BYTES_LEN == 40);
    assert!(GRANT_PRIVATE == 0 && GRANT_SHARED == 1);
};
