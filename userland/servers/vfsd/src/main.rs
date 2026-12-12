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
    use alloc::format;
    use alloc::string::{String, ToString};
    use alloc::vec;
    use alloc::vec::Vec;

    use raven_abi::errno::Errno;
    use raven_abi::types::{Handle, Rights, prot};
    use raven_pager::managed::{FILE_RELEASE, ManagedPacket};
    use raven_pager::{PAGE_IN, PAGE_OUT, PagerPacket};
    use raven_proto_fs::{
        ACCESS_EXEC, ACCESS_READ, ACCESS_WRITE, CALL_HEADER_LEN, Call, CallRequest, CallResponse,
        Credentials, DIRENT_ALIGN, DIRENT_HEADER_LEN, DT_DIR, FILE_MAP_LEN, FileMapRequest,
        MAX_PATH, OpenFlags, PROT_EXEC, PROT_MASK, PROT_WRITE, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG,
        Stat, StatFs, WIRE_OPEN_DIRECTORY,
    };
    use raven_rt::entry;
    use raven_rt::println;
    use raven_scheme::{
        CallReply, Client, Ctx, Handler, HandlerError, HandlerResult, OpenTable, Opened, Server,
    };
    use raven_vfs_core::{
        DEFAULT_MOUNTS, MountListing, MountTable, SnapshotBudget, dirent_boundary,
        merge_dir_listing, normalized, parse_mounts,
    };

    use raven_pager::backing::{FileKey, ProviderId};

    use crate::pager::{PagerKey, PagerTable};
    use crate::route::{component_prefixes, is_fifo, mount_suffix, parent_bytes, relative_to_root};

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

    fn head(bytes: &[u8]) -> [u8; 8] {
        let mut prefix = [0u8; 8];
        let length = bytes.len().min(prefix.len());
        prefix[..length].copy_from_slice(&bytes[..length]);
        prefix
    }

    struct Proxy {
        target: Handle,
        /// Mount id this description was opened under; released on the last close.
        mount: u32,
        #[allow(dead_code)] // Kept for the open description's path identity.
        path: String,
        /// Exact opened path bytes; the base for a relative byte CALL and `OPEN_AT`.
        path_bytes: Vec<u8>,
        /// Provider reference of the opened directory when the pinned walker produced it.
        node_ref: Option<u64>,
        /// The caller's process root captured at open time; path CALLs must stay under it.
        root: String,
        root_listing: bool,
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

    struct VfsHandler {
        table: MountTable,
        opens: OpenTable<Proxy>,
        pagers: PagerTable,
        /// Aggregate budget for immutable merged-directory snapshots.
        snapshots: SnapshotBudget,
        mount_generation: u32,
        probe: crate::trace::Probe,
        trace: bool,
        diag: [Option<DiagEntry>; 16],
        diag_len: usize,
        /// FIFO attachments are cloned into the client by `SEND`; the source handle is closed
        /// after that reply has gone out.
        pending_closes: Vec<Handle>,
        /// Cached provider root and mount control per mount id for the pinned walker.
        pinned_roots: alloc::collections::BTreeMap<u32, crate::pinned::ProviderRoot>,
        /// Deterministic qtest barrier for the final-binding race.
        barrier: Option<crate::pinned::Barrier>,
        /// Proxy whose OPEN was released after a barrier hold; the client may already be gone.
        held_proxy: Option<u64>,
        /// Completed OPEN proxies and mount leases, for the ref baseline.
        refs_acquired: u64,
        refs_released: u64,
        lease_acquired: u64,
        lease_released: u64,
        refs_seq: u32,
    }

    impl VfsHandler {
        fn new(table: MountTable, trace: bool, barrier: Option<crate::pinned::Barrier>) -> Self {
            Self {
                table,
                opens: OpenTable::new(),
                pagers: PagerTable::new(),
                snapshots: SnapshotBudget::new(),
                mount_generation: 1,
                probe: crate::trace::Probe::server(),
                trace,
                diag: [None; 16],
                diag_len: 0,
                pending_closes: Vec::new(),
                pinned_roots: alloc::collections::BTreeMap::new(),
                barrier,
                held_proxy: None,
                refs_acquired: 0,
                refs_released: 0,
                lease_acquired: 0,
                lease_released: 0,
                refs_seq: 0,
            }
        }

        /// Close the server-side source of a FIFO attachment after its reply was sent.
        fn close_pending(&mut self) {
            for handle in self.pending_closes.drain(..) {
                let _ = raven_rt::handle_close(handle);
            }
        }
        /// Insert one proxy and count the OFD reference.
        fn track_open(&mut self, proxy: Proxy, flags: OpenFlags) -> Result<u64, Errno> {
            let id = self.opens.insert(proxy, flags)?;
            self.refs_acquired = self.refs_acquired.saturating_add(1);
            Ok(id)
        }

        /// Acquire one mount lease and count it.
        fn track_lease(&mut self, mount: u32) {
            self.table.acquire_lease(mount);
            self.lease_acquired = self.lease_acquired.saturating_add(1);
        }

        /// Release one mount lease and count it.
        fn track_unlease(&mut self, mount: u32) {
            self.table.release_lease(mount);
            self.lease_released = self.lease_released.saturating_add(1);
        }

        /// Print the live OFD/lease/pin baseline.
        fn dump_refs(&mut self) {
            let leases: u32 = self
                .table
                .mounts()
                .map(|mount| self.table.lease_count(mount.id))
                .sum();
            self.refs_seq = self.refs_seq.wrapping_add(1);
            println!(
                "vfsd: refs seq={} opens={} leases={} roots={} held={} acquired={} released={} lease_acquired={} lease_released={} live={}",
                self.refs_seq,
                self.opens.len(),
                leases,
                self.pinned_roots.len(),
                u8::from(self.held_proxy.is_some()),
                self.refs_acquired,
                self.refs_released,
                self.lease_acquired,
                self.lease_released,
                self.refs_acquired.saturating_sub(self.refs_released)
            );
            println!(
                "vfsd: pagers live={} shared={}",
                self.pagers.live(),
                self.pagers.live_shared()
            );
            for (object, file, offset, len, lease) in self.pagers.live_regions() {
                println!(
                    "vfsd: pager-live object={} provider={} ino={} inc={} offset={} len={} lease={}",
                    object,
                    file.provider.get(),
                    file.ino,
                    file.incarnation,
                    offset,
                    len,
                    lease
                );
            }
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
                let entry = self.opens.get(ctx.root_proxy).ok_or(Errno::EBADF)?;
                (
                    entry.file.mount,
                    entry.file.node_ref.ok_or(Errno::ENOSYS)?,
                    entry.file.path_bytes.clone(),
                )
            };
            let (base_ref, base_mount) = if ctx.base_proxy != 0 && ctx.base_proxy != ctx.root_proxy
            {
                let entry = self.opens.get(ctx.base_proxy).ok_or(Errno::EBADF)?;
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
                if self.opens.len() >= MAX_OPEN_FILES {
                    return Err(Errno::EMFILE.into());
                }
                let target = self
                    .opens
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
                self.track_lease(root_mount);
                println!("vfsd: pinned-root-open path_len={}", root_path.len());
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
            if self.opens.len() >= MAX_OPEN_FILES {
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
            self.track_lease(open.mount);
            println!(
                "vfsd: pinned-root path_len={} children={} final=1",
                relative.len(),
                open.children
            );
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
            if self.opens.len() >= MAX_OPEN_FILES {
                let _ = client.close(target);
                return Err(Errno::EMFILE.into());
            }
            let text = String::from_utf8_lossy(path).to_string();
            let id = self.track_open(
                Proxy {
                    target,
                    mount,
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
            self.track_lease(mount);
            println!("vfsd: byte-open path_len={} scheme={scheme}", path.len());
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
            if self.opens.len() >= MAX_OPEN_FILES {
                let _ = Client::new().close(open.target);
                return Err(Errno::EMFILE.into());
            }
            let text = String::from_utf8_lossy(trimmed).to_string();
            let id = self.track_open(
                Proxy {
                    target: open.target,
                    mount: open.mount,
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
            self.track_lease(open.mount);
            println!(
                "vfsd: pinned-bytes len={} children={} final=1",
                trimmed.len(),
                open.children
            );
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
            let index = self.diag_len % 16;
            if let Some(slot) = self.diag.get_mut(index) {
                *slot = Some(DiagEntry {
                    op,
                    file,
                    offset,
                    len,
                    request,
                    accepted,
                });
                self.diag_len = self.diag_len.saturating_add(1);
            }
        }

        fn dump_diag(&self) {
            println!("vfsd-diag: begin entries={}", self.diag_len.min(16));
            let start = self.diag_len.saturating_sub(16);
            for index in start..self.diag_len {
                if let Some(entry) = self.diag.get(index % 16).copied().flatten() {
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
            self.mount_generation = self.mount_generation.wrapping_add(1).max(1);
        }

        fn normalize_request_path(&self, path: &str) -> Result<(String, bool), Errno> {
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

        fn check_traverse(
            &self,
            mount: u32,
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
            mount: u32,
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
            mount: u32,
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
                println!(
                    "vfsd-trace: mmap file={file} offset={offset} len={len} shared={shared} prot={prot} open={}",
                    self.opens.get(file).is_some()
                );
            }
            let result = self.mmap_call_inner(file, offset, len, shared, prot);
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
            prot: u32,
        ) -> HandlerResult<CallReply> {
            let (target, root, writable, readable, node_ref) = {
                let entry = self.opens.get(file).ok_or(Errno::EBADF)?;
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
            let stat = Client::new().fstat(target)?;
            // Only a regular file has pager-backed bytes. A directory, FIFO, socket or device
            // is not mappable through the managed file path.
            if stat.mode & S_IFMT != S_IFREG {
                return Err(Errno::ENODEV.into());
            }
            if offset >= stat.size {
                return Err(Errno::EINVAL.into());
            }
            let provider = raven_rt::sys::scheme_info(target)?;
            let Some(provider_id) = ProviderId::new(provider) else {
                return Err(Errno::EINVAL.into());
            };
            // The pinned provider reference is the LiveNode identity; the fallback keeps a
            // non-zero incarnation for legacy byte-open providers without an FsNode reference.
            let incarnation = node_ref.unwrap_or(stat.ino | 1);
            let Some(file_key) = FileKey::new(provider_id, stat.ino, incarnation) else {
                return Err(Errno::EINVAL.into());
            };
            if self.trace {
                println!(
                    "vfsd-trace: pager-create provider={} ino={} inc={} offset={} len={} shared={}",
                    file_key.provider.get(),
                    file_key.ino,
                    file_key.incarnation,
                    offset,
                    len,
                    shared
                );
            }
            let key = PagerKey {
                file: file_key,
                offset,
                len,
            };
            if shared && let Some(object) = self.pagers.join(&key) {
                // A pager first created from a read-only open has a read-only backing. A later
                // writable open authorizes writeback, so its target replaces that duplicate
                // before the shared writable view is admitted.
                let previous = if writable
                    && self
                        .pagers
                        .get(object)
                        .is_some_and(|region| !region.writable)
                {
                    let rights = Rights::READ
                        .union(Rights::WRITE)
                        .union(Rights::DUP)
                        .union(Rights::MAP)
                        .union(Rights::TRANSFER);
                    let backing = Client::new().dup(target, rights.bits())?;
                    self.pagers.upgrade_shared(object, backing.0)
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
            // One sparse pager object per live file, indexed by absolute file page. The
            // requested window is a grant on that object, so a whole-file and a one-page
            // mapping of the same file share one page identity.
            let window_end = offset.checked_add(len).ok_or(Errno::EOVERFLOW)?;
            let object_len = stat.size.max(window_end).div_ceil(PAGE as u64) * PAGE as u64;
            let object = raven_rt::sys::memobj_create_pager(
                usize::try_from(object_len).map_err(|_| Errno::ENOMEM)?,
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
            let lease = self
                .pagers
                .insert(key, object.0, backing.0, writable, shared);
            let release = raven_rt::sys::PagerRelease {
                provider: key.file.provider.get(),
                ino: key.file.ino,
                incarnation: key.file.incarnation,
                backing: lease.get(),
                seq: 0,
                token: lease.get(),
            };
            if let Err(error) = raven_rt::sys::pager_describe(object, &release) {
                let _ = self.pagers.release_lease(lease);
                let _ = Client::new().close(Handle(backing.0));
                let _ = raven_rt::sys::handle_close(object);
                return Err(error.into());
            }
            let mut reply = CallReply::new(0);
            reply.attach(object, crate::pager::mmap_object_rights(writable).bits())?;
            Ok(reply)
        }

        fn managed_call(&mut self, packet: ManagedPacket) -> HandlerResult<CallReply> {
            if packet.op != FILE_RELEASE {
                return Err(Errno::EINVAL.into());
            }
            let Some(lease) = packet.lease() else {
                return Err(Errno::EINVAL.into());
            };
            if let Some((region, _)) = self.pagers.release_lease(lease) {
                let _ = Client::new().close(Handle(region.target));
                let _ = raven_rt::sys::handle_close(Handle(region.object));
            }
            Ok(CallReply::new(0))
        }

        fn pager_call(&mut self, packet: PagerPacket) -> HandlerResult<CallReply> {
            let Some(region) = self.pagers.get(packet.object) else {
                return Err(Errno::EIO.into());
            };
            let target = Handle(region.target);
            if packet.len != PAGE as u64 {
                return Err(Errno::EINVAL.into());
            }
            if !region.admits(packet.offset, packet.len) {
                // A mapping outside every granted window is not authorized by this backing.
                return Err(Errno::EIO.into());
            }
            let page_offset = usize::try_from(packet.offset).map_err(|_| Errno::EINVAL)?;
            // The object page index is the absolute file page: every window shares the object.
            let file_offset = packet.offset;
            let stat = Client::new().fstat(target)?;
            match packet.kind {
                PAGE_IN => {
                    if file_offset >= stat.size {
                        println!(
                            "vfsd: pager-eof object={} offset={} size={}",
                            packet.object, file_offset, stat.size
                        );
                        return Err(Errno::EIO.into());
                    }
                    let want = usize::try_from((stat.size - file_offset).min(PAGE as u64))
                        .map_err(|_| Errno::EINVAL)?;
                    let mut page = [0u8; PAGE];
                    println!(
                        "vfsd: pager-io kind=in object={} offset={} len={}",
                        packet.object, file_offset, want
                    );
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
                        println!(
                            "vfsd: pager-io kind=out object={} offset={} len={}",
                            packet.object, file_offset, want
                        );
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
            let mut provider = Vec::new();
            let mut position = 0u64;
            loop {
                let mut buffer = [0u8; 4096];
                let length = client.pread(target, position, &mut buffer)?;
                if length == 0 {
                    break;
                }
                if provider.len().saturating_add(length) > 8 * 1024 * 1024 {
                    return Err(Errno::E2BIG);
                }
                provider.extend_from_slice(&buffer[..length]);
                position = position
                    .checked_add(u64::try_from(length).map_err(|_| Errno::EOVERFLOW)?)
                    .ok_or(Errno::EOVERFLOW)?;
            }
            merge_dir_listing(&provider, mounts)
        }

        fn ensure_root(&mut self, file: u64) -> Result<(), Errno> {
            let (target, needs_build) = {
                let entry = self.opens.get(file).ok_or(Errno::EBADF)?;
                (entry.file.target, entry.file.merged.is_none())
            };
            if needs_build {
                let mounts = {
                    let entry = self.opens.get(file).ok_or(Errno::EBADF)?;
                    entry.file.mounts.clone()
                };
                let packed = self.build_root_listing(target, &mounts)?;
                self.snapshots.try_reserve(packed.len())?;
                let entry = self.opens.get_mut(file).ok_or(Errno::EBADF)?;
                entry.file.snapshot_len = packed.len();
                entry.file.merged = Some(packed);
                entry.set_cursor(0);
            }
            Ok(())
        }

        fn root_explicit(
            &mut self,
            file: u64,
            offset: u64,
            buffer: &mut [u8],
        ) -> Result<usize, Errno> {
            self.ensure_root(file)?;
            let entry = self.opens.get(file).ok_or(Errno::EBADF)?;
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
            let (written, next) = {
                let entry = self.opens.get(file).ok_or(Errno::EBADF)?;
                let packed = entry.file.merged.as_ref().ok_or(Errno::EIO)?;
                let mut index = usize::try_from(entry.cursor()).map_err(|_| Errno::EOVERFLOW)?;
                let mut written = 0usize;
                while index < packed.len() {
                    let header = packed.get(index..index + 16).ok_or(Errno::EPROTO)?;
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
            self.opens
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
        ) -> Result<Vec<u8>, Errno> {
            let mut resolver = RootResolver {
                table: &self.table,
                creds,
            };
            crate::walk::resolve(&mut resolver, root, base, path, follow, MAX_PATH)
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
            let path = self.call_path(root, base, raw, follow, creds)?;
            let (mount_id, suffix) = mount_suffix(&self.table, &path)?;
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
            let scheme = self
                .table
                .get(mount_id)
                .ok_or(Errno::ENOENT)?
                .scheme
                .clone();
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
            let (mount_id, suffix) = mount_suffix(&self.table, path)?;
            let (target_mount, target_suffix) = mount_suffix(&self.table, target)?;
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
            let scheme = self
                .table
                .get(mount_id)
                .ok_or(Errno::ENOENT)?
                .scheme
                .clone();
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
            let (mount_id, suffix) = mount_suffix(&self.table, from)?;
            let (to_mount, to_suffix) = mount_suffix(&self.table, to)?;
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
            let scheme = self
                .table
                .get(mount_id)
                .ok_or(Errno::ENOENT)?
                .scheme
                .clone();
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
    fn stat_in(table: &MountTable, mount: u32, suffix: &[u8]) -> Result<Stat, Errno> {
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
    fn readlink_in(table: &MountTable, mount: u32, suffix: &[u8]) -> Result<Vec<u8>, Errno> {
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
        table: &'a MountTable,
        creds: &'a Credentials,
    }

    impl crate::walk::Namespace for RootResolver<'_> {
        fn lstat(&mut self, path: &[u8]) -> Result<crate::walk::Kind, Errno> {
            let (mount, suffix) = mount_suffix(self.table, path)?;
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
            let (mount, suffix) = mount_suffix(self.table, path)?;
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
    ) -> Result<usize, Errno> {
        let mut scratch = vec![0u8; PROXY_CHUNK];
        let result = crate::chunk::copy_chunks(buffer, &mut scratch, |done, chunk| match offset {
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
    ) -> Result<usize, Errno> {
        let mut scratch = vec![0u8; PROXY_CHUNK];
        let mut done = 0usize;
        while done < buffer.len() {
            let capacity = (buffer.len() - done).min(scratch.len());
            scratch[..capacity].copy_from_slice(&buffer[done..done + capacity]);
            let written = match offset {
                Some(base) => {
                    let position = base.checked_add(done as u64).ok_or(Errno::EOVERFLOW)?;
                    client.pwrite(target, position, &scratch[..capacity])?
                }
                None => client.write(target, 0, &scratch[..capacity])?,
            };
            if written > capacity {
                return Err(Errno::EPROTO);
            }
            done += written;
            if written < capacity {
                break;
            }
        }
        Ok(done)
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
                    let entry = self.opens.get(ctx.root_proxy).ok_or(Errno::EBADF)?;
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
                    let entry = self.opens.get(ctx.base_proxy).ok_or(Errno::EBADF)?;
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
                            if self.opens.len() >= MAX_OPEN_FILES {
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
                            self.track_lease(open.mount);
                            println!(
                                "vfsd: pinned-dirfd path_len={} children={} final=1",
                                path.len(),
                                open.children
                            );
                            return Ok(Opened::File(id));
                        }
                    }
                }
            }
            let target = if ctx.base_proxy != 0 {
                let (base_target, base_bytes) = {
                    let entry = self.opens.get(ctx.base_proxy).ok_or(Errno::EBADF)?;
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
                if self.opens.len() >= MAX_OPEN_FILES {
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
                self.track_lease(open.mount);
                if held {
                    self.held_proxy = Some(id);
                    println!("vfsd: held-open file={id}");
                }
                println!(
                    "vfsd: pinned path={} children={} final=1",
                    path, open.children
                );
                return Ok(Opened::File(id));
            }
            let (path, requires_dir) = self.normalize_request_path(path)?;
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
            path = core::str::from_utf8(&resolved)
                .map_err(|_| Errno::EINVAL)?
                .to_string();
            let (mount_id, suffix) = mount_suffix(&self.table, path.as_bytes())?;
            let scheme = self
                .table
                .get(mount_id)
                .ok_or(Errno::ENOENT)?
                .scheme
                .clone();
            let suffix = core::str::from_utf8(&suffix).map_err(|_| Errno::EINVAL)?;
            let target_path = format!("{scheme}{suffix}");
            let open_stat =
                self.check_open(mount_id, suffix.as_bytes(), &ctx.credentials, target_flags)?;
            let client = Client::new();
            if flags.create() {
                // The backing server applies the original caller's mode and owner at inode
                // creation; the request handle is the authority the kernel checks.
                ctx.delegate()?;
            }
            let target = client.open_flags(&target_path, target_flags)?;
            if open_stat.is_some_and(is_fifo) {
                // A FIFO opens as a kernel pipe end. Return the backing server's attachment
                // directly; the kernel replaces the provisional vfsd description with it, so
                // the caller's read/write reach the pipe (and vfsd never blocks behind it).
                // The kernel clones the source into the client; drop vfsd's reference after the
                // reply is sent so the pipe's end count measures client opens only.
                self.pending_closes.push(target);
                return Ok(Opened::Attach(target));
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
            if self.opens.len() >= MAX_OPEN_FILES {
                let _ = client.close(target);
                return Err(Errno::EMFILE.into());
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
            self.track_lease(mount_id);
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
            let (target, root) = {
                let entry = self.opens.get(file).ok_or(Errno::EBADF)?;
                (entry.file.target, entry.file.root_listing)
            };
            if root {
                Ok(self.read_root(file, buffer)?)
            } else {
                Ok(copy_read(&Client::new(), target, None, buffer)?)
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
            let target = self.opens.get(file).map_or(0, |entry| entry.file.target.0);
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
            let target = self.opens.get(file).ok_or(Errno::EBADF)?.file.target;
            Ok(copy_write(&Client::new(), target, None, buffer)?)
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
            let target = self.opens.get(file).map_or(0, |entry| entry.file.target.0);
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
            let (target, root) = {
                let entry = self.opens.get(file).ok_or(Errno::EBADF)?;
                (entry.file.target, entry.file.root_listing)
            };
            if root {
                Ok(self.root_explicit(file, offset, buffer)?)
            } else {
                Ok(copy_read(&Client::new(), target, Some(offset), buffer)?)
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
            let (target, root) = {
                let entry = self.opens.get(file).ok_or(Errno::EBADF)?;
                (entry.file.target, entry.file.root_listing)
            };
            if root {
                return Err(Errno::EISDIR.into());
            }
            Ok(copy_write(&Client::new(), target, Some(offset), buffer)?)
        }

        fn seek(&mut self, file: u64, offset: i64, whence: u32) -> HandlerResult<u64> {
            let (target, root) = {
                let entry = self.opens.get(file).ok_or(Errno::EBADF)?;
                (entry.file.target, entry.file.root_listing)
            };
            if !root {
                return Ok(Client::new().seek(target, offset, whence)?);
            }
            self.ensure_root(file)?;
            let (cursor, size) = {
                let entry = self.opens.get(file).ok_or(Errno::EBADF)?;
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
                    let entry = self.opens.get(file).ok_or(Errno::EBADF)?;
                    let packed = entry.file.merged.as_ref().ok_or(Errno::EIO)?;
                    usize::try_from(new_offset)
                        .map(|offset| dirent_boundary(packed, offset))
                        .unwrap_or(false)
                };
                if !boundary {
                    return Err(Errno::EINVAL.into());
                }
            }
            self.opens
                .get_mut(file)
                .ok_or(Errno::EBADF)?
                .set_cursor(new_offset);
            Ok(new_offset)
        }

        fn close(&mut self, file: u64) -> HandlerResult<()> {
            if let Some(proxy) = self.opens.close(file)? {
                self.refs_released = self.refs_released.saturating_add(1);
                if self.held_proxy == Some(file) {
                    self.held_proxy = None;
                    println!("vfsd: cancelled-open file={file}");
                }
                self.track_unlease(proxy.mount);
                self.snapshots.release(proxy.snapshot_len);
                let target = proxy.target;
                let _ = Client::new().close(target);
                // FreeBSD `vn_mmap`: the mapping owns the vnode reference and vm_object, so the
                // source descriptor close retires no pager. The hook still releases anything a
                // future retirement rule returns for this source.
                for region in self.pagers.source_closed(file, target.0) {
                    let _ = Client::new().close(Handle(region.target));
                    let _ = raven_rt::sys::handle_close(Handle(region.object));
                }
            }
            Ok(())
        }

        fn dup(&mut self, file: u64) -> HandlerResult<u64> {
            Ok(self.opens.dup(file)?)
        }

        fn fstat(&mut self, file: u64) -> HandlerResult<Stat> {
            let target = self.opens.get(file).ok_or(Errno::EBADF)?.file.target;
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
                // The kernel mints pager requests with the reserved scheme file id zero; a
                // client OFD id starts at one. A client CALL can therefore never reach the
                // pager or managed-release route, even with a well-formed packet body.
                if let Ok(packet) = PagerPacket::decode(request) {
                    return self.pager_call(packet);
                }
                if let Ok(packet) = ManagedPacket::decode(request) {
                    return self.managed_call(packet);
                }
                return Err(Errno::EBADF.into());
            }
            if request.len() == FILE_MAP_LEN
                && let Ok(map) = FileMapRequest::decode(request)
            {
                return self.mmap_call(file, map.offset, map.len, map.shared(), map.prot);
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
        /// Retire the pager keys for one backing object after a shrinking truncate.
        ///
        /// A shrink invalidates the pages past the new length. Only this identity's pager keys
        /// are dropped; the client's existing mappings keep the object alive until they unmap it.
        fn retire_pagers(&mut self, file: &FileKey) {
            for (region, _lease) in self.pagers.retire_file(file) {
                let _ = Client::new().close(Handle(region.target));
                let _ = raven_rt::sys::handle_close(Handle(region.object));
            }
        }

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
                let entry = self.opens.get(base_proxy).ok_or(Errno::EBADF)?;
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
                    println!("vfsd: path-final-base path_len={}", path.len());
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
                let entry = self.opens.get(base_proxy).ok_or(Errno::EBADF)?;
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
                    println!(
                        "vfsd: path-final-base pair first={} second={}",
                        first.len(),
                        second.len()
                    );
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
            self.opens
                .get(root_proxy)
                .and_then(|entry| entry.file.node_ref)
                .ok_or(Errno::EACCES)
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
            let (target, base, root, node_ref) = {
                let entry = self.opens.get(file).ok_or(Errno::EBADF)?;
                (
                    entry.file.target,
                    entry.file.path_bytes.clone(),
                    entry.file.root.clone(),
                    entry.file.node_ref,
                )
            };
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
                    let before = self.mount_generation;
                    if path == "/" {
                        // K176: a mount at `/` is the live root pivot. Open files keep their
                        // targets; the replacement table keeps /dev, /tmp and every other
                        // non-root mount.
                        let replacement = crate::pivot::pivot_root(&self.table, &scheme)?;
                        self.table = replacement;
                    } else {
                        self.table.mount(&path, &scheme)?;
                    }
                    self.bump_mounts();
                    if self.trace {
                        println!(
                            "vfsd-trace: mount path={path} scheme={scheme} gen={before} result=true"
                        );
                        println!("vfsd-trace: mount-bump gen={}", self.mount_generation);
                    }
                    status(response, Ok(()))
                }
                Call::Umount { path } => {
                    if !creds.is_root() {
                        return Err(Errno::EPERM.into());
                    }
                    let path = bytes_to_string(path)?;
                    let path = normalized(&path)?;
                    let before = self.mount_generation;
                    let result = self.table.umount(&path, 0);
                    if self.trace {
                        println!(
                            "vfsd-trace: umount path={path} gen={before} result={}",
                            result.is_ok()
                        );
                    }
                    result?;
                    self.bump_mounts();
                    if self.trace {
                        println!("vfsd-trace: umount-bump gen={}", self.mount_generation);
                    }
                    status(response, Ok(()))
                }
                Call::Sync => {
                    let client = Client::new();
                    for mount in self.table.mounts() {
                        if let Ok(root) = client.open(&mount.scheme, READ) {
                            let mut scratch = [0u8; 64];
                            match call_typed_big(
                                &client,
                                root,
                                &CallRequest::new(Call::Sync),
                                &mut scratch,
                            ) {
                                Ok(_) | Err(Errno::EROFS) | Err(Errno::ENOSYS) => {}
                                Err(error) => return Err(error.into()),
                            }
                            let _ = client.close(root);
                        }
                    }
                    status(response, Ok(()))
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
                        let provider = raven_rt::sys::scheme_info(target)?;
                        if let Some(provider_id) = ProviderId::new(provider) {
                            let incarnation = node_ref.unwrap_or(stat.ino | 1);
                            if let Some(file_key) = FileKey::new(provider_id, stat.ino, incarnation)
                            {
                                self.retire_pagers(&file_key);
                            }
                        }
                    }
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
                    let resolved = self.call_path(root.as_bytes(), &base, path, false, creds)?;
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
                            self.barrier.as_ref(),
                        )? {
                            Some(written) => {
                                println!("vfsd: path-final path_len={}", resolved.len());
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
                    let path = self.call_path(root.as_bytes(), &base, path, false, creds)?;
                    // FreeBSD `sys_link` passes AT_SYMLINK_FOLLOW for the source name.
                    let target = self.call_path(root.as_bytes(), &base, target, true, creds)?;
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
                                println!("vfsd: path-final path_len={}", path.len());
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
                    let from = self.call_path(root.as_bytes(), &base, from, false, creds)?;
                    let to = self.call_path(root.as_bytes(), &base, to, false, creds)?;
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
                                println!("vfsd: path-final path_len={}", from.len());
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
                    let path = self.call_path(root.as_bytes(), &base, path, true, creds)?;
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
                            self.barrier.as_ref(),
                        ) {
                            Ok(Some(written)) => {
                                println!("vfsd: path-final path_len={}", path.len());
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
                    let resolved = self.call_path(root.as_bytes(), &base, path, false, creds)?;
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
                            self.barrier.as_ref(),
                        ) {
                            Ok(Some(written)) => {
                                println!("vfsd: path-final path_len={}", resolved.len());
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
                    let resolved = self.call_path(root.as_bytes(), &base, path, follow, creds)?;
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
                            self.barrier.as_ref(),
                        ) {
                            Ok(Some(written)) => {
                                println!("vfsd: path-final path_len={}", resolved.len());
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
                    let resolved = self.call_path(root.as_bytes(), &base, path, false, creds)?;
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
                            self.barrier.as_ref(),
                        ) {
                            Ok(Some(written)) => {
                                println!("vfsd: path-final path_len={}", resolved.len());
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
                        let entry = self.opens.get(file).ok_or(Errno::EBADF)?;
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
                            let entry = self.opens.get(root_proxy).ok_or(Errno::EBADF)?;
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
                                    println!("vfsd: getcwd reverse-root len={}", relative.len());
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
                                println!("vfsd: getcwd reverse len={}", recomputed.len());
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
        let mut handler = VfsHandler::new(table, trace, barrier);
        loop {
            let Some(packet) = server.poll(None) else {
                continue;
            };
            let _ = server.dispatch(packet, &mut handler);
            handler.close_pending();
        }
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
