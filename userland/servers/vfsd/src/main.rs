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
mod diagnostics;
#[cfg_attr(not(target_os = "none"), allow(dead_code))]
mod mount_walk;
#[cfg(target_os = "none")]
mod pinned;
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
    use raven_abi::types::{Handle, Rights};
    use raven_proto_fs::{
        ACCESS_EXEC, ACCESS_READ, ACCESS_WRITE, CALL_HEADER_LEN, Call, CallRequest, CallResponse,
        Credentials, DIRENT_ALIGN, DIRENT_HEADER_LEN, DT_DIR, FILE_MAP_LEN, FileMapRequest,
        MAX_PATH, OpenFlags, PROT_EXEC, PROT_MASK, PROT_WRITE, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG,
        Stat, StatFs, WIRE_OPEN_DIRECTORY,
    };
    use raven_rt::console_println;
    use raven_rt::entry;
    use raven_rt::sync::Mutex;
    use raven_rt::thread::{self, Thread};
    use raven_scheme::{
        CallReply, Client, Ctx, Dispatcher, Handler, HandlerError, HandlerResult, OpenTable,
        Opened, Packet, Server, SpinLock,
    };
    use raven_vfs_core::lanes::{LaneError, LaneKind, LaneSet, Slot};
    use raven_vfs_core::{
        DEFAULT_MOUNTS, MountId, MountLease, MountListing, MountTable, SnapshotBudget,
        dirent_boundary, merge_dir_listing, normalized, parse_mounts,
    };

    use crate::diagnostics::operation_trace;
    use crate::route::{
        component_prefixes, is_fifo, mount_suffix, parent_bytes, raw_append_op, relative_to_root,
    };

    entry!(main);

    const READ: u32 = 1;
    const RETRIES: usize = 500;
    const RETRY_NS: u64 = 10_000_000;
    /// Directory-page staging buffer; directory entries are small and stay at one page.
    /// Proxy read/write chunk. The client read size is the upper bound; a 64 KiB chunk removes
    /// the 4 KiB nested-call storm for large file reads without a 64 KiB stack array.
    const PROXY_CHUNK: usize = 64 * 1024;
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
        /// Mount id this description was opened under; released on the last close.
        mount: MountId,
        lease: Option<MountLease>,
        #[allow(dead_code)] // Kept for the open description's path identity.
        path: String,
        /// Exact opened path bytes; the base for a relative byte CALL and `OPEN_AT`.
        path_bytes: Vec<u8>,
        /// Provider reference of the opened directory when the pinned walker produced it.
        node_ref: Option<u64>,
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
        /// Bytes this snapshot holds in the broker aggregate budget.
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
        table: Arc<SpinLock<MountTable>>,
        opens: Mutex<OpenTable<Proxy>>,
        /// Aggregate budget for immutable merged-directory snapshots.
        snapshots: Mutex<SnapshotBudget>,
        generation: AtomicU32,
        lanes: Mutex<LaneSet>,
        pinned_roots: crate::pinned::RootCache,
        barrier: Option<Arc<crate::pinned::Barrier>>,
        held_proxy: AtomicU64,
        refs_seq: AtomicU32,
        diag: Mutex<DiagLog>,
        counters: Counters,
    }

    impl Shared {
        fn new(table: MountTable, barrier: Option<crate::pinned::Barrier>) -> Self {
            Self {
                table: Arc::new(SpinLock::new(table)),
                opens: Mutex::new(OpenTable::new()),
                snapshots: Mutex::new(SnapshotBudget::new()),
                generation: AtomicU32::new(1),
                lanes: Mutex::new(LaneSet::new()),
                pinned_roots: crate::pinned::RootCache::new(),
                barrier: barrier.map(Arc::new),
                held_proxy: AtomicU64::new(0),
                refs_seq: AtomicU32::new(0),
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
        table: crate::mount_walk::MountWalk,
        mount_generation: u32,
        sync_roots: BTreeMap<String, Handle>,
        pending_open: Option<(u64, Handle)>,
        probe: crate::trace::Probe,
        trace: bool,
        /// FIFO attachments are cloned into the client by `SEND`; the source handle is closed
        /// after that reply has gone out.
        pending_closes: Vec<Handle>,
        /// Cached provider root and mount control per mount id for the pinned walker.
        pinned_roots: crate::pinned::RootCache,
        /// Deterministic qtest barrier for the final-binding race.
        barrier: Option<Arc<crate::pinned::Barrier>>,
    }

    impl VfsHandler {
        fn new(shared: Arc<Shared>, trace: bool) -> Self {
            Self {
                table: crate::mount_walk::MountWalk::new(shared.table.clone()),
                pinned_roots: shared.pinned_roots.clone(),
                barrier: shared.barrier.clone(),
                mount_generation: shared.mount_generation(),
                shared,
                sync_roots: BTreeMap::new(),
                pending_open: None,
                probe: crate::trace::Probe::server(),
                trace,
                pending_closes: Vec::new(),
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
        /// Insert one proxy and count the OFD reference.
        fn track_open(&mut self, mut proxy: Proxy, flags: OpenFlags) -> Result<u64, Errno> {
            let result = (|| {
                proxy.lane = self
                    .shared
                    .lanes
                    .lock()
                    .register(&self.scheme_of(proxy.mount)?)
                    .map_err(lane_errno)?;
                let lease = self.shared.table.lock().acquire_lease(proxy.mount)?;
                proxy.lease = Some(lease);
                Ok(())
            })();
            if let Err(error) = result {
                let _ = Client::new().close(proxy.target);
                return Err(error);
            }
            // Reserve before moving the proxy: failed insertion must retire both resources.
            let mut opens = self.shared.opens.lock();
            if opens.len() >= MAX_OPEN_FILES {
                drop(opens);
                let _ = self
                    .shared
                    .table
                    .lock()
                    .release_lease(proxy.lease.take().unwrap());
                let _ = Client::new().close(proxy.target);
                return Err(Errno::EMFILE);
            }
            let target = proxy.target;
            let lease = proxy.lease;
            let result = opens.insert(proxy, flags);
            drop(opens);
            if result.is_err() {
                let _ = self.shared.table.lock().release_lease(lease.unwrap());
                let _ = Client::new().close(target);
            } else {
                self.shared
                    .counters
                    .ofd_acquired
                    .fetch_add(1, Ordering::AcqRel);
                self.shared
                    .counters
                    .lease_acquired
                    .fetch_add(1, Ordering::AcqRel);
            }
            result
        }

        /// Print the live OFD/lease/pin baseline.
        fn dump_refs(&mut self) {
            let counters = &self.shared.counters;
            let acquired = counters.ofd_acquired.load(Ordering::Acquire);
            let released = counters.ofd_released.load(Ordering::Acquire);
            console_println!(
                "vfsd: refs opens={} leases={} acquired={} released={} lease_acquired={} lease_released={} live={}",
                self.shared.opens.lock().len(),
                self.shared.table.lock().lease_total(),
                acquired,
                released,
                counters.lease_acquired.load(Ordering::Acquire),
                counters.lease_released.load(Ordering::Acquire),
                acquired.saturating_sub(released)
            );
            console_println!(
                "vfsd: refs seq={} opens={} leases={} roots={} held={} acquired={} released={} lease_acquired={} lease_released={} live={}",
                self.shared.refs_seq.fetch_add(1, Ordering::AcqRel) + 1,
                self.shared.opens.lock().len(),
                self.shared.table.lock().lease_total(),
                self.pinned_roots.len(),
                u8::from(self.shared.held_proxy.load(Ordering::Acquire) != 0),
                acquired,
                released,
                counters.lease_acquired.load(Ordering::Acquire),
                counters.lease_released.load(Ordering::Acquire),
                acquired.saturating_sub(released)
            );
        }

        /// Open a path under the process's pinned root anchor.
        fn open_under_root(
            &mut self,
            path: &[u8],
            flags: OpenFlags,
            mode: u32,
            ctx: &Ctx,
        ) -> HandlerResult<Opened> {
            let (root_mount, root_ref, root_path) = {
                let opens = self.shared.opens.lock();
                let entry = opens.get(ctx.root_proxy).ok_or(Errno::EBADF)?;
                (
                    entry.file.mount,
                    entry.file.node_ref.ok_or(Errno::ENOSYS)?,
                    entry.file.path_bytes.clone(),
                )
            };
            let (base_ref, base_mount) = if ctx.base_proxy != 0 && ctx.base_proxy != ctx.root_proxy
            {
                let opens = self.shared.opens.lock();
                let entry = opens.get(ctx.base_proxy).ok_or(Errno::EBADF)?;
                (entry.file.node_ref.ok_or(Errno::ENOSYS)?, entry.file.mount)
            } else {
                (root_ref, root_mount)
            };
            if base_mount != root_mount {
                return Err(Errno::EXDEV.into());
            }
            let relative = path.strip_prefix(b"/").unwrap_or(path);
            if relative.is_empty() || relative == b"." || relative == b"./" {
                // Opening the restricted root itself: duplicate the already-open provider OFD
                // into a fresh description instead of walking to a parent/name pair.
                if self.shared.opens.lock().len() >= MAX_OPEN_FILES {
                    return Err(Errno::EMFILE.into());
                }
                let target = self
                    .shared
                    .opens
                    .lock()
                    .get(ctx.root_proxy)
                    .ok_or(Errno::EBADF)?
                    .file
                    .target;
                let dup = raven_rt::handle_dup(target, Rights::READ)?;
                let text = String::from_utf8_lossy(&root_path).to_string();
                let id = self.track_open(
                    Proxy {
                        target: dup,
                        mount: root_mount,
                        lease: None,
                        lane: 0,
                        regular: false,
                        target_path: String::new(),
                        path: text.clone(),
                        path_bytes: root_path.clone(),
                        node_ref: Some(root_ref),
                        root_listing: false,
                        root: text,
                        merged: None,
                        snapshot_len: 0,
                        mounts: Vec::new(),
                    },
                    flags,
                )?;
                operation_trace(self.trace, || {
                    console_println!("vfsd: pinned-root-open path_len={}", root_path.len())
                });
                return Ok(Opened::File(id));
            }
            let requires_dir = path.ends_with(b"/") || flags.directory();
            let Some(open) = crate::pinned::open_under(
                &self.table,
                &mut self.pinned_roots,
                ctx.request,
                root_mount,
                root_ref,
                base_ref,
                path,
                flags,
                mode,
                requires_dir,
                true,
            )?
            else {
                return Err(Errno::EACCES.into());
            };
            if self.shared.opens.lock().len() >= MAX_OPEN_FILES {
                let _ = Client::new().close(open.target);
                return Err(Errno::EMFILE.into());
            }
            let relative = path.strip_prefix(b"/").unwrap_or(path);
            let mut global = root_path.clone();
            if !global.ends_with(b"/") {
                global.push(b'/');
            }
            global.extend_from_slice(relative);
            let text = String::from_utf8_lossy(&global).to_string();
            let root_text = String::from_utf8_lossy(&root_path).to_string();
            let id = self.track_open(
                Proxy {
                    target: open.target,
                    mount: open.mount,
                    lease: None,
                    lane: 0,
                    regular: Client::new()
                        .fstat(open.target)
                        .is_ok_and(|stat| stat.mode & S_IFMT == S_IFREG),
                    target_path: String::new(),
                    path: text,
                    path_bytes: global,
                    node_ref: Some(open.reference),
                    root_listing: false,
                    root: root_text,
                    merged: None,
                    snapshot_len: 0,
                    mounts: Vec::new(),
                },
                flags,
            )?;
            operation_trace(self.trace, || {
                console_println!(
                    "vfsd: pinned-root path_len={} children={} final=1",
                    relative.len(),
                    open.children
                )
            });
            Ok(Opened::File(id))
        }

        /// Provider byte-open fallback for a broker whose provider has no FsNode surface.
        fn open_byte_provider(
            &mut self,
            path: &[u8],
            flags: OpenFlags,
            mode: u32,
        ) -> HandlerResult<Opened> {
            let (mount, suffix) = mount_suffix(&self.table, path)?;
            let scheme = self.table.get(mount).ok_or(Errno::ENOENT)?.scheme.clone();
            let client = Client::new();
            let root = client.open(&scheme, READ)?;
            let target = match client.open_bytes(root, &suffix, u32::from(flags.to_wire()), mode) {
                Ok(target) => target,
                Err(error) => {
                    let _ = client.close(root);
                    return Err(error.into());
                }
            };
            let _ = client.close(root);
            if self.shared.opens.lock().len() >= MAX_OPEN_FILES {
                let _ = client.close(target);
                return Err(Errno::EMFILE.into());
            }
            let text = String::from_utf8_lossy(path).to_string();
            let id = self.track_open(
                Proxy {
                    target,
                    mount,
                    lease: None,
                    lane: 0,
                    regular: client
                        .fstat(target)
                        .is_ok_and(|stat| stat.mode & S_IFMT == S_IFREG),
                    target_path: String::new(),
                    path: text,
                    path_bytes: path.to_vec(),
                    node_ref: None,
                    root_listing: false,
                    root: String::from("/"),
                    merged: None,
                    snapshot_len: 0,
                    mounts: Vec::new(),
                },
                flags,
            )?;
            operation_trace(self.trace, || {
                console_println!("vfsd: byte-open path_len={} scheme={scheme}", path.len())
            });
            Ok(Opened::File(id))
        }

        fn open_byte_path(
            &mut self,
            path: &[u8],
            flags: OpenFlags,
            mode: u32,
            ctx: &Ctx,
        ) -> HandlerResult<Opened> {
            let requires_dir = path.ends_with(b"/") || flags.directory();
            let mut end = path.len();
            while end > 1 && path[end - 1] == b'/' {
                end -= 1;
            }
            let trimmed = &path[..end];
            if trimmed.is_empty() || !trimmed.starts_with(b"/") {
                return Err(Errno::EINVAL.into());
            }
            let Some(open) = crate::pinned::open(
                &self.table,
                &mut self.pinned_roots,
                ctx.request,
                trimmed,
                flags,
                mode,
                requires_dir,
            )?
            else {
                return self.open_byte_provider(trimmed, flags, mode);
            };
            if self.shared.opens.lock().len() >= MAX_OPEN_FILES {
                let _ = Client::new().close(open.target);
                return Err(Errno::EMFILE.into());
            }
            let text = String::from_utf8_lossy(trimmed).to_string();
            let id = self.track_open(
                Proxy {
                    target: open.target,
                    mount: open.mount,
                    lease: None,
                    lane: 0,
                    regular: Client::new()
                        .fstat(open.target)
                        .is_ok_and(|stat| stat.mode & S_IFMT == S_IFREG),
                    target_path: String::new(),
                    path: text,
                    path_bytes: trimmed.to_vec(),
                    node_ref: Some(open.reference),
                    root_listing: false,
                    root: String::from("/"),
                    merged: None,
                    snapshot_len: 0,
                    mounts: Vec::new(),
                },
                flags,
            )?;
            operation_trace(self.trace, || {
                console_println!(
                    "vfsd: pinned-bytes len={} children={} final=1",
                    trimmed.len(),
                    open.children
                )
            });
            Ok(Opened::File(id))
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
            console_println!("vfsd-diag: begin entries={}", diag.len.min(16));
            let start = diag.len.saturating_sub(16);
            for index in start..diag.len {
                if let Some(entry) = diag.entries[index % 16] {
                    console_println!(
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
            console_println!("vfsd-diag: end");
        }

        fn bump_mounts(&mut self) {
            self.reset_sync_roots();
            self.shared.bump_mounts();
            let view = self.shared.table.lock().clone();
            self.pinned_roots.retain(&view);
        }

        fn mount_of(&self, path: &[u8]) -> Result<(MountId, Vec<u8>), Errno> {
            let route = mount_suffix(&self.table, path)?;
            self.table.pin(route.0)?;
            Ok(route)
        }

        fn scheme_of(&self, mount: MountId) -> Result<String, Errno> {
            Ok(self.table.get(mount).ok_or(Errno::ENOENT)?.scheme.clone())
        }

        /// Bind procfs's caller-relative directory before a broker hop or a directory open.
        fn bind_proc_self(
            &self,
            mut path: Vec<u8>,
            request: Option<Handle>,
        ) -> Result<Vec<u8>, Errno> {
            if !path.split(|byte| *byte == b'/').any(|name| name == b"self") {
                return Ok(path);
            }
            let (id, suffix) = self.mount_of(&path)?;
            let mount = self.table.get(id).ok_or(Errno::ENOENT)?;
            if mount.scheme == "proc:" && (suffix == b"self" || suffix.starts_with(b"self/")) {
                let pid = raven_rt::observe::request_pid(request.ok_or(Errno::EINVAL)?)?;
                let start = path.len() - suffix.len();
                path.splice(start..start + b"self".len(), pid.to_string().bytes());
            }
            Ok(path)
        }

        fn check_traverse(
            &self,
            mount: MountId,
            suffix: &[u8],
            creds: &Credentials,
        ) -> Result<(), Errno> {
            for prefix in component_prefixes(suffix) {
                let stat = stat_in(&self.table, mount, prefix)?;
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
            let stat = stat_in(&self.table, mount, parent)?;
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
                match stat_in(&self.table, mount, suffix) {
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
            let stat = stat_in(&self.table, mount, suffix)?;
            check_stat_access(creds, stat, flags)?;
            Ok(Some(stat))
        }

        fn mmap_call(
            &mut self,
            file: u64,
            offset: u64,
            len: u64,
            shared: bool,
            prot: u32,
        ) -> HandlerResult<CallReply> {
            self.note_diag(4, file, offset, len, 0, true);
            if self.trace {
                let open = self.shared.opens.lock().get(file).is_some();
                console_println!(
                    "vfsd-trace: mmap file={file} offset={offset} len={len} shared={shared} prot={prot} open={}",
                    open
                );
            }
            let result = self.mmap_call_inner(file, offset, len, shared, prot);
            if self.trace {
                match &result {
                    Ok(_) => console_println!("vfsd-trace: mmap-reply file={file} ok"),
                    Err(HandlerError::Errno(error)) => console_println!(
                        "vfsd-trace: mmap-reply file={file} errno={}",
                        error.description()
                    ),
                    Err(HandlerError::Defer(token)) => {
                        console_println!("vfsd-trace: mmap-reply file={file} defer={token}")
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
            prot: u32,
        ) -> HandlerResult<CallReply> {
            let (target, root, writable, readable, _node_ref) = {
                let opens = self.shared.opens.lock();
                let entry = opens.get(file).ok_or(Errno::EBADF)?;
                (
                    entry.file.target,
                    entry.file.root_listing,
                    entry.flags.writable(),
                    entry.flags.readable(),
                    entry.file.node_ref,
                )
            };
            // A file mapping is a read capability on the backing, even for a private COW
            // view. A write-only or revoked description is EBADF before any lease.
            if !readable {
                return Err(Errno::EBADF.into());
            }
            if root {
                return Err(Errno::ENODEV.into());
            }
            if prot & !PROT_MASK != 0 {
                return Err(Errno::EINVAL.into());
            }
            // An executable file mapping is not admitted through the managed file lane.
            if prot & PROT_EXEC != 0 {
                return Err(Errno::EACCES.into());
            }
            // A shared writable request needs a writable backing open; a private writable view
            // is copy-on-write and needs no write access on the descriptor.
            if shared && prot & PROT_WRITE != 0 && !writable {
                return Err(Errno::EACCES.into());
            }
            if len == 0 || !offset.is_multiple_of(PAGE as u64) || !len.is_multiple_of(PAGE as u64) {
                return Err(Errno::EINVAL.into());
            }
            offset.checked_add(len).ok_or(Errno::EOVERFLOW)?;
            let stat = Client::new().fstat(target)?;
            // Only a regular file has pager-backed bytes. A directory, FIFO, socket or device
            // is not mappable through the managed file path.
            if stat.mode & S_IFMT != S_IFREG {
                return Err(Errno::ENODEV.into());
            }
            // R06: the provider owns the pages. vfsd relays the exact OP_FILE_MAP request to the
            // provider OFD; the provider returns one transferable grant on its live file backing.
            // The final reply installs only that grant in the client, never a broker pager.
            let map = FileMapRequest::new(offset, len, shared, prot);
            let mut encoded = [0u8; FILE_MAP_LEN];
            map.encode(&mut encoded).map_err(|_| Errno::EPROTO)?;
            let mut response = [0u8; 8];
            let written = Client::new().call(target, &encoded, &mut response)?;
            if written < 8 {
                return Err(Errno::EPROTO.into());
            }
            let grant = u32::from_le_bytes(
                response
                    .get(..4)
                    .ok_or(Errno::EPROTO)?
                    .try_into()
                    .map_err(|_| Errno::EPROTO)?,
            );
            let mask = u32::from_le_bytes(
                response
                    .get(4..8)
                    .ok_or(Errno::EPROTO)?
                    .try_into()
                    .map_err(|_| Errno::EPROTO)?,
            );
            let mut reply = CallReply::new(0);
            reply.attach(Handle(grant), mask & !Rights::TRANSFER.bits())?;
            Ok(reply)
        }

        fn build_root_listing(
            &self,
            target: Handle,
            mounts: &[MountListing],
        ) -> Result<Vec<u8>, Errno> {
            let client = Client::new();
            client.seek(target, 0, 0)?;
            let mut provider = Vec::new();
            loop {
                let mut buffer = [0u8; 4096];
                let length = client.read(target, 0, &mut buffer)?;
                if length == 0 {
                    break;
                }
                if provider.len().saturating_add(length) > 8 * 1024 * 1024 {
                    return Err(Errno::E2BIG);
                }
                provider.extend_from_slice(&buffer[..length]);
            }
            merge_dir_listing(&provider, mounts)
        }

        fn ensure_root(&mut self, file: u64) -> Result<(), Errno> {
            let (target, needs_build) = {
                let opens = self.shared.opens.lock();
                let entry = opens.get(file).ok_or(Errno::EBADF)?;
                (entry.file.target, entry.file.merged.is_none())
            };
            if needs_build {
                let mounts = {
                    let opens = self.shared.opens.lock();
                    let entry = opens.get(file).ok_or(Errno::EBADF)?;
                    entry.file.mounts.clone()
                };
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
                let Some(entry) = opens.get_mut(file) else {
                    self.shared.snapshots.lock().release(packed.len());
                    return Err(Errno::EBADF);
                };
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
            root: &[u8],
            base: &[u8],
            path: &[u8],
            follow: bool,
            creds: &Credentials,
            request: Option<Handle>,
        ) -> Result<Vec<u8>, Errno> {
            let mut resolver = RootResolver {
                table: &self.table,
                creds,
            };
            let path = crate::walk::resolve(&mut resolver, root, base, path, follow, MAX_PATH)?;
            self.bind_proc_self(path, request)
        }

        fn forward_one(
            &self,
            call: Call<'_>,
            base: &[u8],
            root: &[u8],
            response: &mut [u8],
            creds: &Credentials,
            request_handle: Option<Handle>,
        ) -> Result<usize, Errno> {
            let raw = single_path(&call).ok_or(Errno::EINVAL)?;
            let follow = match &call {
                Call::Unlink { .. } | Call::Rmdir { .. } => false,
                Call::Mkdir { .. }
                | Call::Symlink { .. }
                | Call::Readlink { .. }
                | Call::Lchown { .. }
                | Call::Mkfifo { .. }
                | Call::Mknod { .. }
                | Call::Lstat { .. } => false,
                Call::Utimens { follow, .. } => *follow,
                _ => true,
            };
            let path = self.call_path(root, base, raw, follow, creds, request_handle)?;
            let (mount_id, suffix) = self.mount_of(&path)?;
            let mut creating = false;
            match call {
                Call::Mkdir { .. } => {
                    self.check_parent(mount_id, &suffix, creds)?;
                    // FreeBSD `kern_mkdirat` resolves the new name with
                    // `CREATE|FAILIFEXISTS` before `VOP_MKDIR`, so an existing final
                    // component is EEXIST before the backing filesystem's read-only
                    // check. Forward only a genuinely new name.
                    if stat_in(&self.table, mount_id, &suffix).is_ok() {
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
                    let target = stat_in(&self.table, mount_id, &suffix)?;
                    if matches!(call, Call::Unlink { .. }) && target.mode & S_IFMT == S_IFDIR {
                        return Err(Errno::EPERM);
                    }
                    let parent = stat_in(&self.table, mount_id, parent_bytes(&suffix))?;
                    if !creds.sticky_delete_allowed((parent.mode & 0o7777) as u16, target.uid) {
                        return Err(Errno::EPERM);
                    }
                }
                Call::Readlink { .. } => {
                    self.check_traverse(mount_id, parent_bytes(&suffix), creds)?;
                }
                Call::Chmod { .. } => {
                    self.check_traverse(mount_id, parent_bytes(&suffix), creds)?;
                    let target = stat_in(&self.table, mount_id, &suffix)?;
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
            let metadata = matches!(
                &call,
                Call::Chown { .. }
                    | Call::Lchown { .. }
                    | Call::Utimens { .. }
                    | Call::Chmod { .. }
            );
            if (creating || metadata)
                && let Some(handle) = request_handle
            {
                // Immediately before the forwarded create/metadata call, so its packet carries
                // the authenticated client rather than vfsd.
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
            let target_stat = stat_in(&self.table, target_mount, &target_suffix)?;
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
            let source = stat_in(&self.table, mount_id, &suffix)?;
            let source_parent = stat_in(&self.table, mount_id, parent_bytes(&suffix))?;
            if !creds.sticky_delete_allowed((source_parent.mode & 0o7777) as u16, source.uid) {
                return Err(Errno::EPERM);
            }
            if let Ok(dest) = stat_in(&self.table, mount_id, &to_suffix) {
                let dest_parent = stat_in(&self.table, mount_id, parent_bytes(&to_suffix))?;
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
    fn stat_in(
        table: &crate::mount_walk::MountWalk,
        mount: MountId,
        suffix: &[u8],
    ) -> Result<Stat, Errno> {
        let scheme = table.get(mount).ok_or(Errno::ENOENT)?.scheme.clone();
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
    fn readlink_in(
        table: &crate::mount_walk::MountWalk,
        mount: MountId,
        suffix: &[u8],
    ) -> Result<Vec<u8>, Errno> {
        let scheme = table.get(mount).ok_or(Errno::ENOENT)?.scheme.clone();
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
        table: &'a crate::mount_walk::MountWalk,
        creds: &'a Credentials,
    }

    impl RootResolver<'_> {
        fn route(&self, path: &[u8]) -> Result<(MountId, Vec<u8>), Errno> {
            let route = mount_suffix(self.table, path)?;
            self.table.pin(route.0)?;
            Ok(route)
        }
    }

    impl crate::walk::Namespace for RootResolver<'_> {
        fn lstat(&mut self, path: &[u8]) -> Result<crate::walk::Kind, Errno> {
            let (mount, suffix) = self.route(path)?;
            let stat = stat_in(self.table, mount, &suffix)?;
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
            readlink_in(self.table, mount, &suffix)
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
    /// Prefetch a read-only file range into an anonymous memory object.
    ///
    /// The object is mapped into vfsd only long enough to copy the file bytes; the client then maps
    /// the object itself, so no per-page pager request is needed for this range.
    #[allow(dead_code)]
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
        fn open_bytes(
            &mut self,
            path: &[u8],
            flags: OpenFlags,
            mode: u32,
            ctx: &Ctx,
        ) -> HandlerResult<Opened> {
            if ctx.root_proxy != 0 {
                let (root_ref, root_path) = {
                    let opens = self.shared.opens.lock();
                    let entry = opens.get(ctx.root_proxy).ok_or(Errno::EBADF)?;
                    (entry.file.node_ref, entry.file.path_bytes.clone())
                };
                if root_ref.is_some() {
                    return self.open_under_root(path, flags, mode, ctx);
                }
                if root_path != b"/" {
                    return Err(Errno::ENOSYS.into());
                }
                // A chroot to the global root keeps the ordinary, already-confined path logic.
            }
            // A relative open from a pinned directory OFD starts at its provider reference, so a
            // rename after the base was opened does not make the child path stale.
            if ctx.base_proxy != 0 && !path.starts_with(b"/") {
                let (base_mount, base_ref, base_bytes, base_target, base_root) = {
                    let opens = self.shared.opens.lock();
                    let entry = opens.get(ctx.base_proxy).ok_or(Errno::EBADF)?;
                    (
                        entry.file.mount,
                        entry.file.node_ref,
                        entry.file.path_bytes.clone(),
                        entry.file.target,
                        entry.file.root.clone(),
                    )
                };
                let stat = Client::new().fstat(base_target)?;
                if stat.mode & S_IFMT != S_IFDIR {
                    return Err(Errno::ENOTDIR.into());
                }
                if let Some(base_ref) = base_ref {
                    let root_ref = self
                        .pinned_roots
                        .get(&base_mount)
                        .map(|root| root.root_ref)
                        .unwrap_or(0);
                    if root_ref != 0 {
                        let requires_dir = path.ends_with(b"/") || flags.directory();
                        if let Some(open) = crate::pinned::open_under(
                            &self.table,
                            &mut self.pinned_roots,
                            ctx.request,
                            base_mount,
                            root_ref,
                            base_ref,
                            path,
                            flags,
                            mode,
                            requires_dir,
                            false,
                        )? {
                            if self.shared.opens.lock().len() >= MAX_OPEN_FILES {
                                let _ = Client::new().close(open.target);
                                return Err(Errno::EMFILE.into());
                            }
                            let mut global = base_bytes;
                            if !global.ends_with(b"/") {
                                global.push(b'/');
                            }
                            global.extend_from_slice(path);
                            let text = String::from_utf8_lossy(&global).to_string();
                            let id = self.track_open(
                                Proxy {
                                    target: open.target,
                                    mount: open.mount,
                                    lease: None,
                                    lane: 0,
                                    regular: Client::new()
                                        .fstat(open.target)
                                        .is_ok_and(|stat| stat.mode & S_IFMT == S_IFREG),
                                    target_path: String::new(),
                                    path: text,
                                    path_bytes: global,
                                    node_ref: Some(open.reference),
                                    root_listing: false,
                                    root: base_root,
                                    merged: None,
                                    snapshot_len: 0,
                                    mounts: Vec::new(),
                                },
                                flags,
                            )?;
                            operation_trace(self.trace, || {
                                console_println!(
                                    "vfsd: pinned-dirfd path_len={} children={} final=1",
                                    path.len(),
                                    open.children
                                )
                            });
                            return Ok(Opened::File(id));
                        }
                    }
                }
            }
            let target = if ctx.base_proxy != 0 {
                let (base_target, base_bytes) = {
                    let opens = self.shared.opens.lock();
                    let entry = opens.get(ctx.base_proxy).ok_or(Errno::EBADF)?;
                    (entry.file.target, entry.file.path_bytes.clone())
                };
                let stat = Client::new().fstat(base_target)?;
                if stat.mode & S_IFMT != S_IFDIR {
                    return Err(Errno::ENOTDIR.into());
                }
                let mut combined = if path.starts_with(b"/") {
                    Vec::new()
                } else {
                    base_bytes
                };
                if !path.starts_with(b"/") && !combined.ends_with(b"/") {
                    combined.push(b'/');
                }
                combined.extend_from_slice(path);
                combined
            } else {
                path.to_vec()
            };
            if let Ok(text) = core::str::from_utf8(&target) {
                return self.open_with(text, flags, mode, ctx);
            }
            self.open_byte_path(&target, flags, mode, ctx)
        }

        fn open_with(
            &mut self,
            path: &str,
            flags: OpenFlags,
            mode: u32,
            ctx: &Ctx,
        ) -> HandlerResult<Opened> {
            if path == "__diag__" || path == "/__diag__" {
                self.dump_diag();
                return Err(Errno::EINVAL.into());
            }
            if path == "__refs__" || path == "/__refs__" {
                self.dump_refs();
                return Err(Errno::EINVAL.into());
            }
            if path == "__lanes__" || path == "/__lanes__" {
                let lanes = self.shared.lanes.lock();
                let waiting = lanes.reserved_waiting()
                    + (1..=raven_vfs_core::lanes::MAX_PROVIDER_LANES as u32)
                        .map(|id| lanes.ordinary_waiting(id) + lanes.page_waiting(id))
                        .sum::<usize>();
                let counters = &self.shared.counters;
                console_println!(
                    "vf08-vfsd: lanes submit={} admit={} complete={} reject={} pagein=0 pageout=0 joins=0 waiting={waiting}",
                    counters.submit.load(Ordering::Acquire),
                    counters.admit.load(Ordering::Acquire),
                    counters.complete.load(Ordering::Acquire),
                    counters.reject.load(Ordering::Acquire),
                );
                return Err(Errno::EINVAL.into());
            }
            self.probe.record(ctx.trace_id, OPEN_OPCODE);
            let requires_dir = path.ends_with('/') || flags.directory();
            let pinned_path = if path.len() > 1 {
                path.trim_end_matches('/')
            } else {
                path
            };
            if ctx.root_len == 0
                && path.starts_with('/')
                && let Some(open) = crate::pinned::open(
                    &self.table,
                    &mut self.pinned_roots,
                    ctx.request,
                    pinned_path.as_bytes(),
                    flags,
                    mode,
                    requires_dir,
                )?
            {
                if self.shared.opens.lock().len() >= MAX_OPEN_FILES {
                    let _ = Client::new().close(open.target);
                    return Err(Errno::EMFILE.into());
                }
                let mut held = false;
                if let Some(barrier) = &self.barrier
                    && barrier.path == pinned_path.as_bytes()
                    && barrier
                        .remaining
                        .load(core::sync::atomic::Ordering::Acquire)
                        > 0
                {
                    barrier
                        .remaining
                        .fetch_sub(1, core::sync::atomic::Ordering::AcqRel);
                    crate::pinned::barrier_wait(barrier)?;
                    held = true;
                }
                let id = self.track_open(
                    Proxy {
                        target: open.target,
                        mount: open.mount,
                        lease: None,
                        lane: 0,
                        regular: Client::new()
                            .fstat(open.target)
                            .is_ok_and(|stat| stat.mode & S_IFMT == S_IFREG),
                        target_path: String::new(),
                        root_listing: false,
                        path: path.to_string(),
                        path_bytes: path.as_bytes().to_vec(),
                        node_ref: Some(open.reference),
                        root: String::from("/"),
                        merged: None,
                        snapshot_len: 0,
                        mounts: Vec::new(),
                    },
                    flags,
                )?;
                if held {
                    self.shared.held_proxy.store(id, Ordering::Release);
                    console_println!("vfsd: held-open file={id}");
                }
                operation_trace(self.trace, || {
                    console_println!(
                        "vfsd: pinned path={} children={} final=1",
                        path,
                        open.children
                    )
                });
                return Ok(Opened::File(id));
            }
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
                    table: &self.table,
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
            let resolved = self.bind_proc_self(resolved, Some(ctx.request))?;
            path = String::from_utf8(resolved).map_err(|_| Errno::EINVAL)?;
            let (mount_id, suffix) = self.mount_of(path.as_bytes())?;
            let scheme = self.scheme_of(mount_id)?;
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
                self.table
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
            let id = self.track_open(
                Proxy {
                    target,
                    mount: mount_id,
                    lease: None,
                    lane: 0,
                    regular,
                    target_path,
                    root_listing,
                    path_bytes: path.as_bytes().to_vec(),
                    node_ref: None,
                    path,
                    root,
                    merged: None,
                    snapshot_len: 0,
                    mounts,
                },
                flags,
            )?;
            if self.trace {
                console_println!(
                    "vfsd-trace: open id={id} path={} target={} trace={} req={}",
                    path_for_trace,
                    target_handle,
                    ctx.trace_id,
                    ctx.request.0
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
            console_println!(
                "vfsd-trace: read file={file} target={target} off={offset} len={} ptr={:p} head={:?} trace={} req={}",
                buffer.len(),
                buffer.as_ptr(),
                head(buffer),
                ctx.trace_id,
                ctx.request.0
            );
            let result = self.read(file, offset, buffer);
            match &result {
                Ok(bytes) => console_println!(
                    "vfsd-trace: read-reply file={file} target={target} bytes={bytes} head={:?}",
                    head(buffer)
                ),
                Err(HandlerError::Errno(error)) => console_println!(
                    "vfsd-trace: read-reply file={file} target={target} errno={}",
                    error.description()
                ),
                Err(HandlerError::Defer(token)) => {
                    console_println!(
                        "vfsd-trace: read-reply file={file} target={target} defer={token}"
                    )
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
            console_println!(
                "vfsd-trace: write file={file} target={target} off={offset} len={} ptr={:p} head={:?} trace={} req={}",
                buffer.len(),
                buffer.as_ptr(),
                head(buffer),
                ctx.trace_id,
                ctx.request.0
            );
            let result = self.write(file, offset, buffer);
            match &result {
                Ok(bytes) => console_println!(
                    "vfsd-trace: write-reply file={file} target={target} bytes={bytes} head={:?}",
                    head(buffer)
                ),
                Err(HandlerError::Errno(error)) => console_println!(
                    "vfsd-trace: write-reply file={file} target={target} errno={}",
                    error.description()
                ),
                Err(HandlerError::Defer(token)) => {
                    console_println!(
                        "vfsd-trace: write-reply file={file} target={target} defer={token}"
                    )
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
                self.shared
                    .counters
                    .ofd_released
                    .fetch_add(1, Ordering::AcqRel);
                if self
                    .shared
                    .held_proxy
                    .compare_exchange(file, 0, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    console_println!("vfsd: cancelled-open file={file}");
                }
                self.shared
                    .table
                    .lock()
                    .release_lease(proxy.lease.ok_or(Errno::EIO)?)?;
                self.shared
                    .counters
                    .lease_released
                    .fetch_add(1, Ordering::AcqRel);
                self.shared.snapshots.lock().release(proxy.snapshot_len);
                let target = proxy.target;
                let _ = Client::new().close(target);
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
            self.call_checked(file, request, response, &Credentials::ROOT, None, 0)
        }

        fn call_with(
            &mut self,
            file: u64,
            request: &[u8],
            response: &mut [u8],
            ctx: &Ctx,
        ) -> HandlerResult<CallReply> {
            if file == 0 {
                // The provider owns the page lane; the broker has no pager route at file id zero.
                return Err(Errno::EBADF.into());
            }
            if request.len() == FILE_MAP_LEN
                && let Ok(map) = FileMapRequest::decode(request)
            {
                return self.mmap_call(file, map.offset, map.len, map.shared(), map.prot);
            }
            if raw_append_op(request).is_some() {
                return self
                    .forward_raw_file_op(file, request, response)
                    .map(CallReply::new);
            }
            let decoded = CallRequest::decode(request).map_err(|_| Errno::EPROTO)?;
            if let Call::Mmap { .. } = decoded.call {
                // Legacy opcode 23 is retired on the managed lane; native mmap/rtld use the
                // exact OP_FILE_MAP request. A previous raw caller receives ENOSYS.
                return Err(Errno::ENOSYS.into());
            }
            let written = self.call_checked(
                file,
                request,
                response,
                &ctx.credentials,
                Some(ctx.request),
                ctx.root_proxy,
            )?;
            Ok(CallReply::new(written))
        }
    }

    impl VfsHandler {
        /// Try a path CALL from the opened directory's provider reference.
        ///
        /// `base_proxy` is the directory description the CALL was sent to; a relative path is
        /// resolved from its provider reference, so a rename after it was opened does not make
        /// the call path stale. `Ok(None)` falls back to the legacy path resolution.
        #[allow(clippy::too_many_arguments)]
        fn try_base_pinned(
            &mut self,
            base_proxy: u64,
            path: &[u8],
            root_proxy: u64,
            request_handle: Option<Handle>,
            request: &[u8],
            response: &mut [u8],
            allow_missing: bool,
            follow: bool,
        ) -> HandlerResult<Option<usize>> {
            if base_proxy == 0 || path.starts_with(b"/") {
                return Ok(None);
            }
            let (mount, base_ref) = {
                let opens = self.shared.opens.lock();
                let entry = opens.get(base_proxy).ok_or(Errno::EBADF)?;
                (entry.file.mount, entry.file.node_ref)
            };
            let Some(base_ref) = base_ref else {
                return Ok(None);
            };
            let Some(handle) = request_handle else {
                return Ok(None);
            };
            let path_root = self.path_root(root_proxy)?;
            match crate::pinned::path_final_from_base(
                &self.table,
                &mut self.pinned_roots,
                handle,
                mount,
                base_ref,
                path,
                request,
                response,
                path_root,
                allow_missing,
                follow,
            ) {
                Ok(Some(written)) => {
                    operation_trace(self.trace, || {
                        console_println!("vfsd: path-final-base path_len={}", path.len())
                    });
                    Ok(Some(written))
                }
                Ok(None) => Ok(None),
                Err(Errno::ENOSYS) => Ok(None),
                Err(error) => Err(error.into()),
            }
        }

        /// Try a rename/link from the opened directory's provider reference.
        #[allow(clippy::too_many_arguments)]
        fn try_base_pinned_pair(
            &mut self,
            base_proxy: u64,
            first: &[u8],
            second: &[u8],
            root_proxy: u64,
            request_handle: Option<Handle>,
            request: &[u8],
            response: &mut [u8],
            second_is_target: bool,
        ) -> HandlerResult<Option<usize>> {
            if base_proxy == 0 || first.starts_with(b"/") || second.starts_with(b"/") {
                return Ok(None);
            }
            let (mount, base_ref) = {
                let opens = self.shared.opens.lock();
                let entry = opens.get(base_proxy).ok_or(Errno::EBADF)?;
                (entry.file.mount, entry.file.node_ref)
            };
            let Some(base_ref) = base_ref else {
                return Ok(None);
            };
            let Some(handle) = request_handle else {
                return Ok(None);
            };
            let path_root = self.path_root(root_proxy)?;
            match crate::pinned::path_final_pair_from_base(
                &self.table,
                &mut self.pinned_roots,
                handle,
                mount,
                base_ref,
                first,
                second,
                request,
                response,
                path_root,
                second_is_target,
            ) {
                Ok(Some(written)) => {
                    operation_trace(self.trace, || {
                        console_println!(
                            "vfsd: path-final-base pair first={} second={}",
                            first.len(),
                            second.len()
                        )
                    });
                    Ok(Some(written))
                }
                Ok(None) => Ok(None),
                Err(Errno::ENOSYS) => Ok(None),
                Err(error) => Err(error.into()),
            }
        }

        /// Provider reference of the restricted root, or `0` for an unrooted process.
        fn path_root(&self, root_proxy: u64) -> Result<u64, Errno> {
            if root_proxy == 0 {
                return Ok(0);
            }
            self.shared
                .opens
                .lock()
                .get(root_proxy)
                .and_then(|entry| entry.file.node_ref)
                .ok_or(Errno::EACCES)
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
            Ok(crate::route::forward_raw_call(
                request,
                response,
                |input, output| Client::new().call(target, input, output),
            )?)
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
            root_proxy: u64,
        ) -> HandlerResult<usize> {
            let (target, base, root) = {
                let opens = self.shared.opens.lock();
                let entry = opens.get(file).ok_or(Errno::EBADF)?;
                (
                    entry.file.target,
                    entry.file.path_bytes.clone(),
                    entry.file.root.clone(),
                )
            };
            if raw_append_op(request).is_some() {
                return self.forward_raw_file_op(file, request, response);
            }
            let decoded = CallRequest::decode(request).map_err(|_| Errno::EPROTO)?;
            match decoded.call {
                Call::Lstat { path } if path == b"__refs__" || path == b"/__refs__" => {
                    self.dump_refs();
                    Err(Errno::EINVAL.into())
                }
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
                        console_println!(
                            "vfsd-trace: mount path={path} scheme={scheme} gen={before} result=true"
                        );
                        console_println!(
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
                        console_println!(
                            "vfsd-trace: umount path={path} gen={before} result={}",
                            result.is_ok()
                        );
                    }
                    result?;
                    self.bump_mounts();
                    if self.trace {
                        console_println!(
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
                Call::Truncate { .. } => {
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
                    Ok(result)
                }
                Call::Fchown { .. } => {
                    // VF-10: the provider must see the client's authenticated IDs, not vfsd's.
                    if let Some(handle) = request_handle {
                        raven_scheme::server::delegate(handle)?;
                    }
                    Ok(proxy_call(&Client::new(), target, &decoded, response)?)
                }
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
                Call::Lstat { path } => {
                    if let Some(written) = self.try_base_pinned(
                        file,
                        path,
                        root_proxy,
                        request_handle,
                        request,
                        response,
                        false,
                        false,
                    )? {
                        return Ok(written);
                    }
                    let resolved =
                        self.call_path(root.as_bytes(), &base, path, false, creds, request_handle)?;
                    let path_root = self.path_root(root_proxy)?;
                    if let Some(handle) = request_handle {
                        match crate::pinned::path_final(
                            &self.table,
                            &mut self.pinned_roots,
                            handle,
                            &resolved,
                            request,
                            response,
                            path_root,
                            false,
                            false,
                            self.barrier.as_deref(),
                        )? {
                            Some(written) => {
                                operation_trace(self.trace, || {
                                    console_println!("vfsd: path-final path_len={}", resolved.len())
                                });
                                return Ok(written);
                            }
                            None if path_root != 0 => {
                                return status(response, Err(Errno::EACCES));
                            }
                            None => {}
                        }
                    }
                    Ok(self.forward_one(
                        decoded.call,
                        &base,
                        root.as_bytes(),
                        response,
                        creds,
                        request_handle,
                    )?)
                }
                Call::Link { path, target } => {
                    if let Some(written) = self.try_base_pinned_pair(
                        file,
                        path,
                        target,
                        root_proxy,
                        request_handle,
                        request,
                        response,
                        true,
                    )? {
                        return Ok(written);
                    }
                    let path =
                        self.call_path(root.as_bytes(), &base, path, false, creds, request_handle)?;
                    // FreeBSD `sys_link` passes AT_SYMLINK_FOLLOW for the source name.
                    let target = self.call_path(
                        root.as_bytes(),
                        &base,
                        target,
                        true,
                        creds,
                        request_handle,
                    )?;
                    let path_root = self.path_root(root_proxy)?;
                    if let Some(handle) = request_handle {
                        match crate::pinned::path_final_pair(
                            &self.table,
                            &mut self.pinned_roots,
                            handle,
                            &path,
                            &target,
                            request,
                            response,
                            true,
                            path_root,
                            false,
                            true,
                        ) {
                            Ok(Some(written)) => {
                                operation_trace(self.trace, || {
                                    console_println!("vfsd: path-final path_len={}", path.len())
                                });
                                return Ok(written);
                            }
                            Ok(None) if path_root != 0 => {
                                return status(response, Err(Errno::EACCES));
                            }
                            Ok(None) => {}
                            Err(error) => return Err(error.into()),
                        }
                    }
                    Ok(self.forward_link(&path, &target, response, creds)?)
                }
                Call::Rename { from, to } => {
                    if let Some(written) = self.try_base_pinned_pair(
                        file,
                        from,
                        to,
                        root_proxy,
                        request_handle,
                        request,
                        response,
                        false,
                    )? {
                        return Ok(written);
                    }
                    let from =
                        self.call_path(root.as_bytes(), &base, from, false, creds, request_handle)?;
                    let to =
                        self.call_path(root.as_bytes(), &base, to, false, creds, request_handle)?;
                    let path_root = self.path_root(root_proxy)?;
                    if let Some(handle) = request_handle {
                        match crate::pinned::path_final_pair(
                            &self.table,
                            &mut self.pinned_roots,
                            handle,
                            &from,
                            &to,
                            request,
                            response,
                            false,
                            path_root,
                            false,
                            false,
                        ) {
                            Ok(Some(written)) => {
                                operation_trace(self.trace, || {
                                    console_println!("vfsd: path-final path_len={}", from.len())
                                });
                                return Ok(written);
                            }
                            Ok(None) if path_root != 0 => {
                                return status(response, Err(Errno::EACCES));
                            }
                            Ok(None) => {}
                            Err(error) => return Err(error.into()),
                        }
                    }
                    Ok(self.forward_rename(&from, &to, response, creds)?)
                }
                Call::Access { mode, path } => {
                    if let Some(written) = self.try_base_pinned(
                        file,
                        path,
                        root_proxy,
                        request_handle,
                        request,
                        response,
                        false,
                        true,
                    )? {
                        return Ok(written);
                    }
                    let path =
                        self.call_path(root.as_bytes(), &base, path, true, creds, request_handle)?;
                    let path_root = self.path_root(root_proxy)?;
                    if let Some(handle) = request_handle {
                        match crate::pinned::path_final(
                            &self.table,
                            &mut self.pinned_roots,
                            handle,
                            &path,
                            request,
                            response,
                            path_root,
                            false,
                            true,
                            self.barrier.as_deref(),
                        ) {
                            Ok(Some(written)) => {
                                operation_trace(self.trace, || {
                                    console_println!("vfsd: path-final path_len={}", path.len())
                                });
                                return Ok(written);
                            }
                            Ok(None) if path_root != 0 => {
                                return status(response, Err(Errno::EACCES));
                            }
                            Ok(None) => {}
                            Err(error) => return Err(error.into()),
                        }
                    }
                    let (mount_id, suffix) = mount_suffix(&self.table, &path)?;
                    self.check_traverse(mount_id, &suffix, creds)?;
                    let stat = stat_in(&self.table, mount_id, &suffix)?;
                    let allowed = creds.permitted(
                        (stat.mode & 0o7777) as u16,
                        stat.uid,
                        stat.gid,
                        mode as u16,
                    );
                    status(response, if allowed { Ok(()) } else { Err(Errno::EACCES) })
                }
                Call::Unlink { path } | Call::Rmdir { path } => {
                    if let Some(written) = self.try_base_pinned(
                        file,
                        path,
                        root_proxy,
                        request_handle,
                        request,
                        response,
                        false,
                        false,
                    )? {
                        return Ok(written);
                    }
                    let resolved =
                        self.call_path(root.as_bytes(), &base, path, false, creds, request_handle)?;
                    let path_root = self.path_root(root_proxy)?;
                    if let Some(handle) = request_handle {
                        match crate::pinned::path_final(
                            &self.table,
                            &mut self.pinned_roots,
                            handle,
                            &resolved,
                            request,
                            response,
                            path_root,
                            false,
                            false,
                            self.barrier.as_deref(),
                        ) {
                            Ok(Some(written)) => {
                                operation_trace(self.trace, || {
                                    console_println!("vfsd: path-final path_len={}", resolved.len())
                                });
                                return Ok(written);
                            }
                            Ok(None) if path_root != 0 => {
                                return status(response, Err(Errno::EACCES));
                            }
                            Ok(None) => {}
                            Err(error) => return Err(error.into()),
                        }
                    }
                    Ok(self.forward_one(
                        decoded.call,
                        &base,
                        root.as_bytes(),
                        response,
                        creds,
                        request_handle,
                    )?)
                }
                Call::Chmod { path, .. }
                | Call::Chown { path, .. }
                | Call::Lchown { path, .. }
                | Call::Utimens { path, .. } => {
                    let follow = match decoded.call {
                        Call::Lchown { .. } => false,
                        Call::Utimens { follow, .. } => follow,
                        _ => true,
                    };
                    if let Some(written) = self.try_base_pinned(
                        file,
                        path,
                        root_proxy,
                        request_handle,
                        request,
                        response,
                        false,
                        follow,
                    )? {
                        return Ok(written);
                    }
                    let resolved = self.call_path(
                        root.as_bytes(),
                        &base,
                        path,
                        follow,
                        creds,
                        request_handle,
                    )?;
                    let path_root = self.path_root(root_proxy)?;
                    if let Some(handle) = request_handle {
                        match crate::pinned::path_final(
                            &self.table,
                            &mut self.pinned_roots,
                            handle,
                            &resolved,
                            request,
                            response,
                            path_root,
                            false,
                            follow,
                            self.barrier.as_deref(),
                        ) {
                            Ok(Some(written)) => {
                                operation_trace(self.trace, || {
                                    console_println!("vfsd: path-final path_len={}", resolved.len())
                                });
                                return Ok(written);
                            }
                            Ok(None) if path_root != 0 => {
                                return status(response, Err(Errno::EACCES));
                            }
                            Ok(None) => {}
                            Err(error) => return Err(error.into()),
                        }
                    }
                    Ok(self.forward_one(
                        decoded.call,
                        &base,
                        root.as_bytes(),
                        response,
                        creds,
                        request_handle,
                    )?)
                }
                Call::Mkdir { path, .. }
                | Call::Symlink { path, .. }
                | Call::Readlink { path }
                | Call::Mkfifo { path, .. }
                | Call::Mknod { path, .. } => {
                    if let Some(written) = self.try_base_pinned(
                        file,
                        path,
                        root_proxy,
                        request_handle,
                        request,
                        response,
                        matches!(
                            decoded.call,
                            Call::Mkdir { .. }
                                | Call::Symlink { .. }
                                | Call::Mkfifo { .. }
                                | Call::Mknod { .. }
                        ),
                        false,
                    )? {
                        return Ok(written);
                    }
                    let resolved =
                        self.call_path(root.as_bytes(), &base, path, false, creds, request_handle)?;
                    let path_root = self.path_root(root_proxy)?;
                    if let Some(handle) = request_handle {
                        match crate::pinned::path_final(
                            &self.table,
                            &mut self.pinned_roots,
                            handle,
                            &resolved,
                            request,
                            response,
                            path_root,
                            matches!(
                                decoded.call,
                                Call::Mkdir { .. }
                                    | Call::Symlink { .. }
                                    | Call::Mkfifo { .. }
                                    | Call::Mknod { .. }
                            ),
                            false,
                            self.barrier.as_deref(),
                        ) {
                            Ok(Some(written)) => {
                                operation_trace(self.trace, || {
                                    console_println!("vfsd: path-final path_len={}", resolved.len())
                                });
                                return Ok(written);
                            }
                            Ok(None) if path_root != 0 => {
                                return status(response, Err(Errno::EACCES));
                            }
                            Ok(None) => {}
                            Err(error) => return Err(error.into()),
                        }
                    }
                    Ok(self.forward_one(
                        decoded.call,
                        &base,
                        root.as_bytes(),
                        response,
                        creds,
                        request_handle,
                    )?)
                }
                Call::GetCwd => {
                    let (mount, node_ref, stored) = {
                        let opens = self.shared.opens.lock();
                        let entry = opens.get(file).ok_or(Errno::EBADF)?;
                        (
                            entry.file.mount,
                            entry.file.node_ref,
                            entry.file.path_bytes.clone(),
                        )
                    };
                    let mut path = stored;
                    let mut resolved_under_root = false;
                    if root_proxy != 0 {
                        let (root_mount, root_ref, root_path) = {
                            let opens = self.shared.opens.lock();
                            let entry = opens.get(root_proxy).ok_or(Errno::EBADF)?;
                            (
                                entry.file.mount,
                                entry.file.node_ref,
                                entry.file.path_bytes.clone(),
                            )
                        };
                        if let Some(root_ref) = root_ref {
                            if mount != root_mount {
                                return Err(HandlerError::Errno(Errno::EACCES));
                            }
                            let (Some(dir_ref), Some(handle)) = (node_ref, request_handle) else {
                                return Err(HandlerError::Errno(Errno::EACCES));
                            };
                            match crate::pinned::reverse_path_under(
                                &self.table,
                                &mut self.pinned_roots,
                                handle,
                                mount,
                                root_ref,
                                dir_ref,
                            ) {
                                Ok(Some(relative)) => {
                                    operation_trace(self.trace, || {
                                        console_println!(
                                            "vfsd: getcwd reverse-root len={}",
                                            relative.len()
                                        )
                                    });
                                    path = relative;
                                    resolved_under_root = true;
                                }
                                Ok(None) => {
                                    return Err(HandlerError::Errno(Errno::EACCES));
                                }
                                Err(Errno::ENOENT) => {
                                    return Err(HandlerError::Errno(Errno::ENOENT));
                                }
                                Err(_) => {
                                    return Err(HandlerError::Errno(Errno::EACCES));
                                }
                            }
                        } else if root_path != b"/" {
                            return Err(HandlerError::Errno(Errno::EACCES));
                        }
                    }
                    if !resolved_under_root
                        && let (Some(dir_ref), Some(handle)) = (node_ref, request_handle)
                    {
                        match crate::pinned::reverse_path(
                            &self.table,
                            &mut self.pinned_roots,
                            handle,
                            mount,
                            dir_ref,
                        ) {
                            Ok(Some(recomputed)) => {
                                operation_trace(self.trace, || {
                                    console_println!(
                                        "vfsd: getcwd reverse len={}",
                                        recomputed.len()
                                    )
                                });
                                path = recomputed;
                            }
                            Ok(None) => {}
                            Err(Errno::ENOENT) => {
                                return Err(HandlerError::Errno(Errno::ENOENT));
                            }
                            Err(_) => {}
                        }
                    }
                    if path.len() > response.len() {
                        return Err(HandlerError::Errno(Errno::ERANGE));
                    }
                    response[..path.len()].copy_from_slice(&path);
                    Ok(path.len())
                }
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
    }

    fn ensure_runtime(id: u32, threads: &mut Vec<Thread>) -> Result<Arc<LaneRuntime>, Errno> {
        let mut context = CONTEXT.lock();
        let Some(context) = context.as_mut() else {
            return Err(Errno::EIO);
        };
        if let Some(lane) = context.lanes.get(&id) {
            return Ok(Arc::clone(lane));
        }
        let (wake_read, wake_write) = raven_rt::pipe::pipe().inspect_err(|error| {
            console_println!("vfsd: lane {id} wake pipe: {}", error.description());
        })?;
        let lane = Arc::new(LaneRuntime {
            queue: Mutex::new(VecDeque::new()),
            wake_read,
            wake_write,
        });
        context.lanes.insert(id, Arc::clone(&lane));
        let thread = thread::spawn(lane_worker, id as usize, LANE_STACK).inspect_err(|error| {
            console_println!("vfsd: lane {id} worker: {}", error.description());
        })?;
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
        Ok(Route { lane, kind })
    }

    fn classify(shared: &Arc<Shared>, packet: &Packet) -> Result<Route, Errno> {
        match packet.packet.opcode {
            OPEN_OPCODE => {
                let path = packet.packet.path_bytes();
                if packet.packet.offset != 0 && !path.starts_with(b"/") {
                    return route_file(shared, packet.packet.offset, LaneKind::Ordinary);
                }
                if packet.packet.root_proxy != 0 {
                    return route_file(shared, packet.packet.root_proxy, LaneKind::Ordinary);
                }
                let mut absolute = Vec::new();
                if !path.starts_with(b"/") {
                    absolute.push(b'/');
                }
                absolute.extend_from_slice(path);
                let scheme = {
                    let table = shared.table.lock();
                    let (mount, _) = mount_suffix(&table, &absolute)?;
                    table.get(mount).ok_or(Errno::ENOENT)?.scheme.clone()
                };
                let lane = shared.lanes.lock().register(&scheme).map_err(lane_errno)?;
                Ok(Route {
                    lane,
                    kind: LaneKind::Ordinary,
                })
            }
            CLOSE_OPCODE => route_file(shared, packet.packet.file_id, LaneKind::Retire),
            READ_OPCODE | WRITE_OPCODE | SEEK_OPCODE | FSTAT_OPCODE | DUP_OPCODE => {
                route_file(shared, packet.packet.file_id, LaneKind::Ordinary)
            }
            CALL_OPCODE => {
                let bytes = packet.request_bytes()?;
                if crate::route::is_control_call(bytes)? {
                    return Ok(Route {
                        lane: CONTROL_LANE,
                        kind: LaneKind::Control,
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
        let lane = lane_by_id(route.lane, threads)?;
        let slot = match shared.lanes.lock().admit(route.lane, route.kind) {
            Ok(slot) => {
                shared.counters.admit.fetch_add(1, Ordering::AcqRel);
                slot
            }
            Err(error) => {
                shared.counters.reject.fetch_add(1, Ordering::AcqRel);
                return Err(lane_errno(error));
            }
        };
        lane.queue.lock().push_back(Job { packet, slot });
        raven_rt::sys::write(lane.wake_write, &[1])?;
        Ok(())
    }

    fn run_job(shared: &Arc<Shared>, dispatcher: &Dispatcher, handler: &mut VfsHandler, job: Job) {
        handler.table.refresh();
        if handler.mount_generation != shared.mount_generation() {
            handler.reset_sync_roots();
            handler.mount_generation = shared.mount_generation();
        }
        let _ = dispatcher.dispatch(job.packet, handler);
        if let Some((token, target)) = handler.take_pending_open() {
            let _ =
                dispatcher
                    .completer()
                    .complete_opened(token, Opened::Attach(target), &[target]);
        }
        handler.table.finish();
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
                    console_println!("vfsd: root scheme {scheme} unavailable");
                    return 2;
                }
                console_println!("vfsd: skipped {path} on {scheme}: {}", error.description());
                continue;
            }
            match table.mount(&path, &scheme) {
                Ok(_) => console_println!("vfsd: mounted {path} on {scheme}"),
                Err(error) => console_println!(
                    "vfsd: cannot mount {path} on {scheme}: {}",
                    error.description()
                ),
            }
        }
        if table.resolve("/").is_err() {
            console_println!("vfsd: no root mount");
            return 3;
        }
        let mut server = match Server::register("file") {
            Ok(server) => server,
            Err(error) => {
                console_println!("vfsd: register: {}", error.description());
                return 4;
            }
        };
        let barrier = match (
            args.env_get("VFSD_BARRIER_PATH"),
            args.env_get("VFSD_BARRIER_READY"),
            args.env_get("VFSD_BARRIER_GO"),
        ) {
            (Some(path), Some(ready), Some(go)) => {
                let count = args
                    .env_get("VFSD_BARRIER_COUNT")
                    .and_then(|value| value.parse::<usize>().ok())
                    .unwrap_or(1);
                Some(crate::pinned::Barrier {
                    path: path.as_bytes().to_vec(),
                    ready: ready.to_string(),
                    go: go.to_string(),
                    remaining: core::sync::atomic::AtomicUsize::new(count),
                })
            }
            _ => None,
        };
        let shared = Arc::new(Shared::new(table, barrier));
        let dispatcher = server.dispatcher();
        *CONTEXT.lock() = Some(WorkerContext {
            shared: shared.clone(),
            dispatcher: dispatcher.clone(),
            trace,
            lanes: BTreeMap::new(),
        });
        let mut threads = Vec::new();
        if let Err(error) = ensure_runtime(CONTROL_LANE, &mut threads) {
            console_println!("vfsd: control lane: {}", error.description());
            return 5;
        }
        let schemes = shared
            .table
            .lock()
            .mounts()
            .map(|mount| mount.scheme.clone())
            .collect::<Vec<_>>();
        for scheme in schemes {
            if let Err(error) = ensure_lane(&shared, &scheme, &mut threads) {
                console_println!("vfsd: lane {scheme}: {}", error.description());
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
