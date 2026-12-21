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

use alloc::sync::{Arc, Weak};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};
use raven_kmem::Shared;
use raven_pager::index::SparseIndex;

use spin::Mutex;

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, Rights, prot};
use raven_pager::backing::{FileKey, ProviderId};
use raven_pager::file_backing_ctl::{
    BEGIN_RESIZE, BEGIN_WRITE, BackingCtl, CTL_GRANT, CTL_PAGE_BYTES, CTL_REGISTER, CtlError,
    CtlRecord, FINISH_COMMIT, FINISH_POISON, GRANT_PRIVATE, GRANT_SHARED, GrantAccess,
    PAGE_BYTES_LEN, REGISTER_FORWARD_FILL, REGISTER_INACTIVE,
};
use raven_pager::managed::{FILE_PAGE_IN, FILE_PAGE_IN_RUN, FILE_PAGE_OUT, MAX_FILL_PAGES};
use raven_usercopy::UserSlice;

use crate::memory::frame;
use crate::process::handle::{FillFrame, ManagedBacking, MemObject, Object, PagerRelease};
use crate::process::{self, Process};
use crate::syscall::SyscallFrame;
use crate::usercopy::{copy_from_user, copy_to_user};

mod inactive;
#[cfg(target_arch = "x86_64")]
pub(crate) mod selftest;
use inactive::{FileBacking, Index};
pub(crate) use inactive::{reclaim, take_writeback};

/// `FILE_BACKING_CTL` native selector.
pub const FILE_BACKING_CTL: usize = 0x101;

/// Largest candidate write captured by one `BEGIN`.
const MAX_TRANSFER: u64 = 4 * 1024 * 1024;

/// One provider transaction awaiting `FINISH`.
struct PendingTransaction {
    backing: FileBacking,
    kind: u32,
    first: u64,
    bytes: alloc::vec::Vec<u8>,
}

impl PendingTransaction {
    /// Merge the committed prefix only. Extension may expose a previous
    /// page's padding, including bytes never sent to the filesystem.
    fn update_resident(&self, size: u64, count: u64) -> Result<(), Errno> {
        let object = &self.backing.object;
        let old = object.content_size();
        if size > old && matches!(self.kind, BEGIN_RESIZE | BEGIN_WRITE) {
            object.clear_eof_padding(old)?;
        }
        match self.kind {
            BEGIN_WRITE => {
                let bytes = self.bytes.get(..count as usize).ok_or(Errno::EINVAL)?;
                object.write_resident(self.first, bytes)
            }
            BEGIN_RESIZE if size < old => crate::memory::uspace::revoke_backing_pages(object, size),
            _ => Ok(()),
        }
    }
}

/// One provider instance registered by its scheme publisher.
///
/// The control table is the only authority for `GRANT`/`BEGIN`/`FINISH`/`REVOKE`; the provider
/// process is the page owner and receives every managed page request directly.
pub struct ProviderCtl {
    /// Kernel-assigned provider instance (the scheme registration identity).
    id: u64,
    /// Publishing process, also the page owner.
    owner: Weak<Process>,
    /// Bit 0 of the registration flags.
    read_only: bool,
    forward_fill: bool,
    /// One interlock for identity, use acquisition, retirement and eviction.
    files: Arc<Mutex<Index>>,
    /// Input bytes captured by an open `BEGIN_WRITE`, keyed by token.
    transactions: Mutex<SparseIndex<u64, PendingTransaction>>,
}

impl ProviderCtl {
    /// The provider instance identity.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// True for a read-only registration.
    pub fn read_only(&self) -> bool {
        self.read_only
    }

    /// True when `process` is the registered publisher.
    pub fn is_owner(&self, process: &Arc<Process>) -> bool {
        self.owner.ptr_eq(&Arc::downgrade(process))
    }

    fn backing(&self, id: u64) -> Result<FileBacking, CtlError> {
        self.files.lock().acquire(&self.files, id)
    }

    fn revoke(&self) {
        let retired = {
            let _authority = crate::process::exec::EXEC_AUTHORITY.lock();
            self.files.lock().revoke()
        };
        drop(retired);
        self.transactions.lock().clear();
    }
}

impl Drop for ProviderCtl {
    fn drop(&mut self) {
        self.revoke();
    }
}

/// One exact range grant on a file backing.
pub struct FileMapGrant {
    /// The backing and its pages.
    pub backing: FileBacking,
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
    origin: Mutex<Option<Shared<crate::ipc::SchemeFile>>>,
}

static AUDIT_LIVE_GRANTS: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn audit_live_grants() -> usize {
    AUDIT_LIVE_GRANTS.load(Ordering::Acquire)
}

pub(crate) fn audit_live_backings() -> usize {
    let mut providers = Vec::new();
    for process in process::processes() {
        process.handles.lock().for_each_live(|_, object, _, _| {
            if let Object::ProviderCtl(ctl) = object {
                providers.push(Arc::clone(ctl));
            }
        });
    }
    providers.sort_unstable_by_key(|provider| provider.id());
    providers.dedup_by_key(|provider| provider.id());
    providers
        .iter()
        .map(|provider| live_backings(provider))
        .sum()
}

impl FileMapGrant {
    /// Keep the first namespace origin when a provider grant is relayed to its client.
    ///
    /// Direct provider replies need no namespace pin. The kernel-stamped request file,
    /// not a server-supplied path or mount id, identifies the broker OFD. Retaining it is
    /// the vnode reference held by NetBSD's `uvn_reference` until `uvn_detach`.
    pub fn retain_origin(&self, file: &Shared<crate::ipc::SchemeFile>) {
        if !self.backing.object.is_pager(&file.server) {
            self.origin.lock().get_or_insert_with(|| file.clone());
        }
    }

    /// Keep a temporary OFD reference across an explicit unmap. Otherwise a
    /// last grant drop queues a deferred CLOSE that a later grant can overtake.
    pub(crate) fn origin(&self) -> Option<Shared<crate::ipc::SchemeFile>> {
        self.origin.lock().clone()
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
        if process::exec::resources::enabled() {
            AUDIT_LIVE_GRANTS.fetch_sub(1, Ordering::Release);
        }
        if self.access != GrantAccess::Read {
            self.backing
                .files
                .lock()
                .table
                .unhold(self.backing.id, self.access);
        }
        self.backing.object.remove_client_ref();
    }
}

/// PAGE_BYTES is a transfer, not the provider's final I/O result. Keep
/// incoming data private until SEND. Reserve an outgoing transfer before
/// releasing the request lock for usercopy so a second caller cannot race it.
enum Transfer {
    Empty,
    Fill(FillFrame, Vec<FillFrame>),
    Copying,
    Exported,
}

/// One kernel-issued managed page request bound to its backing object.
pub struct ManagedPageRequest {
    // An admitted request outlives the initiating VMA on cancellation.
    // Keep the index use until the last request reference is retired.
    backing: FileBacking,
    page: u64,
    op: u16,
    seq: u64,
    generation: u64,
    size: u64,
    pages: u8,
    transfer: Transfer,
}

impl ManagedPageRequest {
    pub(crate) fn page(&self) -> u64 {
        self.page
    }

    pub(crate) fn admit(
        object: &Shared<MemObject>,
        packet: &raven_pager::managed::ManagedPacket,
        generation: u64,
        size: u64,
    ) -> Result<Self, Errno> {
        let identity = object.managed().ok_or(Errno::ESTALE)?;
        let ctl = identity.registration.upgrade().ok_or(Errno::ENODEV)?;
        if packet.key() != Some(identity.key)
            || packet.backing != identity.backing
            || packet.token != identity.lease.get()
            || packet.seq != identity.seq
            || (packet.op == FILE_PAGE_IN_RUN && !identity.forward_fill)
        {
            return Err(Errno::ESTALE);
        }
        let backing = ctl.backing(identity.backing).map_err(ctl_errno)?;
        if !Shared::ptr_eq(&backing.object, object) {
            return Err(Errno::ESTALE);
        }
        object.add_client_ref();
        Ok(Self {
            backing,
            page: packet.page,
            op: packet.op,
            seq: packet.seq,
            generation,
            size,
            pages: packet.run_pages.max(1),
            transfer: Transfer::Empty,
        })
    }

    /// Called by the single IPC completion winner. Even if the client
    /// thread has already retired, no page may remain busy indefinitely.
    /// A zero status without an exact PAGE_BYTES transfer is not success.
    pub(crate) fn complete(&mut self, status: i32, cancelled: bool) -> i32 {
        let object = &self.backing.object;
        let status = if cancelled {
            i32::from(Errno::EIO.0)
        } else if status == 0 {
            // Serialize publication with BEGIN, sequence changes and
            // provider retirement. An old operation cannot end a newer fill.
            let index = self.backing.files.lock();
            let transfer = core::mem::replace(&mut self.transfer, Transfer::Empty);
            let result =
                self.validate(&index)
                    .map_err(ctl_errno)
                    .and_then(|()| match (self.op, transfer) {
                        (FILE_PAGE_IN | FILE_PAGE_IN_RUN, Transfer::Fill(fill, neighbors)) => {
                            object.supply_frame(self.page, fill, Some(self.generation))?;
                            for (index, frame) in neighbors.into_iter().enumerate() {
                                let distance = (index as u64).saturating_add(1);
                                // Optional supply failure does not invalidate demand.
                                if object
                                    .supply_frame(
                                        self.page.saturating_add(distance),
                                        frame,
                                        Some(self.generation.saturating_add(distance)),
                                    )
                                    .is_err()
                                {
                                    break;
                                }
                            }
                            Ok(())
                        }
                        (FILE_PAGE_OUT, Transfer::Exported) => {
                            if object.page_out_done(self.page, self.generation) {
                                Ok(())
                            } else {
                                Err(Errno::ESTALE)
                            }
                        }
                        _ => Err(Errno::EIO),
                    });
            result.err().map_or(0, |error| i32::from(error.0))
        } else {
            status
        };
        object.abandon_optional_fills(self.page, self.generation, self.pages);
        if status == 0 {
            return 0;
        }
        let stale = self.backing.seq() != Some(self.seq);
        if self.op == FILE_PAGE_OUT {
            object.page_out_error(self.page, self.generation, cancelled || stale);
        } else if cancelled || stale || status == i32::from(Errno::EINTR.0) {
            object.abandon_page_in(self.page, self.generation);
        } else {
            object.fail_page(self.page, self.generation);
        }
        status
    }

    fn validate(&self, index: &Index) -> Result<(), CtlError> {
        let identity = self.backing.object.managed().ok_or(CtlError::Stale)?;
        index.table.validate_page(
            self.backing.id,
            identity.key,
            identity.lease,
            self.seq,
            self.size,
        )
    }

    fn stage(
        &mut self,
        token: u64,
        buffer: &mut Option<FillFrame>,
        neighbors: Vec<FillFrame>,
        len: usize,
    ) -> Result<(), CtlError> {
        if !matches!(self.transfer, Transfer::Empty) {
            return Err(CtlError::Stale);
        }
        let index = self.backing.files.lock();
        self.validate(&index)?;
        if index.table.lookup(self.backing.id)?.lease.get() != token {
            return Err(CtlError::WrongLease);
        }
        self.transfer = match self.op {
            FILE_PAGE_IN | FILE_PAGE_IN_RUN => {
                Transfer::Fill(buffer.take().ok_or(CtlError::Invalid)?, neighbors)
            }
            FILE_PAGE_OUT => {
                let bytes = buffer
                    .as_mut()
                    .ok_or(CtlError::Invalid)?
                    .prefix(len)
                    .map_err(|_| CtlError::Invalid)?;
                self.backing
                    .object
                    .copy_page_out(self.page, self.generation, bytes)
                    .map_err(|_| CtlError::Stale)?;
                Transfer::Copying
            }
            _ => return Err(CtlError::Invalid),
        };
        Ok(())
    }
}

impl Drop for ManagedPageRequest {
    fn drop(&mut self) {
        self.backing.object.remove_client_ref();
    }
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
            .and_then(|owner| owner.files.lock().table.check_write(backing))
            .map(|()| 0),
        CtlRecord::Forget { ctl, backing } => ctl_for(&caller, Handle(ctl)).and_then(|owner| {
            let retired = owner.files.lock().forget(backing)?;
            drop(retired);
            Ok(0)
        }),
        CtlRecord::Revoke { ctl, errno } => revoke(&caller, Handle(ctl), errno),
    };
    result.map_err(ctl_errno)
}

fn reservation_error(error: Errno) -> CtlError {
    if error == Errno::ENOMEM {
        CtlError::NoMemory
    } else {
        CtlError::Busy
    }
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
        CtlError::NoMemory => Errno::ENOMEM,
        CtlError::TextBusy => Errno::ETXTBSY,
        CtlError::Released => Errno::ENOENT,
    }
}

fn register(caller: &Arc<Process>, scheme_server: u32, flags: u32) -> Result<usize, CtlError> {
    if flags & !(1 | REGISTER_INACTIVE | REGISTER_FORWARD_FILL) != 0 {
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
        owner: Arc::downgrade(&owner),
        read_only: flags & 1 != 0,
        forward_fill: flags & REGISTER_FORWARD_FILL != 0,
        files: Arc::new(Mutex::new(Index::new(
            table,
            flags & REGISTER_INACTIVE != 0,
        ))),
        transactions: Mutex::new(SparseIndex::new()),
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
    let mut index = ctl.files.lock();
    let (backing_id, seq, lease) = index.table.grant(key, mode, size, offset, len, max_prot)?;
    let mut tuple = [0u8; 24];
    tuple[..8].copy_from_slice(&backing_id.to_le_bytes());
    tuple[8..16].copy_from_slice(&seq.to_le_bytes());
    tuple[16..].copy_from_slice(&lease.get().to_le_bytes());
    let pages = size
        .max(offset.saturating_add(len))
        .div_ceil(frame::PAGE_SIZE)
        .max(1);
    if !index.contains(backing_id) {
        let make = || {
            let object = MemObject::new_paged(pages, caller).map_err(reservation_error)?;
            object.set_managed(ManagedBacking {
                registration: Arc::downgrade(&ctl),
                key,
                forward_fill: ctl.forward_fill,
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
                .map_err(reservation_error)?;
            Ok(object)
        };
        if let Err(error) = make().and_then(|object| index.insert(backing_id, object)) {
            index.table.close(backing_id)?;
            index.table.release(backing_id, lease)?;
            return Err(error);
        }
    }
    let backing = index.acquire(&ctl.files, backing_id)?;
    drop(index);
    if backing.object.content_size() != size || backing.seq() != Some(seq) {
        return Err(CtlError::Stale);
    }
    backing
        .object
        .reserve_pages(pages)
        .map_err(reservation_error)?;
    // A failed copyout must never close a backing shared by earlier grants.
    // Keep an owning reference through every fallible step.
    copy_to_user(
        UserSlice::new(lease_out, tuple.len() as u64).map_err(|_| CtlError::Invalid)?,
        &tuple,
    )
    .map_err(|_| CtlError::Invalid)?;
    ctl.files.lock().table.hold(backing_id, seq, access)?;
    if access == GrantAccess::Text && backing.object.has_writable_pages() {
        ctl.files.lock().table.unhold(backing_id, access);
        return Err(CtlError::TextBusy);
    }
    backing.object.add_client_ref();
    if process::exec::resources::enabled() {
        AUDIT_LIVE_GRANTS.fetch_add(1, Ordering::Release);
    }
    let grant = Shared::try_new(FileMapGrant {
        backing,
        offset,
        len,
        shared: mode == GRANT_SHARED,
        max_prot,
        access,
        origin: Mutex::new(None),
    })
    .map_err(|_| CtlError::NoMemory)?;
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
        .map_err(reservation_error)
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
    let len = usize::try_from(in_len).map_err(|_| CtlError::Invalid)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len)
        .map_err(|_| CtlError::NoMemory)?;
    bytes.resize(len, 0);
    if in_len != 0 {
        copy_from_user(
            &mut bytes,
            UserSlice::new(in_ptr, in_len).map_err(|_| CtlError::Invalid)?,
        )
        .map_err(|_| CtlError::Invalid)?;
    }
    // Pair transaction admission and inserting its owner with revoke.
    // Drop a rejected use after releasing both locks.
    let backing = ctl.backing(backing)?;
    let mut transactions = ctl.transactions.lock();
    transactions
        .reserve_entry()
        .map_err(|_| CtlError::NoMemory)?;
    let token = {
        let _authority = crate::process::exec::EXEC_AUTHORITY.lock();
        ctl.files
            .lock()
            .table
            .begin(backing.id, kind, expected_seq, first, end, in_len)?
    };
    transactions.insert_reserved(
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
    let pending = ctl
        .transactions
        .lock()
        .remove(&token)
        .ok_or(CtlError::Stale)?;
    // Keep the transaction admitted while the committed storage change is
    // made visible in memory. In particular no new text can be acquired
    // between a disk write and its corresponding resident-page merge.
    if outcome == FINISH_COMMIT && pending.update_resident(size, count).is_err() {
        ctl.files.lock().table.finish(token, FINISH_POISON, 0, 0)?;
        return Err(CtlError::Stale);
    }
    let mut index = ctl.files.lock();
    let seq = index.table.finish(token, outcome, size, count)?;
    if outcome == FINISH_COMMIT {
        pending.backing.publish(&index, seq)?;
    }
    drop(index);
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
    let backing = ctl.backing(id)?;
    backing.validate_read(seq)?;
    let mut out = vec![0u8; usize::try_from(len).map_err(|_| CtlError::Invalid)?];
    let (copied, next) = backing
        .object
        .read_resident(offset, &mut out)
        .map_err(|_| CtlError::Busy)?;
    backing.validate_read(seq)?;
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
            Ok(Object::SchemeRequest(request)) => request.clone(),
            _ => return Err(CtlError::Invalid),
        }
    };
    if !Arc::ptr_eq(&request.server, caller) {
        return Err(CtlError::WrongLease);
    }
    let op = {
        let guard = request.managed.lock();
        let managed = guard.as_ref().ok_or(CtlError::Stale)?;
        let page_start = managed.page.saturating_mul(frame::PAGE_SIZE);
        let valid = managed
            .size
            .saturating_sub(page_start)
            .min(u64::from(managed.pages) * frame::PAGE_SIZE);
        if managed.pages > MAX_FILL_PAGES
            || len == 0
            || len < valid.min(frame::PAGE_SIZE)
            || len > valid
            || (len != valid && !len.is_multiple_of(frame::PAGE_SIZE))
        {
            return Err(CtlError::Invalid);
        }
        managed.op
    };
    let mut buffer = FillFrame::new().map_err(|_| CtlError::Busy)?;
    let first = len.min(frame::PAGE_SIZE);
    let user = UserSlice::new(data_ptr, first).map_err(|_| CtlError::Invalid)?;
    let mut neighbors = Vec::new();
    if matches!(op, FILE_PAGE_IN | FILE_PAGE_IN_RUN) {
        copy_from_user(
            buffer
                .prefix(first as usize)
                .map_err(|_| CtlError::Invalid)?,
            user,
        )
        .map_err(|_| CtlError::Invalid)?;
        let optional = len.saturating_sub(first).div_ceil(frame::PAGE_SIZE);
        if neighbors.try_reserve_exact(optional as usize).is_ok() {
            let mut copied = first;
            for _ in 0..optional {
                let Some(mut frame) = FillFrame::forward() else {
                    break;
                };
                let bytes = len.saturating_sub(copied).min(frame::PAGE_SIZE);
                let source = data_ptr.checked_add(copied).ok_or(CtlError::Invalid)?;
                copy_from_user(
                    frame
                        .prefix(bytes as usize)
                        .map_err(|_| CtlError::Invalid)?,
                    UserSlice::new(source, bytes).map_err(|_| CtlError::Invalid)?,
                )
                .map_err(|_| CtlError::Invalid)?;
                neighbors.push(frame);
                copied = copied.saturating_add(bytes);
            }
        }
    }
    let mut buffer = Some(buffer);
    {
        let mut guard = request.managed.lock();
        if request
            .cancelled
            .load(core::sync::atomic::Ordering::Acquire)
            || request.done.load(core::sync::atomic::Ordering::Acquire)
        {
            return Err(CtlError::Stale);
        }
        let managed = guard.as_mut().ok_or(CtlError::Stale)?;
        managed.stage(token, &mut buffer, neighbors, first as usize)?;
    }
    if let Some(mut buffer) = buffer {
        copy_to_user(
            user,
            buffer.prefix(len as usize).map_err(|_| CtlError::Invalid)?,
        )
        .map_err(|_| CtlError::Invalid)?;
        let mut guard = request.managed.lock();
        let managed = guard.as_mut().ok_or(CtlError::Stale)?;
        if !matches!(managed.transfer, Transfer::Copying) {
            return Err(CtlError::Stale);
        }
        managed.transfer = Transfer::Exported;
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
) -> Result<(Shared<FileMapGrant>, u8), Errno> {
    let (grant, rights) = {
        let handles = caller.handles.lock();
        match handles.get(handle, Rights::MAP.union(Rights::READ)) {
            Ok(Object::FileMapGrant(grant)) => (grant.clone(), handles.rights(handle)?),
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
    ctl.files.lock().table.len()
}

/// Opt-in measurements after the provider has replied to the kernel's
/// one-way lease release and its request handle has been closed.
#[cold]
pub(crate) fn trace_release(owner: &Arc<Process>, status: i32) {
    let mut ctl = None;
    let handles = {
        let table = owner.handles.lock();
        table.for_each_live(|_, object, _, _| {
            if let Object::ProviderCtl(provider) = object {
                ctl = Some(Arc::clone(provider));
            }
        });
        table.len()
    };
    if let Some(ctl) = ctl {
        let (leases, frames, metadata) = ctl.files.lock().footprint();
        let rss = owner.resident_rss_bytes();
        let heap = crate::memory::heap::stats().0;
        crate::kprintln!(
            "file-release: provider={} status={status} leases={leases} frames={frames} metadata={metadata} handles={handles} rss={rss} heap={heap}",
            owner.id
        );
        crate::kprintln!(
            "file-memory: heap-mapped={} tables={} request={}",
            crate::memory::heap::high_water(),
            crate::memory::paging::page_table_frames(),
            core::mem::size_of::<crate::ipc::PendingRequest>()
        );
    }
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
