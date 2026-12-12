// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `vfsd`: the `file:` namespace server.
//!
//! It holds the mount table and resolves every path to the owning filesystem
//! server.  An `OPEN` creates a vfsd-owned open file description that keeps the
//! target server's handle; `READ`, `WRITE`, `SEEK` and `CALL` are forwarded
//! through it.  The `/` root description additionally merges the root server's
//! entries with the names of mounts directly below `/`.
//!
//! The S25 open-attachment path is deliberately not used.  On aarch64 a handle
//! attached from `fsd-ufs` returned `EBADF` on its first `READ` after vfsd closed
//! its source handle, while the same stack passed on x86-64.  Keeping one stable
//! target handle in vfsd until `CLOSE` gives identical semantics on both
//! architectures and leaves the attachment protocol to servers that need it.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

extern crate alloc;

#[cfg(target_os = "none")]
mod trace;

mod chunk;
#[cfg_attr(not(target_os = "none"), allow(dead_code))]
// caller is target-only; host tests the pager identity table
mod pager;
mod pivot;
#[cfg_attr(not(target_os = "none"), allow(dead_code))]
// caller is target-only; host tests the routing helpers
mod route;
#[cfg_attr(not(target_os = "none"), allow(dead_code))]
// caller is target-only; host tests the walker
mod walk;

#[cfg(target_os = "none")]
mod program {
    use alloc::collections::{BTreeMap, VecDeque};
    use alloc::format;
    use alloc::string::{String, ToString};
    use alloc::sync::Arc;
    use alloc::vec;
    use alloc::vec::Vec;
    use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

    use raven_abi::errno::Errno;
    use raven_abi::types::{Handle, Rights, prot};
    use raven_pager::{PAGE_IN, PAGE_OUT, PagerPacket};
    use raven_proto_fs::{
        ACCESS_EXEC, ACCESS_READ, ACCESS_WRITE, CALL_HEADER_LEN, Call, CallRequest, CallResponse,
        Credentials, DIRENT_ALIGN, DIRENT_HEADER_LEN, DT_DIR, MAX_PATH, OpenFlags, S_IFDIR,
        S_IFLNK, S_IFMT, S_IFREG, Stat, StatFs, WIRE_OPEN_DIRECTORY,
    };
    use raven_rt::entry;
    use raven_rt::println;
    use raven_rt::sync::Mutex;
    use raven_rt::thread::{self, Thread};
    use raven_scheme::{
        CallReply, Client, Ctx, Dispatcher, Handler, HandlerError, HandlerResult, OpenTable,
        Opened, Packet, Server,
    };
    use raven_vfs_core::lanes::{LaneError, LaneKind, LaneSet, PageAdmit, PageKey, Slot};
    use raven_vfs_core::{
        DEFAULT_MOUNTS, MountId, MountLease, MountListing, MountTable, SnapshotBudget,
        dirent_boundary, merge_dir_listing, normalized, parse_mounts,
    };

    use crate::pager::{PagerKey, PagerRegion, PagerTable};
    use crate::route::{component_prefixes, is_fifo, mount_suffix, parent_bytes, relative_to_root};

    entry!(main);

    const READ: u32 = 1;
    const RETRIES: usize = 500;
    const RETRY_NS: u64 = 10_000_000;
    /// Directory-page staging buffer; directory entries are small and stay at one page.
    const DIR_BUFFER: usize = 4096;
    /// Proxy read/write chunk. The client read size is the upper bound; a 64 KiB chunk removes
    /// the 4 KiB nested-call storm for large file reads without a 64 KiB stack array.
    const PROXY_CHUNK: usize = 64 * 1024;
    /// V1 FS control op: set the target OFD's append flag from the request flags bit 0.
    const OP_SET_APPEND: u16 = 26;
    /// V1 FS control op: report the target OFD's append flag (8-byte status + bool reply).
    const OP_GET_APPEND: u16 = 27;
    const PAGE: usize = 4096;
    /// Request staging for one control message: the header, two `u16` path lengths and two
    /// maximum-length paths.
    const CALL_BUFFER: usize = CALL_HEADER_LEN + 4 + 2 * MAX_PATH;
    /// Budget for proxy open-file descriptions.
    ///
    /// The caller's `RLIMIT_NOFILE` soft limit is the per-process bound; this aggregate budget must
    /// not be lower than the maximum any process may set. The kernel handle table is 65,536
    /// (`raven-handles::MAX_HANDLES`), the same shape as FreeBSD `maxfilesperproc`, NetBSD
    /// `maxfiles` and Linux `sysctl_nr_open`; the old 256 constant refused valid opens before the
    /// caller's limit.
    const MAX_OPEN_FILES: usize = 65_536;

    /// S11 `Opcode::Open` wire value.
    const OPEN_OPCODE: u16 = 1;
    /// S11 `Opcode::Read` wire value.
    const READ_OPCODE: u16 = 2;
    const WRITE_OPCODE: u16 = 3;
    const CLOSE_OPCODE: u16 = 4;
    const DUP_OPCODE: u16 = 5;
    const FSTAT_OPCODE: u16 = 6;
    const CALL_OPCODE: u16 = 7;
    const SEEK_OPCODE: u16 = 8;

    fn head(bytes: &[u8]) -> [u8; 8] {
        let mut prefix = [0u8; 8];
        let length = bytes.len().min(prefix.len());
        prefix[..length].copy_from_slice(&bytes[..length]);
        prefix
    }

    fn normalize_request_path(path: &str) -> Result<(String, bool), Errno> {
        if path.as_bytes().contains(&0) {
            return Err(Errno::EINVAL);
        }
        let last = path.rsplit('/').next().unwrap_or("");
        let requires_dir = path.ends_with('/') || last == "." || last == "..";
        let absolute = if path.is_empty() {
            String::from("/")
        } else if path.starts_with('/') {
            path.to_string()
        } else {
            format!("/{path}")
        };
        Ok((absolute, requires_dir))
    }

    fn lane_errno(error: LaneError) -> Errno {
        match error {
            LaneError::Cyclic => Errno::EDEADLK,
            LaneError::Full => Errno::EAGAIN,
            LaneError::NoLanes => Errno::ENOSPC,
            LaneError::Unknown => Errno::ENOENT,
        }
    }

    /// Stack for one provider worker; the worker only calls the provider and touches the
    /// bounded request/response staging buffers.
    const LANE_STACK: usize = 128 * 1024;
    /// Id of the control/retire lane. Provider lanes start at 1.
    const CONTROL_LANE: u32 = 0;

    struct Proxy {
        target: Handle,
        /// Lease that pins the mount row until the last close.
        lease: MountLease,
        path: String,
        /// The caller's process root captured at open time; path CALLs must stay under it.
        root: String,
        /// Stable provider lane for the target scheme.
        lane: u32,
        root_listing: bool,
        /// The target node is a regular file, so the proxy may stage one requested-length window.
        regular: bool,
        /// Provider path used to reopen the pinned directory at cookie zero after a failed snapshot.
        target_path: String,
        merged: Option<Vec<u8>>,
        /// Bytes this immutable listing holds in the aggregate snapshot budget.
        snapshot_len: usize,
        /// Direct mount rows visible when this root descriptor was opened.
        mounts: Vec<MountListing>,
    }

    #[derive(Clone, Copy)]
    struct DiagEntry {
        op: u8,
        file: u64,
        offset: u64,
        len: u64,
        request: u32,
        accepted: bool,
    }

    struct DiagLog {
        entries: [Option<DiagEntry>; 16],
        len: usize,
    }

    impl DiagLog {
        const fn new() -> Self {
            Self {
                entries: [None; 16],
                len: 0,
            }
        }
    }

    #[derive(Default)]
    struct Counters {
        submit: AtomicU64,
        admit: AtomicU64,
        complete: AtomicU64,
        reject: AtomicU64,
        page_in: AtomicU64,
        page_out: AtomicU64,
        join: AtomicU64,
        ofd_acquired: AtomicU64,
        ofd_released: AtomicU64,
        lease_acquired: AtomicU64,
        lease_released: AtomicU64,
    }

    /// State shared by the receive loop and every provider worker.
    ///
    /// Every lock is held for one table operation only.  Provider IPC, page reads
    /// and file copies happen after the guard is dropped, so a slow provider
    /// never holds a broker lock while another lane runs.
    struct Shared {
        table: Mutex<MountTable>,
        opens: Mutex<OpenTable<Proxy>>,
        pagers: Mutex<PagerTable>,
        /// Aggregate budget for immutable merged-directory snapshots.
        snapshots: Mutex<SnapshotBudget>,
        generation: AtomicU32,
        lanes: Mutex<LaneSet>,
        page_joiners: Mutex<BTreeMap<PageKey, Vec<Packet>>>,
        diag: Mutex<DiagLog>,
        counters: Counters,
    }

    impl Shared {
        fn new(table: MountTable) -> Self {
            Self {
                table: Mutex::new(table),
                opens: Mutex::new(OpenTable::new()),
                pagers: Mutex::new(PagerTable::new()),
                snapshots: Mutex::new(SnapshotBudget::new()),
                generation: AtomicU32::new(1),
                lanes: Mutex::new(LaneSet::new()),
                page_joiners: Mutex::new(BTreeMap::new()),
                diag: Mutex::new(DiagLog::new()),
                counters: Counters::default(),
            }
        }

        fn mount_generation(&self) -> u32 {
            self.generation.load(Ordering::Acquire)
        }

        fn bump_mounts(&self) {
            let next = self
                .generation
                .load(Ordering::Acquire)
                .wrapping_add(1)
                .max(1);
            self.generation.store(next, Ordering::Release);
        }
    }

    /// One queued operation for a provider lane.
    #[derive(Clone, Copy)]
    struct Job {
        packet: Packet,
        slot: Slot,
        page: Option<PageKey>,
    }

    /// The FIFO queue and wake pipe for one provider lane.
    struct LaneRuntime {
        queue: Mutex<VecDeque<Job>>,
        wake_read: Handle,
        wake_write: Handle,
    }

    /// The immutable worker context published once at startup.
    struct WorkerContext {
        shared: Arc<Shared>,
        dispatcher: Dispatcher,
        trace: bool,
        lanes: BTreeMap<u32, Arc<LaneRuntime>>,
    }

    static CONTEXT: Mutex<Option<WorkerContext>> = Mutex::new(None);

    struct VfsHandler {
        shared: Arc<Shared>,
        /// Pinned mount-root handles used by global sync, one per provider scheme.
        sync_roots: BTreeMap<String, Handle>,
        probe: crate::trace::Probe,
        trace: bool,
        /// FIFO attachments are cloned into the client by `SEND`; the source handle is closed
        /// after that reply has gone out.
        pending_closes: Vec<Handle>,
        /// A deferred OPEN whose typed attachment is sent by the worker after dispatch.
        pending_open: Option<(u64, Handle)>,
    }

    impl VfsHandler {
        fn new(shared: Arc<Shared>, trace: bool) -> Self {
            Self {
                shared,
                sync_roots: BTreeMap::new(),
                probe: crate::trace::Probe::server(),
                trace,
                pending_closes: Vec::new(),
                pending_open: None,
            }
        }

        /// Drop every pinned sync root; a mount change can retire a provider scheme.
        fn reset_sync_roots(&mut self) {
            let client = Client::new();
            for (_scheme, handle) in core::mem::take(&mut self.sync_roots) {
                let _ = client.close(handle);
            }
        }

        /// Take a deferred FIFO OPEN for typed completion.
        fn take_pending_open(&mut self) -> Option<(u64, Handle)> {
            self.pending_open.take()
        }

        /// Close the server-side source of a FIFO attachment after its reply was sent.
        fn close_pending(&mut self) {
            for handle in self.pending_closes.drain(..) {
                let _ = raven_rt::handle_close(handle);
            }
        }

        fn note_diag(
            &mut self,
            op: u8,
            file: u64,
            offset: u64,
            len: u64,
            request: u32,
            accepted: bool,
        ) {
            let mut diag = self.shared.diag.lock();
            let index = diag.len % 16;
            diag.entries[index] = Some(DiagEntry {
                op,
                file,
                offset,
                len,
                request,
                accepted,
            });
            diag.len = diag.len.saturating_add(1);
        }

        fn dump_diag(&self) {
            let diag = self.shared.diag.lock();
            println!("vfsd-diag: begin entries={}", diag.len.min(16));
            let start = diag.len.saturating_sub(16);
            for index in start..diag.len {
                if let Some(entry) = diag.entries[index % 16] {
                    println!(
                        "vfsd-diag: op={} file={} off={} len={} req={} accepted={}",
                        entry.op,
                        entry.file,
                        entry.offset,
                        entry.len,
                        entry.request,
                        entry.accepted
                    );
                }
            }
            println!("vfsd-diag: end");
        }

        fn bump_mounts(&mut self) {
            self.reset_sync_roots();
            self.shared.bump_mounts();
        }

        fn mount_of(&self, path: &[u8]) -> Result<(MountId, Vec<u8>), Errno> {
            let table = self.shared.table.lock();
            mount_suffix(&table, path)
        }

        fn scheme_of(&self, mount: MountId) -> Result<String, Errno> {
            let table = self.shared.table.lock();
            Ok(table.get(mount).ok_or(Errno::ENOENT)?.scheme.clone())
        }

        fn check_traverse(
            &self,
            mount: MountId,
            suffix: &[u8],
            creds: &Credentials,
        ) -> Result<(), Errno> {
            for prefix in component_prefixes(suffix) {
                let stat = stat_in(&self.shared, mount, prefix)?;
                if stat.mode & S_IFMT == S_IFDIR
                    && !creds.permitted(
                        (stat.mode & 0o7777) as u16,
                        stat.uid,
                        stat.gid,
                        ACCESS_EXEC,
                    )
                {
                    return Err(Errno::EACCES);
                }
            }
            Ok(())
        }

        fn check_parent(
            &self,
            mount: MountId,
            suffix: &[u8],
            creds: &Credentials,
        ) -> Result<(), Errno> {
            let parent = parent_bytes(suffix);
            self.check_traverse(mount, parent, creds)?;
            let stat = stat_in(&self.shared, mount, parent)?;
            if stat.mode & S_IFMT != S_IFDIR {
                return Err(Errno::ENOTDIR);
            }
            if !creds.permitted(
                (stat.mode & 0o7777) as u16,
                stat.uid,
                stat.gid,
                ACCESS_WRITE | ACCESS_EXEC,
            ) {
                return Err(Errno::EACCES);
            }
            Ok(())
        }

        fn check_open(
            &self,
            mount: MountId,
            suffix: &[u8],
            creds: &Credentials,
            flags: OpenFlags,
        ) -> Result<Option<Stat>, Errno> {
            if flags.create() {
                // Check the target before its parent: a mount root has an empty suffix, and its
                // parent lives outside the mounted scheme. `open("/dev/null", O_CREAT)` must
                // treat the existing device as the target instead of testing `null:` as a
                // directory.
                match stat_in(&self.shared, mount, suffix) {
                    Ok(stat) => {
                        check_stat_access(creds, stat, flags)?;
                        return Ok(Some(stat));
                    }
                    Err(Errno::ENOENT) => {
                        self.check_parent(mount, suffix, creds)?;
                        return Ok(None);
                    }
                    Err(error) => return Err(error),
                }
            }
            self.check_traverse(mount, suffix, creds)?;
            let stat = stat_in(&self.shared, mount, suffix)?;
            check_stat_access(creds, stat, flags)?;
            Ok(Some(stat))
        }

        fn mmap_call(
            &mut self,
            file: u64,
            offset: u64,
            len: u64,
            shared: bool,
        ) -> HandlerResult<CallReply> {
            self.note_diag(4, file, offset, len, 0, true);
            if self.trace {
                let open = self.shared.opens.lock().get(file).is_some();
                println!(
                    "vfsd-trace: mmap file={file} offset={offset} len={len} shared={shared} open={open}"
                );
            }
            let result = self.mmap_call_inner(file, offset, len, shared);
            if self.trace {
                match &result {
                    Ok(_) => println!("vfsd-trace: mmap-reply file={file} ok"),
                    Err(HandlerError::Errno(error)) => println!(
                        "vfsd-trace: mmap-reply file={file} errno={}",
                        error.description()
                    ),
                    Err(HandlerError::Defer(token)) => {
                        println!("vfsd-trace: mmap-reply file={file} defer={token}")
                    }
                }
            }
            result
        }

        fn mmap_call_inner(
            &mut self,
            file: u64,
            offset: u64,
            len: u64,
            shared: bool,
        ) -> HandlerResult<CallReply> {
            let (target, root, writable, lane) = {
                let opens = self.shared.opens.lock();
                let entry = opens.get(file).ok_or(Errno::EBADF)?;
                (
                    entry.file.target,
                    entry.file.root_listing,
                    entry.flags.writable(),
                    entry.file.lane,
                )
            };
            if root {
                return Err(Errno::EISDIR.into());
            }
            if len == 0 || !offset.is_multiple_of(PAGE as u64) || !len.is_multiple_of(PAGE as u64) {
                return Err(Errno::EINVAL.into());
            }
            let stat = Client::new().fstat(target)?;
            if offset >= stat.size {
                return Err(Errno::EINVAL.into());
            }
            let key = PagerKey {
                ino: stat.ino,
                offset,
                len,
            };
            let existing = {
                let pagers = self.shared.pagers.lock();
                pagers.shared(&key).map(|object| {
                    (
                        object,
                        pagers.get(object).is_some_and(|region| !region.writable),
                    )
                })
            };
            if shared && let Some((object, needs_upgrade)) = existing {
                // A pager first created from a read-only open has a read-only backing. A later
                // writable open authorizes writeback, so its target replaces that duplicate
                // before the shared writable view is admitted.
                let previous = if writable && needs_upgrade {
                    let rights = Rights::READ
                        .union(Rights::WRITE)
                        .union(Rights::DUP)
                        .union(Rights::MAP)
                        .union(Rights::TRANSFER);
                    let backing = Client::new().dup(target, rights.bits())?;
                    self.shared.pagers.lock().upgrade_shared(object, backing.0)
                } else {
                    None
                };
                let mut reply = CallReply::new(0);
                reply.attach(
                    Handle(object),
                    crate::pager::mmap_object_rights(writable).bits(),
                )?;
                if let Some(previous) = previous {
                    let _ = raven_rt::sys::handle_close(Handle(previous));
                }
                return Ok(reply);
            }
            let object = raven_rt::sys::memobj_create_pager(
                usize::try_from(len).map_err(|_| Errno::ENOMEM)?,
            )?;
            let rights = Rights::READ
                .union(Rights::WRITE)
                .union(Rights::DUP)
                .union(Rights::MAP)
                .union(Rights::TRANSFER);
            let backing = match Client::new().dup(target, rights.bits()) {
                Ok(backing) => backing,
                Err(error) => {
                    let _ = raven_rt::sys::handle_close(object);
                    return Err(error.into());
                }
            };
            self.shared.pagers.lock().insert(
                PagerRegion {
                    object: object.0,
                    target: backing.0,
                    lane,
                    key,
                    writable,
                },
                shared,
            );
            let mut reply = CallReply::new(0);
            reply.attach(object, crate::pager::mmap_object_rights(writable).bits())?;
            Ok(reply)
        }

        fn pager_call(&mut self, packet: PagerPacket) -> HandlerResult<CallReply> {
            let region = self.shared.pagers.lock().get(packet.object);
            let Some(region) = region else {
                return Err(Errno::EIO.into());
            };
            let target = Handle(region.target);
            if packet.len != PAGE as u64 {
                return Err(Errno::EINVAL.into());
            }
            let page_offset = usize::try_from(packet.offset).map_err(|_| Errno::EINVAL)?;
            let file_offset = region
                .key
                .offset
                .checked_add(packet.offset)
                .ok_or(Errno::EINVAL)?;
            let stat = Client::new().fstat(target)?;
            match packet.kind {
                PAGE_IN => {
                    if file_offset >= stat.size {
                        return Err(Errno::EIO.into());
                    }
                    let want = usize::try_from((stat.size - file_offset).min(PAGE as u64))
                        .map_err(|_| Errno::EINVAL)?;
                    let mut page = [0u8; PAGE];
                    let read = Client::new().pread(target, file_offset, &mut page[..want])?;
                    if read < want {
                        return Err(Errno::EIO.into());
                    }
                    raven_rt::sys::pager_supply(Handle(packet.object), page_offset, &page[..want])?;
                    Ok(CallReply::new(0))
                }
                PAGE_OUT => {
                    let address = raven_rt::sys::map_object(
                        Handle(packet.object),
                        page_offset,
                        PAGE,
                        prot::READ,
                        true,
                    )?;
                    let mut page = [0u8; PAGE];
                    raven_rt::sys::copy_from_mapping(address, &mut page);
                    let _ = raven_rt::sys::unmap(Handle::SELF_PROC, address, PAGE);
                    if file_offset < stat.size {
                        let want = usize::try_from((stat.size - file_offset).min(PAGE as u64))
                            .map_err(|_| Errno::EINVAL)?;
                        let written = Client::new().pwrite(target, file_offset, &page[..want])?;
                        if written < want {
                            return Err(Errno::EIO.into());
                        }
                    }
                    Ok(CallReply::new(0))
                }
                _ => Err(Errno::EINVAL.into()),
            }
        }

        fn build_root_listing(
            &self,
            target: Handle,
            mounts: &[MountListing],
        ) -> Result<Vec<u8>, Errno> {
            let client = Client::new();
            // Each attempt starts at cookie zero on the pinned directory description.
            client.seek(target, 0, 0)?;
            let mut provider = Vec::new();
            let mut buffer = [0u8; DIR_BUFFER];
            loop {
                let length = client.read(target, 0, &mut buffer)?;
                if length == 0 {
                    break;
                }
                let total = provider.len().checked_add(length).ok_or(Errno::EOVERFLOW)?;
                if total > raven_vfs_core::SNAPSHOT_BUDGET {
                    return Err(Errno::E2BIG);
                }
                provider.extend_from_slice(&buffer[..length]);
            }
            merge_dir_listing(&provider, mounts)
        }

        fn ensure_root(&mut self, file: u64) -> Result<(), Errno> {
            let (target, mounts, needs_build) = {
                let opens = self.shared.opens.lock();
                let entry = opens.get(file).ok_or(Errno::EBADF)?;
                (
                    entry.file.target,
                    entry.file.mounts.clone(),
                    entry.file.merged.is_none(),
                )
            };
            if needs_build {
                let packed = match self.build_root_listing(target, &mounts) {
                    Ok(packed) => packed,
                    Err(error) => {
                        let _ = self.rewind_root(file);
                        return Err(error);
                    }
                };
                let reserved = self.shared.snapshots.lock().try_reserve(packed.len());
                if let Err(error) = reserved {
                    let _ = self.rewind_root(file);
                    return Err(error);
                }
                let mut opens = self.shared.opens.lock();
                let entry = opens.get_mut(file).ok_or(Errno::EBADF)?;
                entry.file.snapshot_len = packed.len();
                entry.file.merged = Some(packed);
                entry.set_cursor(0);
            }
            Ok(())
        }

        /// Reopen the pinned provider directory so the next snapshot starts at cookie zero.
        fn rewind_root(&mut self, file: u64) -> Result<(), Errno> {
            let path = {
                let opens = self.shared.opens.lock();
                opens
                    .get(file)
                    .ok_or(Errno::EBADF)?
                    .file
                    .target_path
                    .clone()
            };
            let replacement = Client::new().open(&path, READ)?;
            let previous = {
                let mut opens = self.shared.opens.lock();
                let entry = opens.get_mut(file).ok_or(Errno::EBADF)?;
                core::mem::replace(&mut entry.file.target, replacement)
            };
            let _ = Client::new().close(previous);
            Ok(())
        }

        fn root_explicit(
            &mut self,
            file: u64,
            offset: u64,
            buffer: &mut [u8],
        ) -> Result<usize, Errno> {
            self.ensure_root(file)?;
            let opens = self.shared.opens.lock();
            let entry = opens.get(file).ok_or(Errno::EBADF)?;
            let packed = entry.file.merged.as_ref().ok_or(Errno::EIO)?;
            let start = usize::try_from(offset).map_err(|_| Errno::EINVAL)?;
            if !dirent_boundary(packed, start) {
                return Err(Errno::EINVAL);
            }
            let available = packed.get(start..).unwrap_or(&[]);
            let length = available.len().min(buffer.len());
            buffer
                .get_mut(..length)
                .ok_or(Errno::EINVAL)?
                .copy_from_slice(available.get(..length).ok_or(Errno::EINVAL)?);
            Ok(length)
        }

        fn read_root(&mut self, file: u64, buffer: &mut [u8]) -> Result<usize, Errno> {
            self.ensure_root(file)?;
            let mut opens = self.shared.opens.lock();
            let (written, next) = {
                let entry = opens.get(file).ok_or(Errno::EBADF)?;
                let packed = entry.file.merged.as_ref().ok_or(Errno::EIO)?;
                let mut index = usize::try_from(entry.cursor()).map_err(|_| Errno::EOVERFLOW)?;
                if !dirent_boundary(packed, index) {
                    return Err(Errno::EINVAL);
                }
                let mut written = 0usize;
                while index < packed.len() {
                    let header = packed
                        .get(index..index + DIRENT_HEADER_LEN)
                        .ok_or(Errno::EPROTO)?;
                    let name_len = usize::from(header[9]);
                    let length =
                        (DIRENT_HEADER_LEN + name_len + DIRENT_ALIGN - 1) & !(DIRENT_ALIGN - 1);
                    let record = packed.get(index..index + length).ok_or(Errno::EPROTO)?;
                    if length > buffer.len().saturating_sub(written) {
                        if written == 0 {
                            return Err(Errno::EINVAL);
                        }
                        break;
                    }
                    buffer[written..written + length].copy_from_slice(record);
                    written += length;
                    index += length;
                }
                (written, index)
            };
            opens
                .get_mut(file)
                .ok_or(Errno::EBADF)?
                .set_cursor(next as u64);
            Ok(written)
        }

        /// Resolve a path CALL against the caller's root captured at open time.
        ///
        /// Absolute payload paths must not be resolved against the global mount table: a process
        /// that chrooted keeps its root on every path CALL through the already-open description.
        /// The walk is component by component so a symlink keeps the unprocessed suffix pending.
        fn call_path(
            &self,
            root: &str,
            base: &str,
            path: &[u8],
            follow: bool,
            creds: &Credentials,
        ) -> Result<Vec<u8>, Errno> {
            let mut resolver = RootResolver {
                shared: &self.shared,
                creds,
            };
            crate::walk::resolve(
                &mut resolver,
                root.as_bytes(),
                base.as_bytes(),
                path,
                follow,
                MAX_PATH,
            )
        }

        fn forward_one(
            &self,
            call: Call<'_>,
            base: &str,
            root: &str,
            response: &mut [u8],
            creds: &Credentials,
            request_handle: Option<Handle>,
        ) -> Result<usize, Errno> {
            let raw = single_path(&call).ok_or(Errno::EINVAL)?;
            let follow = match &call {
                Call::Mkdir { .. }
                | Call::Unlink { .. }
                | Call::Rmdir { .. }
                | Call::Symlink { .. }
                | Call::Readlink { .. }
                | Call::Lchown { .. }
                | Call::Mkfifo { .. }
                | Call::Mknod { .. }
                | Call::Lstat { .. } => false,
                Call::Utimens { follow, .. } => *follow,
                _ => true,
            };
            let path = self.call_path(root, base, raw, follow, creds)?;
            let (mount_id, suffix) = self.mount_of(&path)?;
            let mut creating = false;
            match call {
                Call::Mkdir { .. } => {
                    self.check_parent(mount_id, &suffix, creds)?;
                    // FreeBSD `kern_mkdirat` resolves the new name with
                    // `CREATE|FAILIFEXISTS` before `VOP_MKDIR`, so an existing final
                    // component is EEXIST before the backing filesystem's read-only
                    // check. Forward only a genuinely new name.
                    if stat_in(&self.shared, mount_id, &suffix).is_ok() {
                        return Err(Errno::EEXIST);
                    }
                    // Creation carries the original caller's credentials and mask to the
                    // backing filesystem; the request capability is the authority.
                    creating = true;
                }
                Call::Symlink { .. } | Call::Mkfifo { .. } | Call::Mknod { .. } => {
                    self.check_parent(mount_id, &suffix, creds)?;
                    // Creation carries the original caller's credentials and mask to the
                    // backing filesystem; the request capability is the authority.
                    creating = true;
                }
                Call::Unlink { .. } | Call::Rmdir { .. } => {
                    // FreeBSD `kern_funlinkat`: the root of a mounted filesystem cannot
                    // be deleted, and unlink(2) of a directory is EPERM; rmdir still
                    // forwards so the backing filesystem decides ENOTEMPTY.
                    if suffix.is_empty() {
                        return Err(Errno::EBUSY);
                    }
                    self.check_parent(mount_id, &suffix, creds)?;
                    let target = stat_in(&self.shared, mount_id, &suffix)?;
                    if matches!(call, Call::Unlink { .. }) && target.mode & S_IFMT == S_IFDIR {
                        return Err(Errno::EPERM);
                    }
                    let parent = stat_in(&self.shared, mount_id, parent_bytes(&suffix))?;
                    if !creds.sticky_delete_allowed((parent.mode & 0o7777) as u16, target.uid) {
                        return Err(Errno::EPERM);
                    }
                }
                Call::Readlink { .. } => {
                    self.check_traverse(mount_id, parent_bytes(&suffix), creds)?;
                }
                Call::Chmod { .. } => {
                    self.check_traverse(mount_id, parent_bytes(&suffix), creds)?;
                    let target = stat_in(&self.shared, mount_id, &suffix)?;
                    if !creds.is_root() && creds.euid != target.uid {
                        return Err(Errno::EPERM);
                    }
                }
                Call::Chown { .. } | Call::Lchown { .. } | Call::Utimens { .. } => {
                    self.check_traverse(mount_id, parent_bytes(&suffix), creds)?;
                }
                _ => {}
            }
            let scheme = self.scheme_of(mount_id)?;
            let client = Client::new();
            let root = client.open(&scheme, READ)?;
            if creating && let Some(handle) = request_handle {
                // Immediately before the forwarded create, so its packet carries the client.
                raven_scheme::server::delegate(handle)?;
            }
            let request = CallRequest::new(rebuild_single(&call, &suffix)?);
            let result = proxy_call(&client, root, &request, response);
            let _ = client.close(root);
            result
        }

        fn forward_link(
            &self,
            path: &[u8],
            target: &[u8],
            response: &mut [u8],
            creds: &Credentials,
        ) -> Result<usize, Errno> {
            let (mount_id, suffix) = self.mount_of(path)?;
            let (target_mount, target_suffix) = self.mount_of(target)?;
            // FreeBSD `kern_linkat_vp` rejects a directory target with EPERM before it resolves
            // the new name; the read-only destination mount must not turn that into EROFS.
            self.check_traverse(target_mount, parent_bytes(&target_suffix), creds)?;
            let target_stat = stat_in(&self.shared, target_mount, &target_suffix)?;
            if target_stat.mode & S_IFMT == S_IFDIR {
                return Err(Errno::EPERM);
            }
            if mount_id != target_mount {
                return Err(Errno::EXDEV);
            }
            if suffix.is_empty() || target_suffix.is_empty() {
                return Err(Errno::EINVAL);
            }
            self.check_parent(mount_id, &suffix, creds)?;
            let scheme = self.scheme_of(mount_id)?;
            let client = Client::new();
            let root = client.open(&scheme, READ)?;
            let request = CallRequest::new(Call::Link {
                path: &suffix,
                target: &target_suffix,
            });
            let result = proxy_call(&client, root, &request, response);
            let _ = client.close(root);
            result
        }

        fn forward_rename(
            &self,
            from: &[u8],
            to: &[u8],
            response: &mut [u8],
            creds: &Credentials,
        ) -> Result<usize, Errno> {
            let (mount_id, suffix) = self.mount_of(from)?;
            let (to_mount, to_suffix) = self.mount_of(to)?;
            if mount_id != to_mount {
                return Err(Errno::EXDEV);
            }
            self.check_parent(mount_id, &suffix, creds)?;
            self.check_parent(mount_id, &to_suffix, creds)?;
            let source = stat_in(&self.shared, mount_id, &suffix)?;
            let source_parent = stat_in(&self.shared, mount_id, parent_bytes(&suffix))?;
            if !creds.sticky_delete_allowed((source_parent.mode & 0o7777) as u16, source.uid) {
                return Err(Errno::EPERM);
            }
            if let Ok(dest) = stat_in(&self.shared, mount_id, &to_suffix) {
                let dest_parent = stat_in(&self.shared, mount_id, parent_bytes(&to_suffix))?;
                if !creds.sticky_delete_allowed((dest_parent.mode & 0o7777) as u16, dest.uid) {
                    return Err(Errno::EPERM);
                }
            }
            let scheme = self.scheme_of(mount_id)?;
            let client = Client::new();
            let root = client.open(&scheme, READ)?;
            let request = CallRequest::new(Call::Rename {
                from: &suffix,
                to: &to_suffix,
            });
            let result = proxy_call(&client, root, &request, response);
            let _ = client.close(root);
            result
        }
    }

    /// Stat a path inside a mount without following a final symlink.
    fn stat_in(shared: &Shared, mount: MountId, suffix: &[u8]) -> Result<Stat, Errno> {
        let scheme = {
            let table = shared.table.lock();
            table.get(mount).ok_or(Errno::ENOENT)?.scheme.clone()
        };
        let client = Client::new();
        let root = client.open(&scheme, READ)?;
        let result = if suffix.is_empty() {
            client.fstat(root)
        } else {
            let request = CallRequest::new(Call::Lstat { path: suffix });
            let mut response = [0u8; 128];
            match call_typed_big(&client, root, &request, &mut response) {
                Ok(length) => match CallResponse::decode(request.op(), &response[..length]) {
                    Ok(CallResponse::Stat { status: 0, stat }) => Ok(stat),
                    Ok(CallResponse::Stat { status, .. })
                    | Ok(CallResponse::Status(status))
                    | Ok(CallResponse::Readlink { status, .. })
                    | Ok(CallResponse::StatFs { status, .. })
                    | Ok(CallResponse::StatVfs { status, .. }) => Err(errno_from_status(status)),
                    Err(_) => Err(Errno::EPROTO),
                },
                Err(error) => Err(error),
            }
        };
        let _ = client.close(root);
        result
    }

    /// Readlink a path inside a mount.
    fn readlink_in(shared: &Shared, mount: MountId, suffix: &[u8]) -> Result<Vec<u8>, Errno> {
        let scheme = {
            let table = shared.table.lock();
            table.get(mount).ok_or(Errno::ENOENT)?.scheme.clone()
        };
        let client = Client::new();
        let root = client.open(&scheme, READ)?;
        let request = CallRequest::new(Call::Readlink { path: suffix });
        let mut response = [0u8; MAX_PATH + 8];
        let result = call_typed_big(&client, root, &request, &mut response);
        let _ = client.close(root);
        let length = result?;
        match CallResponse::decode(request.op(), &response[..length]) {
            Ok(CallResponse::Readlink { status: 0, target }) => Ok(target.to_vec()),
            Ok(CallResponse::Readlink { status, .. })
            | Ok(CallResponse::Status(status))
            | Ok(CallResponse::Stat { status, .. })
            | Ok(CallResponse::StatFs { status, .. })
            | Ok(CallResponse::StatVfs { status, .. }) => Err(errno_from_status(status)),
            Err(_) => Err(Errno::EPROTO),
        }
    }

    /// The namespace `vfsd` walks: mount routing plus the caller's credentials.
    struct RootResolver<'a> {
        shared: &'a Shared,
        creds: &'a Credentials,
    }

    impl RootResolver<'_> {
        fn route(&self, path: &[u8]) -> Result<(MountId, Vec<u8>), Errno> {
            let table = self.shared.table.lock();
            mount_suffix(&table, path)
        }
    }

    impl crate::walk::Namespace for RootResolver<'_> {
        fn lstat(&mut self, path: &[u8]) -> Result<crate::walk::Kind, Errno> {
            let (mount, suffix) = self.route(path)?;
            let stat = stat_in(self.shared, mount, &suffix)?;
            let kind = match stat.mode & S_IFMT {
                S_IFLNK => crate::walk::Kind::Symlink,
                S_IFDIR => crate::walk::Kind::Directory,
                _ => crate::walk::Kind::Other,
            };
            if kind == crate::walk::Kind::Directory
                && !self.creds.permitted(
                    (stat.mode & 0o7777) as u16,
                    stat.uid,
                    stat.gid,
                    ACCESS_EXEC,
                )
            {
                return Err(Errno::EACCES);
            }
            Ok(kind)
        }

        fn readlink(&mut self, path: &[u8]) -> Result<Vec<u8>, Errno> {
            let (mount, suffix) = self.route(path)?;
            readlink_in(self.shared, mount, &suffix)
        }
    }

    fn check_stat_access(creds: &Credentials, stat: Stat, flags: OpenFlags) -> Result<(), Errno> {
        let mut want = 0;
        if flags.readable() {
            want |= ACCESS_READ;
        }
        if flags.writable() || flags.truncate() {
            want |= ACCESS_WRITE;
        }
        if stat.mode & S_IFMT == S_IFDIR && flags.readable() {
            want |= ACCESS_EXEC;
        }
        if creds.permitted((stat.mode & 0o7777) as u16, stat.uid, stat.gid, want) {
            Ok(())
        } else {
            Err(Errno::EACCES)
        }
    }

    fn single_path<'a>(call: &Call<'a>) -> Option<&'a [u8]> {
        match call {
            Call::Mkdir { path, .. }
            | Call::Unlink { path }
            | Call::Rmdir { path }
            | Call::Readlink { path }
            | Call::Chmod { path, .. }
            | Call::Chown { path, .. }
            | Call::Lchown { path, .. }
            | Call::Mkfifo { path, .. }
            | Call::Mknod { path, .. }
            | Call::Utimens { path, .. }
            | Call::Lstat { path }
            | Call::Symlink { path, .. } => Some(*path),
            _ => None,
        }
    }

    fn bytes_to_string(bytes: &[u8]) -> Result<String, Errno> {
        core::str::from_utf8(bytes)
            .map(str::to_string)
            .map_err(|_| Errno::EINVAL)
    }

    /// Forward a read through a local buffer.
    ///
    /// The client buffer is a kernel capture mapped into `vfsd`, and the kernel
    /// cannot capture that window again for the target server: `capture::create`
    /// looks the source up in the VMA tree and returns `EFAULT`.  Stage the data
    /// through a stack buffer owned by `vfsd` instead.  `offset` selects a
    /// positional read; `None` advances the target's cursor.
    fn copy_read(
        client: &Client,
        target: Handle,
        offset: Option<u64>,
        buffer: &mut [u8],
        regular: bool,
    ) -> Result<usize, Errno> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let window = if regular {
            crate::chunk::window_len(buffer.len())
        } else {
            PROXY_CHUNK
        };
        let mut storage = vec![0u8; window + PAGE];
        let start = crate::chunk::alignment_offset(storage.as_ptr() as usize);
        let scratch = &mut storage[start..start + window];
        let result = crate::chunk::copy_chunks(buffer, scratch, |done, chunk| match offset {
            Some(base) => {
                let position = base.checked_add(done as u64).ok_or(Errno::EOVERFLOW)?;
                client.pread(target, position, chunk)
            }
            None => client.read(target, 0, chunk),
        });
        match result {
            Ok(count) => Ok(count),
            Err(crate::chunk::ChunkError::Io(error)) => Err(error),
            Err(crate::chunk::ChunkError::Overrun) => Err(Errno::EPROTO),
        }
    }

    /// Forward a write through a local buffer; see [`copy_read`].
    fn copy_write(
        client: &Client,
        target: Handle,
        offset: Option<u64>,
        buffer: &[u8],
        regular: bool,
    ) -> Result<usize, Errno> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let window = if regular {
            crate::chunk::window_len(buffer.len())
        } else {
            PROXY_CHUNK
        };
        let mut storage = vec![0u8; window + PAGE];
        let start = crate::chunk::alignment_offset(storage.as_ptr() as usize);
        let scratch = &mut storage[start..start + window];
        let result = crate::chunk::copy_write_chunks(buffer, scratch, |done, chunk| match offset {
            Some(base) => {
                let position = base.checked_add(done as u64).ok_or(Errno::EOVERFLOW)?;
                client.pwrite(target, position, chunk)
            }
            None => client.write(target, 0, chunk),
        });
        match result {
            Ok(count) => Ok(count),
            Err(crate::chunk::ChunkError::Io(error)) => Err(error),
            Err(crate::chunk::ChunkError::Overrun) => Err(Errno::EPROTO),
        }
    }

    /// Forward a small control reply through a local buffer.
    ///
    /// A server capture (`vfsd`'s own response buffer) cannot be captured again
    /// for the target server, so the target writes into this stack scratch and
    /// `vfsd` copies the bytes into the waiting client buffer.
    fn proxy_call(
        client: &Client,
        target: Handle,
        request: &CallRequest<'_>,
        response: &mut [u8],
    ) -> Result<usize, Errno> {
        let mut scratch = [0u8; MAX_PATH + 64];
        let capacity = response.len().min(scratch.len());
        let written = call_typed_big(client, target, request, &mut scratch[..capacity])?;
        if written > response.len() {
            return Err(Errno::E2BIG);
        }
        response[..written].copy_from_slice(&scratch[..written]);
        Ok(written)
    }

    /// Encode and send a control request that may carry two full-length paths.
    ///
    /// `raven_scheme::Client::call_typed` stages every request in a 640-byte buffer, which cannot
    /// hold a path anywhere near `PATH_MAX`. Encode into a buffer sized for the protocol instead.
    fn call_typed_big(
        client: &Client,
        target: Handle,
        request: &CallRequest<'_>,
        response: &mut [u8],
    ) -> Result<usize, Errno> {
        let mut bytes = vec![0u8; CALL_BUFFER];
        let length = request.encode(&mut bytes).map_err(|_| Errno::EINVAL)?;
        client.call(target, &bytes[..length], response)
    }

    fn rebuild_single<'a>(call: &Call<'a>, path: &'a [u8]) -> Result<Call<'a>, Errno> {
        Ok(match call {
            Call::Mkdir { mode, .. } => Call::Mkdir { mode: *mode, path },
            Call::Unlink { .. } => Call::Unlink { path },
            Call::Rmdir { .. } => Call::Rmdir { path },
            Call::Readlink { .. } => Call::Readlink { path },
            Call::Chmod { mode, .. } => Call::Chmod { mode: *mode, path },
            Call::Chown { uid, gid, .. } => Call::Chown {
                uid: *uid,
                gid: *gid,
                path,
            },
            Call::Lchown { uid, gid, .. } => Call::Lchown {
                uid: *uid,
                gid: *gid,
                path,
            },
            Call::Mkfifo { mode, .. } => Call::Mkfifo { mode: *mode, path },
            Call::Mknod { mode, dev, .. } => Call::Mknod {
                mode: *mode,
                dev: *dev,
                path,
            },
            Call::Utimens {
                atime,
                mtime,
                follow,
                ..
            } => Call::Utimens {
                path,
                atime: *atime,
                mtime: *mtime,
                follow: *follow,
            },
            Call::Lstat { .. } => Call::Lstat { path },
            Call::Symlink { target, .. } => Call::Symlink { path, target },
            _ => return Err(Errno::EINVAL),
        })
    }

    fn errno_from_status(status: i32) -> Errno {
        if (-4095..0).contains(&status) {
            Errno(u16::try_from(-status).unwrap_or(Errno::EIO.0))
        } else {
            Errno::EIO
        }
    }

    /// Decode a V1 `Status` reply body and reject a malformed length.
    fn decode_status(response: &[u8]) -> Result<(), Errno> {
        let bytes: [u8; 4] = response.try_into().map_err(|_| Errno::EPROTO)?;
        let status = i32::from_le_bytes(bytes);
        if status == 0 {
            Ok(())
        } else if (-4095..0).contains(&status) {
            Err(errno_from_status(status))
        } else {
            Err(Errno::EPROTO)
        }
    }

    /// The V1 FS opcode of a raw control request, when it is one of the fd-status extensions.
    ///
    /// The typed `CallRequest` decoder owns the shared opcode space; the two append operations
    /// are carried as exact V1 headers so a regular-file provider can own `O_APPEND` without a
    /// separate seek and write.
    fn raw_append_op(request: &[u8]) -> Option<u16> {
        if request.len() != CALL_HEADER_LEN {
            return None;
        }
        let version = u16::from_le_bytes([request[0], request[1]]);
        if version != raven_proto_fs::VERSION {
            return None;
        }
        let op = u16::from_le_bytes([request[2], request[3]]);
        matches!(op, OP_SET_APPEND | OP_GET_APPEND).then_some(op)
    }

    fn status(response: &mut [u8], result: Result<(), Errno>) -> HandlerResult<usize> {
        let status = match result {
            Ok(()) => 0,
            Err(error) => -(error.0 as i32),
        };
        CallResponse::Status(status)
            .encode(response)
            .map_err(|_| Errno::EPROTO.into())
    }

    impl Handler for VfsHandler {
        fn open_with(
            &mut self,
            path: &str,
            flags: OpenFlags,
            _mode: u32,
            ctx: &Ctx,
        ) -> HandlerResult<Opened> {
            if path == "__diag__" || path == "/__diag__" {
                self.dump_diag();
                return Err(Errno::EINVAL.into());
            }
            if path == "__refs__" || path == "/__refs__" {
                let opens = self.shared.opens.lock().len();
                let leases = self.shared.table.lock().lease_total();
                let counters = &self.shared.counters;
                let acquired = counters.ofd_acquired.load(Ordering::Acquire);
                let released = counters.ofd_released.load(Ordering::Acquire);
                let lease_acquired = counters.lease_acquired.load(Ordering::Acquire);
                let lease_released = counters.lease_released.load(Ordering::Acquire);
                println!(
                    "vfsd: refs opens={opens} leases={leases} acquired={acquired} released={released} lease_acquired={lease_acquired} lease_released={lease_released} live={}",
                    acquired.saturating_sub(released)
                );
                return Err(Errno::EINVAL.into());
            }
            if path == "__lanes__" || path == "/__lanes__" {
                let lanes = self.shared.lanes.lock();
                let waiting = lanes.reserved_waiting()
                    + (1..=raven_vfs_core::lanes::MAX_PROVIDER_LANES as u32)
                        .map(|id| lanes.ordinary_waiting(id) + lanes.page_waiting(id))
                        .sum::<usize>();
                let counters = &self.shared.counters;
                println!(
                    "vf08-vfsd: lanes submit={} admit={} complete={} reject={} pagein={} pageout={} joins={} waiting={}",
                    counters.submit.load(Ordering::Acquire),
                    counters.admit.load(Ordering::Acquire),
                    counters.complete.load(Ordering::Acquire),
                    counters.reject.load(Ordering::Acquire),
                    counters.page_in.load(Ordering::Acquire),
                    counters.page_out.load(Ordering::Acquire),
                    counters.join.load(Ordering::Acquire),
                    waiting,
                );
                return Err(Errno::EINVAL.into());
            }
            self.probe.record(ctx.trace_id, OPEN_OPCODE);
            let (path, requires_dir) = normalize_request_path(path)?;
            let directory = requires_dir || flags.directory();
            let target_flags = OpenFlags::from_wire(flags.to_wire() & !WIRE_OPEN_DIRECTORY)
                .map_err(|_| Errno::EINVAL)?;
            let mut path = path;
            let mut root = String::from("/");
            if let Ok(root_len) = usize::try_from(ctx.root_len)
                && root_len > 0
            {
                root = path.get(..root_len).ok_or(Errno::EINVAL)?.to_string();
            }
            let open_path = relative_to_root(&root, &path)?;
            let resolved = {
                let mut resolver = RootResolver {
                    shared: &self.shared,
                    creds: &ctx.credentials,
                };
                crate::walk::resolve(
                    &mut resolver,
                    root.as_bytes(),
                    root.as_bytes(),
                    open_path.as_bytes(),
                    !target_flags.nofollow(),
                    MAX_PATH,
                )?
            };
            path = core::str::from_utf8(&resolved)
                .map_err(|_| Errno::EINVAL)?
                .to_string();
            let (mount_id, suffix) = self.mount_of(path.as_bytes())?;
            let scheme = self.scheme_of(mount_id)?;
            let lane = self
                .shared
                .lanes
                .lock()
                .register(&scheme)
                .map_err(lane_errno)?;
            let suffix = core::str::from_utf8(&suffix).map_err(|_| Errno::EINVAL)?;
            let target_path = format!("{scheme}{suffix}");
            let open_stat =
                self.check_open(mount_id, suffix.as_bytes(), &ctx.credentials, target_flags)?;
            let regular = open_stat.is_none_or(|stat| stat.mode & S_IFMT == S_IFREG);
            let client = Client::new();
            if flags.create() {
                // The backing server applies the original caller's mode and owner at inode
                // creation; the request handle is the authority the kernel checks.
                ctx.delegate()?;
            }
            let target = client.open_flags(&target_path, target_flags)?;
            if open_stat.is_some_and(is_fifo) {
                // A FIFO opens as a kernel pipe end. Defer the typed attachment so the worker
                // sends it through `Completer::complete_opened` and releases the source handle
                // after SEND; the kernel clones the source, so the pipe's end count measures
                // client opens only.
                self.pending_open = Some((ctx.token, target));
                return Err(HandlerError::Defer(ctx.token));
            }
            if directory || path == "/" {
                let stat = match client.fstat(target) {
                    Ok(stat) => stat,
                    Err(error) => {
                        let _ = client.close(target);
                        return Err(error.into());
                    }
                };
                if stat.mode & S_IFMT != S_IFDIR {
                    let _ = client.close(target);
                    return Err(Errno::ENOTDIR.into());
                }
            }
            let target_handle = target.0;
            let path_for_trace = if self.trace {
                path.clone()
            } else {
                String::new()
            };
            let root_listing = path == "/";
            let mounts = if root_listing {
                self.shared
                    .table
                    .lock()
                    .mounts_below("/")
                    .into_iter()
                    .map(|mount| MountListing {
                        name: mount
                            .path
                            .strip_prefix('/')
                            .unwrap_or(&mount.path)
                            .to_string(),
                        kind: DT_DIR,
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let lease = match self.shared.table.lock().acquire_lease(mount_id) {
                Ok(lease) => lease,
                Err(error) => {
                    let _ = client.close(target);
                    return Err(error.into());
                }
            };
            let id = {
                let mut opens = self.shared.opens.lock();
                if opens.len() >= MAX_OPEN_FILES {
                    drop(opens);
                    let _ = self.shared.table.lock().release_lease(lease);
                    let _ = client.close(target);
                    return Err(Errno::EMFILE.into());
                }
                match opens.insert(
                    Proxy {
                        target,
                        lease,
                        root_listing,
                        regular,
                        target_path,
                        path,
                        root,
                        lane,
                        merged: None,
                        snapshot_len: 0,
                        mounts,
                    },
                    flags,
                ) {
                    Ok(id) => id,
                    Err(error) => {
                        drop(opens);
                        let _ = self.shared.table.lock().release_lease(lease);
                        let _ = client.close(target);
                        return Err(error.into());
                    }
                }
            };
            self.shared
                .counters
                .ofd_acquired
                .fetch_add(1, Ordering::AcqRel);
            self.shared
                .counters
                .lease_acquired
                .fetch_add(1, Ordering::AcqRel);
            if self.trace {
                println!(
                    "vfsd-trace: open id={id} path={} target={} trace={} req={}",
                    path_for_trace, target_handle, ctx.trace_id, ctx.request.0
                );
            }
            self.note_diag(1, u64::from(target_handle), 0, 0, ctx.request.0, true);
            Ok(Opened::File(id))
        }

        fn read(&mut self, file: u64, offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
            if offset != 0 {
                return Err(Errno::EINVAL.into());
            }
            let (target, root, regular) = {
                let opens = self.shared.opens.lock();
                let entry = opens.get(file).ok_or(Errno::EBADF)?;
                (
                    entry.file.target,
                    entry.file.root_listing,
                    entry.file.regular,
                )
            };
            if root {
                Ok(self.read_root(file, buffer)?)
            } else {
                Ok(copy_read(&Client::new(), target, None, buffer, regular)?)
            }
        }

        fn read_with(
            &mut self,
            file: u64,
            offset: u64,
            buffer: &mut [u8],
            ctx: &Ctx,
        ) -> HandlerResult<usize> {
            self.note_diag(
                2,
                file,
                offset,
                u64::try_from(buffer.len()).unwrap_or(0),
                ctx.request.0,
                true,
            );
            self.probe.record(ctx.trace_id, READ_OPCODE);
            if !self.trace {
                return self.read(file, offset, buffer);
            }
            let target = {
                let opens = self.shared.opens.lock();
                opens.get(file).map_or(0, |entry| entry.file.target.0)
            };
            println!(
                "vfsd-trace: read file={file} target={target} off={offset} len={} ptr={:p} head={:?} trace={} req={}",
                buffer.len(),
                buffer.as_ptr(),
                head(buffer),
                ctx.trace_id,
                ctx.request.0
            );
            let result = self.read(file, offset, buffer);
            match &result {
                Ok(bytes) => println!(
                    "vfsd-trace: read-reply file={file} target={target} bytes={bytes} head={:?}",
                    head(buffer)
                ),
                Err(HandlerError::Errno(error)) => println!(
                    "vfsd-trace: read-reply file={file} target={target} errno={}",
                    error.description()
                ),
                Err(HandlerError::Defer(token)) => {
                    println!("vfsd-trace: read-reply file={file} target={target} defer={token}")
                }
            }
            result
        }

        fn write(&mut self, file: u64, offset: u64, buffer: &[u8]) -> HandlerResult<usize> {
            if offset != 0 {
                return Err(Errno::EINVAL.into());
            }
            let (target, regular) = {
                let opens = self.shared.opens.lock();
                let entry = opens.get(file).ok_or(Errno::EBADF)?;
                (entry.file.target, entry.file.regular)
            };
            Ok(copy_write(&Client::new(), target, None, buffer, regular)?)
        }

        fn write_with(
            &mut self,
            file: u64,
            offset: u64,
            buffer: &[u8],
            ctx: &Ctx,
        ) -> HandlerResult<usize> {
            self.note_diag(
                3,
                file,
                offset,
                u64::try_from(buffer.len()).unwrap_or(0),
                ctx.request.0,
                true,
            );
            if !self.trace {
                return self.write(file, offset, buffer);
            }
            let target = {
                let opens = self.shared.opens.lock();
                opens.get(file).map_or(0, |entry| entry.file.target.0)
            };
            println!(
                "vfsd-trace: write file={file} target={target} off={offset} len={} ptr={:p} head={:?} trace={} req={}",
                buffer.len(),
                buffer.as_ptr(),
                head(buffer),
                ctx.trace_id,
                ctx.request.0
            );
            let result = self.write(file, offset, buffer);
            match &result {
                Ok(bytes) => println!(
                    "vfsd-trace: write-reply file={file} target={target} bytes={bytes} head={:?}",
                    head(buffer)
                ),
                Err(HandlerError::Errno(error)) => println!(
                    "vfsd-trace: write-reply file={file} target={target} errno={}",
                    error.description()
                ),
                Err(HandlerError::Defer(token)) => {
                    println!("vfsd-trace: write-reply file={file} target={target} defer={token}")
                }
            }
            result
        }

        fn pread(&mut self, file: u64, offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
            let (target, root, regular) = {
                let opens = self.shared.opens.lock();
                let entry = opens.get(file).ok_or(Errno::EBADF)?;
                (
                    entry.file.target,
                    entry.file.root_listing,
                    entry.file.regular,
                )
            };
            if root {
                Ok(self.root_explicit(file, offset, buffer)?)
            } else {
                Ok(copy_read(
                    &Client::new(),
                    target,
                    Some(offset),
                    buffer,
                    regular,
                )?)
            }
        }

        fn pread_with(
            &mut self,
            file: u64,
            offset: u64,
            buffer: &mut [u8],
            ctx: &Ctx,
        ) -> HandlerResult<usize> {
            self.probe.record(ctx.trace_id, READ_OPCODE);
            self.pread(file, offset, buffer)
        }

        fn pwrite(&mut self, file: u64, offset: u64, buffer: &[u8]) -> HandlerResult<usize> {
            let (target, root, regular) = {
                let opens = self.shared.opens.lock();
                let entry = opens.get(file).ok_or(Errno::EBADF)?;
                (
                    entry.file.target,
                    entry.file.root_listing,
                    entry.file.regular,
                )
            };
            if root {
                return Err(Errno::EISDIR.into());
            }
            Ok(copy_write(
                &Client::new(),
                target,
                Some(offset),
                buffer,
                regular,
            )?)
        }

        fn seek(&mut self, file: u64, offset: i64, whence: u32) -> HandlerResult<u64> {
            let (target, root) = {
                let opens = self.shared.opens.lock();
                let entry = opens.get(file).ok_or(Errno::EBADF)?;
                (entry.file.target, entry.file.root_listing)
            };
            if !root {
                return Ok(Client::new().seek(target, offset, whence)?);
            }
            self.ensure_root(file)?;
            let mut opens = self.shared.opens.lock();
            let (cursor, size) = {
                let entry = opens.get(file).ok_or(Errno::EBADF)?;
                (
                    entry.cursor(),
                    entry
                        .file
                        .merged
                        .as_ref()
                        .map_or(0, |packed| packed.len() as u64),
                )
            };
            let base = match whence {
                0 => 0,
                1 => cursor,
                2 => size,
                _ => return Err(Errno::EINVAL.into()),
            };
            let target = i128::from(base)
                .checked_add(i128::from(offset))
                .ok_or(Errno::EINVAL)?;
            if target < 0 || target > u64::MAX as i128 {
                return Err(Errno::EINVAL.into());
            }
            let new_offset = target as u64;
            if root {
                let boundary = {
                    let entry = opens.get(file).ok_or(Errno::EBADF)?;
                    let packed = entry.file.merged.as_ref().ok_or(Errno::EIO)?;
                    usize::try_from(new_offset)
                        .map(|offset| dirent_boundary(packed, offset))
                        .unwrap_or(false)
                };
                if !boundary {
                    return Err(Errno::EINVAL.into());
                }
            }
            opens
                .get_mut(file)
                .ok_or(Errno::EBADF)?
                .set_cursor(new_offset);
            Ok(new_offset)
        }

        fn close(&mut self, file: u64) -> HandlerResult<()> {
            let proxy = self.shared.opens.lock().close(file)?;
            if let Some(proxy) = proxy {
                let _ = self.shared.table.lock().release_lease(proxy.lease);
                self.shared.snapshots.lock().release(proxy.snapshot_len);
                self.shared
                    .counters
                    .ofd_released
                    .fetch_add(1, Ordering::AcqRel);
                self.shared
                    .counters
                    .lease_released
                    .fetch_add(1, Ordering::AcqRel);
                let target = proxy.target;
                let _ = Client::new().close(target);
                // FreeBSD `vn_mmap`: the mapping owns the vnode reference and vm_object, so the
                // source descriptor close retires no pager. The hook still releases anything a
                // future retirement rule returns for this source.
                let retired = self.shared.pagers.lock().source_closed(file, target.0);
                for region in retired {
                    let _ = Client::new().close(Handle(region.target));
                    let _ = raven_rt::sys::handle_close(Handle(region.object));
                }
            }
            Ok(())
        }

        fn dup(&mut self, file: u64) -> HandlerResult<u64> {
            Ok(self.shared.opens.lock().dup(file)?)
        }

        fn fstat(&mut self, file: u64) -> HandlerResult<Stat> {
            let target = self
                .shared
                .opens
                .lock()
                .get(file)
                .ok_or(Errno::EBADF)?
                .file
                .target;
            Ok(Client::new().fstat(target)?)
        }

        fn call(&mut self, file: u64, request: &[u8], response: &mut [u8]) -> HandlerResult<usize> {
            self.call_checked(file, request, response, &Credentials::ROOT, None)
        }

        fn call_with(
            &mut self,
            file: u64,
            request: &[u8],
            response: &mut [u8],
            ctx: &Ctx,
        ) -> HandlerResult<CallReply> {
            if raw_append_op(request).is_some() {
                return Ok(CallReply::new(
                    self.forward_raw_file_op(file, request, response)?,
                ));
            }
            if let Ok(packet) = PagerPacket::decode(request) {
                return self.pager_call(packet);
            }
            let decoded = CallRequest::decode(request).map_err(|_| Errno::EPROTO)?;
            if let Call::Mmap {
                offset,
                len,
                shared,
            } = decoded.call
            {
                return self.mmap_call(file, offset, len, shared);
            }
            let written =
                self.call_checked(file, request, response, &ctx.credentials, Some(ctx.request))?;
            Ok(CallReply::new(written))
        }
    }

    impl VfsHandler {
        /// Retire the pager keys for one backing object after a shrinking truncate.
        ///
        /// A shrink invalidates the pages past the new length. Only this identity's pager keys
        /// are dropped; the client's existing mappings keep the object alive until they unmap it.
        fn retire_pagers(&mut self, ino: u64) {
            let retired = self.shared.pagers.lock().retire_identity(ino);
            for region in retired {
                let _ = Client::new().close(Handle(region.target));
                let _ = raven_rt::sys::handle_close(Handle(region.object));
            }
        }

        /// Forward one raw fd-status operation to a regular-file provider.
        ///
        /// The broker owns no per-fd flags: the provider's open description is the one that
        /// `DUP` shares and that a write consults, so the operation is forwarded unchanged.
        fn forward_raw_file_op(
            &mut self,
            file: u64,
            request: &[u8],
            response: &mut [u8],
        ) -> HandlerResult<usize> {
            let (target, regular) = {
                let opens = self.shared.opens.lock();
                let entry = opens.get(file).ok_or(Errno::EBADF)?;
                (entry.file.target, entry.file.regular)
            };
            if !regular {
                return Err(Errno::EOPNOTSUPP.into());
            }
            let mut scratch = [0u8; 16];
            let count = Client::new().call(target, request, &mut scratch)?;
            if count > response.len() {
                return Err(Errno::E2BIG.into());
            }
            response[..count].copy_from_slice(&scratch[..count]);
            Ok(count)
        }

        /// Flush every distinct writable provider once, in stable mount-id order.
        ///
        /// A read-only mount is registered by its refused writable open, so it is not a sync
        /// failure. Non-storage device lanes are skipped by their node type. The first real
        /// failure is preserved while the remaining providers are still attempted.
        fn sync_mounts(&mut self) -> Result<(), Errno> {
            let schemes = {
                let table = self.shared.table.lock();
                let mut unique: Vec<String> = Vec::new();
                for mount in table.mounts() {
                    if !unique.iter().any(|scheme| scheme == &mount.scheme) {
                        unique.push(mount.scheme.clone());
                    }
                }
                unique
            };
            let client = Client::new();
            let mut first: Option<Errno> = None;
            for scheme in schemes {
                let root = match self.sync_roots.get(&scheme).copied() {
                    Some(handle) => handle,
                    None => match client.open(&scheme, READ) {
                        Ok(handle) => {
                            if let Ok(stat) = client.fstat(handle)
                                && stat.mode & S_IFMT != S_IFDIR
                                && stat.mode & S_IFMT != S_IFREG
                            {
                                let _ = client.close(handle);
                                continue;
                            }
                            self.sync_roots.insert(scheme.clone(), handle);
                            handle
                        }
                        Err(Errno::EROFS) => continue,
                        Err(error) => {
                            if first.is_none() {
                                first = Some(error);
                            }
                            continue;
                        }
                    },
                };
                let mut scratch = [0u8; 8];
                match call_typed_big(&client, root, &CallRequest::new(Call::Sync), &mut scratch) {
                    Ok(count) => {
                        if let Err(error) = decode_status(&scratch[..count])
                            && !matches!(error, Errno::EROFS | Errno::ENOSYS)
                            && first.is_none()
                        {
                            first = Some(error);
                        }
                    }
                    Err(Errno::EROFS | Errno::ENOSYS) => {}
                    Err(error) => {
                        if first.is_none() {
                            first = Some(error);
                        }
                    }
                }
            }
            match first {
                Some(error) => Err(error),
                None => Ok(()),
            }
        }

        fn call_checked(
            &mut self,
            file: u64,
            request: &[u8],
            response: &mut [u8],
            creds: &Credentials,
            request_handle: Option<Handle>,
        ) -> HandlerResult<usize> {
            let (target, base, root) = {
                let opens = self.shared.opens.lock();
                let entry = opens.get(file).ok_or(Errno::EBADF)?;
                (
                    entry.file.target,
                    entry.file.path.clone(),
                    entry.file.root.clone(),
                )
            };
            if raw_append_op(request).is_some() {
                return self.forward_raw_file_op(file, request, response);
            }
            let decoded = CallRequest::decode(request).map_err(|_| Errno::EPROTO)?;
            match decoded.call {
                Call::Mount { path, scheme } => {
                    if !creds.is_root() {
                        return Err(Errno::EPERM.into());
                    }
                    let path = bytes_to_string(path)?;
                    let path = normalized(&path)?;
                    let scheme = bytes_to_string(scheme)?;
                    if scheme == "file:" || scheme == "vfs:" {
                        return Err(Errno::EDEADLK.into());
                    }
                    let before = self.shared.mount_generation();
                    {
                        let mut table = self.shared.table.lock();
                        if path == "/" {
                            // K176: a mount at `/` is the live root pivot. Open files keep their
                            // targets; the replacement table keeps /dev, /tmp and every other
                            // non-root mount.
                            let replacement = crate::pivot::pivot_root(&table, &scheme)?;
                            *table = replacement;
                        } else {
                            table.mount(&path, &scheme)?;
                        }
                    }
                    self.bump_mounts();
                    if self.trace {
                        println!(
                            "vfsd-trace: mount path={path} scheme={scheme} gen={before} result=true"
                        );
                        println!(
                            "vfsd-trace: mount-bump gen={}",
                            self.shared.mount_generation()
                        );
                    }
                    status(response, Ok(()))
                }
                Call::Umount { path } => {
                    if !creds.is_root() {
                        return Err(Errno::EPERM.into());
                    }
                    let path = bytes_to_string(path)?;
                    let path = normalized(&path)?;
                    let before = self.shared.mount_generation();
                    let result = { self.shared.table.lock().umount(&path) };
                    if self.trace {
                        println!(
                            "vfsd-trace: umount path={path} gen={before} result={}",
                            result.is_ok()
                        );
                    }
                    result?;
                    self.bump_mounts();
                    if self.trace {
                        println!(
                            "vfsd-trace: umount-bump gen={}",
                            self.shared.mount_generation()
                        );
                    }
                    status(response, Ok(()))
                }
                Call::Sync => {
                    let root_listing = {
                        let opens = self.shared.opens.lock();
                        opens.get(file).ok_or(Errno::EBADF)?.file.root_listing
                    };
                    if root_listing {
                        self.sync_mounts()?;
                        status(response, Ok(()))
                    } else {
                        Ok(proxy_call(&Client::new(), target, &decoded, response)?)
                    }
                }
                Call::Statfs => match proxy_call(&Client::new(), target, &decoded, response) {
                    Ok(written) => Ok(written),
                    Err(Errno::ENOSYS) => {
                        // Device schemes such as null:, zero: and rand: do not account for
                        // blocks or inodes. Report zero capacity instead of resolving another
                        // mount (previously `/`/initfs) and inheriting its 41 MiB numbers.
                        let statfs = StatFs::default();
                        Ok(CallResponse::StatFs { status: 0, statfs }
                            .encode(response)
                            .map_err(|_| HandlerError::Errno(Errno::EPROTO))?)
                    }
                    Err(error) => Err(error.into()),
                },
                Call::Truncate { size } => {
                    let stat = Client::new().fstat(target)?;
                    if !creds.permitted(
                        (stat.mode & 0o7777) as u16,
                        stat.uid,
                        stat.gid,
                        ACCESS_WRITE,
                    ) {
                        return Err(Errno::EACCES.into());
                    }
                    let result = proxy_call(&Client::new(), target, &decoded, response)?;
                    // A shrink invalidates the pages past the new length. Retire the pager keys
                    // created from this open; the client's mappings keep the object alive until
                    // it unmaps/closes it. A grow or same-size truncate keeps the keys.
                    if size < stat.size {
                        self.retire_pagers(stat.ino);
                    }
                    Ok(result)
                }
                Call::Fchown { .. } => Ok(proxy_call(&Client::new(), target, &decoded, response)?),
                Call::Fallocate { .. } => {
                    let stat = Client::new().fstat(target)?;
                    if !creds.permitted(
                        (stat.mode & 0o7777) as u16,
                        stat.uid,
                        stat.gid,
                        ACCESS_WRITE,
                    ) {
                        return Err(Errno::EACCES.into());
                    }
                    Ok(proxy_call(&Client::new(), target, &decoded, response)?)
                }
                Call::Statvfs => Ok(proxy_call(&Client::new(), target, &decoded, response)?),
                Call::Link { path, target } => {
                    let path = self.call_path(&root, &base, path, false, creds)?;
                    // FreeBSD `sys_link` passes AT_SYMLINK_FOLLOW for the source name.
                    let target = self.call_path(&root, &base, target, true, creds)?;
                    Ok(self.forward_link(&path, &target, response, creds)?)
                }
                Call::Rename { from, to } => {
                    let from = self.call_path(&root, &base, from, false, creds)?;
                    let to = self.call_path(&root, &base, to, false, creds)?;
                    Ok(self.forward_rename(&from, &to, response, creds)?)
                }
                Call::Access { mode, path } => {
                    let path = self.call_path(&root, &base, path, true, creds)?;
                    let (mount_id, suffix) = self.mount_of(&path)?;
                    self.check_traverse(mount_id, &suffix, creds)?;
                    let stat = stat_in(&self.shared, mount_id, &suffix)?;
                    let allowed = creds.permitted(
                        (stat.mode & 0o7777) as u16,
                        stat.uid,
                        stat.gid,
                        mode as u16,
                    );
                    status(response, if allowed { Ok(()) } else { Err(Errno::EACCES) })
                }
                Call::Mkdir { .. }
                | Call::Unlink { .. }
                | Call::Rmdir { .. }
                | Call::Symlink { .. }
                | Call::Readlink { .. }
                | Call::Chmod { .. }
                | Call::Chown { .. }
                | Call::Lchown { .. }
                | Call::Mkfifo { .. }
                | Call::Mknod { .. }
                | Call::Utimens { .. }
                | Call::Lstat { .. } => Ok(self.forward_one(
                    decoded.call,
                    &base,
                    &root,
                    response,
                    creds,
                    request_handle,
                )?),
                Call::Mmap { .. } => status(response, Err(Errno::EINVAL)),
            }
        }
    }

    fn wait_scheme(scheme: &str) -> Result<(), Errno> {
        let client = Client::new();
        let mut attempt = 0usize;
        while attempt < RETRIES {
            match client.open(scheme, READ) {
                Ok(handle) => {
                    let _ = client.close(handle);
                    return Ok(());
                }
                Err(Errno::ENOENT) => {
                    let _ = raven_rt::nanosleep(RETRY_NS);
                    attempt += 1;
                }
                Err(error) => return Err(error),
            }
        }
        Err(Errno::ETIMEDOUT)
    }

    fn load_mounts() -> Result<Vec<(String, String)>, Errno> {
        match raven_rt::fs::read_to_vec("initfs:/etc/mounts") {
            Ok(data) => {
                let text = core::str::from_utf8(&data).map_err(|_| Errno::EINVAL)?;
                parse_mounts(text)
            }
            Err(Errno::ENOENT) => Ok(DEFAULT_MOUNTS
                .iter()
                .map(|(path, scheme)| (path.to_string(), scheme.to_string()))
                .collect()),
            Err(error) => Err(error),
        }
    }

    /// One classified request destination.
    struct Route {
        lane: u32,
        kind: LaneKind,
        page: Option<PageKey>,
    }

    fn ensure_runtime(id: u32, threads: &mut Vec<Thread>) -> Result<Arc<LaneRuntime>, Errno> {
        let mut context = CONTEXT.lock();
        let Some(context) = context.as_mut() else {
            return Err(Errno::EIO);
        };
        if let Some(lane) = context.lanes.get(&id) {
            return Ok(Arc::clone(lane));
        }
        let (wake_read, wake_write) = raven_rt::pipe::pipe()?;
        let lane = Arc::new(LaneRuntime {
            queue: Mutex::new(VecDeque::new()),
            wake_read,
            wake_write,
        });
        context.lanes.insert(id, Arc::clone(&lane));
        let thread = thread::spawn(lane_worker, id as usize, LANE_STACK)?;
        threads.push(thread);
        Ok(lane)
    }

    fn ensure_lane(
        shared: &Arc<Shared>,
        scheme: &str,
        threads: &mut Vec<Thread>,
    ) -> Result<Arc<LaneRuntime>, Errno> {
        let id = shared.lanes.lock().register(scheme).map_err(lane_errno)?;
        ensure_runtime(id, threads)
    }

    fn lane_by_id(id: u32, threads: &mut Vec<Thread>) -> Result<Arc<LaneRuntime>, Errno> {
        ensure_runtime(id, threads)
    }

    fn route_file(shared: &Arc<Shared>, file: u64, kind: LaneKind) -> Result<Route, Errno> {
        let lane = {
            let opens = shared.opens.lock();
            let entry = opens.get(file).ok_or(Errno::EBADF)?;
            entry.file.lane
        };
        Ok(Route {
            lane,
            kind,
            page: None,
        })
    }

    fn classify(shared: &Arc<Shared>, packet: &Packet) -> Result<Route, Errno> {
        match packet.packet.opcode {
            OPEN_OPCODE => {
                let path =
                    core::str::from_utf8(packet.packet.path_bytes()).map_err(|_| Errno::EINVAL)?;
                let (path, _) = normalize_request_path(path)?;
                let scheme = {
                    let table = shared.table.lock();
                    let (mount, _) = table.resolve(&path)?;
                    table.get(mount).ok_or(Errno::ENOENT)?.scheme.clone()
                };
                let lane = shared.lanes.lock().register(&scheme).map_err(lane_errno)?;
                Ok(Route {
                    lane,
                    kind: LaneKind::Ordinary,
                    page: None,
                })
            }
            CLOSE_OPCODE => route_file(shared, packet.packet.file_id, LaneKind::Retire),
            READ_OPCODE | WRITE_OPCODE | SEEK_OPCODE | FSTAT_OPCODE | DUP_OPCODE => {
                route_file(shared, packet.packet.file_id, LaneKind::Ordinary)
            }
            CALL_OPCODE => {
                let bytes = packet.request_bytes()?;
                if let Ok(pager) = PagerPacket::decode(bytes) {
                    let lane = shared
                        .pagers
                        .lock()
                        .get(pager.object)
                        .map(|region| region.lane)
                        .ok_or(Errno::EIO)?;
                    return Ok(Route {
                        lane,
                        kind: LaneKind::Page,
                        page: Some(PageKey {
                            object: pager.object,
                            offset: pager.offset,
                            kind: pager.kind,
                        }),
                    });
                }
                let decoded = CallRequest::decode(bytes).map_err(|_| Errno::EPROTO)?;
                if matches!(
                    decoded.call,
                    Call::Mount { .. } | Call::Umount { .. } | Call::Sync
                ) {
                    return Ok(Route {
                        lane: CONTROL_LANE,
                        kind: LaneKind::Control,
                        page: None,
                    });
                }
                route_file(shared, packet.packet.file_id, LaneKind::Ordinary)
            }
            _ => Err(Errno::EPROTO),
        }
    }

    fn submit(
        shared: &Arc<Shared>,
        packet: Packet,
        threads: &mut Vec<Thread>,
    ) -> Result<(), Errno> {
        let route = classify(shared, &packet)?;
        shared.counters.submit.fetch_add(1, Ordering::AcqRel);
        let slot = if route.kind == LaneKind::Page {
            let key = route.page.ok_or(Errno::EIO)?;
            match shared.lanes.lock().admit_page(route.lane, key) {
                Ok(PageAdmit::Join(_)) => {
                    shared.counters.join.fetch_add(1, Ordering::AcqRel);
                    shared
                        .page_joiners
                        .lock()
                        .entry(key)
                        .or_default()
                        .push(packet);
                    return Ok(());
                }
                Ok(PageAdmit::Leader(slot)) => {
                    shared.counters.admit.fetch_add(1, Ordering::AcqRel);
                    slot
                }
                Err(error) => {
                    shared.counters.reject.fetch_add(1, Ordering::AcqRel);
                    return Err(lane_errno(error));
                }
            }
        } else {
            match shared.lanes.lock().admit(route.lane, route.kind) {
                Ok(slot) => {
                    shared.counters.admit.fetch_add(1, Ordering::AcqRel);
                    slot
                }
                Err(error) => {
                    shared.counters.reject.fetch_add(1, Ordering::AcqRel);
                    return Err(lane_errno(error));
                }
            }
        };
        let lane = lane_by_id(route.lane, threads)?;
        lane.queue.lock().push_back(Job {
            packet,
            slot,
            page: route.page,
        });
        raven_rt::sys::write(lane.wake_write, &[1])?;
        Ok(())
    }

    fn run_job(shared: &Arc<Shared>, dispatcher: &Dispatcher, handler: &mut VfsHandler, job: Job) {
        if let Some(key) = job.page {
            if key.kind == PAGE_IN {
                shared.counters.page_in.fetch_add(1, Ordering::AcqRel);
            } else if key.kind == PAGE_OUT {
                shared.counters.page_out.fetch_add(1, Ordering::AcqRel);
            }
            let pager = job
                .packet
                .request_bytes()
                .and_then(|bytes| PagerPacket::decode(bytes).map_err(|_| Errno::EPROTO));
            let result = match pager {
                Ok(pager) => match handler.pager_call(pager) {
                    Ok(reply) => Ok(reply.written),
                    Err(HandlerError::Errno(error)) => Err(error),
                    Err(HandlerError::Defer(_)) => Err(Errno::EAGAIN),
                },
                Err(error) => Err(error),
            };
            let _ = dispatcher.complete(job.packet, result);
            let joiners = shared.page_joiners.lock().remove(&key).unwrap_or_default();
            for joiner in joiners {
                let _ = dispatcher.complete(joiner, result);
            }
            let _ = shared.lanes.lock().finish(job.slot);
            let joiners = shared.page_joiners.lock().remove(&key).unwrap_or_default();
            for joiner in joiners {
                let _ = dispatcher.complete(joiner, result);
            }
            shared.counters.complete.fetch_add(1, Ordering::AcqRel);
            return;
        }
        let _ = dispatcher.dispatch(job.packet, handler);
        if let Some((token, target)) = handler.take_pending_open() {
            let _ =
                dispatcher
                    .completer()
                    .complete_opened(token, Opened::Attach(target), &[target]);
        }
        shared.counters.complete.fetch_add(1, Ordering::AcqRel);
        let _ = shared.lanes.lock().finish(job.slot);
    }

    fn lane_worker(arg: usize) {
        let Ok(id) = u32::try_from(arg) else {
            return;
        };
        let (shared, dispatcher, trace, lane) = {
            let context = CONTEXT.lock();
            let Some(context) = context.as_ref() else {
                return;
            };
            let Some(lane) = context.lanes.get(&id).cloned() else {
                return;
            };
            (
                Arc::clone(&context.shared),
                context.dispatcher.clone(),
                context.trace,
                lane,
            )
        };
        let mut handler = VfsHandler::new(shared.clone(), trace);
        loop {
            let mut wake = [0u8; 1];
            if raven_rt::sys::read(lane.wake_read, &mut wake).is_err() {
                continue;
            }
            loop {
                let job = lane.queue.lock().pop_front();
                let Some(job) = job else {
                    break;
                };
                run_job(&shared, &dispatcher, &mut handler, job);
                handler.close_pending();
            }
        }
    }

    fn main(args: raven_rt::Args) -> i32 {
        let trace = args.env_get("VFSD_TRACE").is_some();
        let mounts = match load_mounts() {
            Ok(mounts) => mounts,
            Err(_) => return 1,
        };
        let mut table = MountTable::new();
        for (path, scheme) in mounts {
            if let Err(error) = wait_scheme(&scheme) {
                if path == "/" {
                    println!("vfsd: root scheme {scheme} unavailable");
                    return 2;
                }
                println!("vfsd: skipped {path} on {scheme}: {}", error.description());
                continue;
            }
            match table.mount(&path, &scheme) {
                Ok(_) => println!("vfsd: mounted {path} on {scheme}"),
                Err(error) => println!(
                    "vfsd: cannot mount {path} on {scheme}: {}",
                    error.description()
                ),
            }
        }
        if table.resolve("/").is_err() {
            println!("vfsd: no root mount");
            return 3;
        }
        let mut server = match Server::register("file") {
            Ok(server) => server,
            Err(error) => {
                println!("vfsd: register: {}", error.description());
                return 4;
            }
        };
        let shared = Arc::new(Shared::new(table));
        let dispatcher = server.dispatcher();
        *CONTEXT.lock() = Some(WorkerContext {
            shared: Arc::clone(&shared),
            dispatcher: dispatcher.clone(),
            trace,
            lanes: BTreeMap::new(),
        });
        let mut threads = Vec::new();
        if let Err(error) = ensure_runtime(CONTROL_LANE, &mut threads) {
            println!("vfsd: control lane: {}", error.description());
            return 5;
        }
        let schemes = {
            let table = shared.table.lock();
            table
                .mounts()
                .map(|mount| mount.scheme.clone())
                .collect::<Vec<_>>()
        };
        for scheme in schemes {
            if let Err(error) = ensure_lane(&shared, &scheme, &mut threads) {
                println!("vfsd: lane {scheme}: {}", error.description());
                return 5;
            }
        }
        loop {
            let Some(packet) = server.poll(None) else {
                continue;
            };
            if let Err(error) = submit(&shared, packet, &mut threads) {
                let _ = dispatcher.reject(packet, error);
            }
        }
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
