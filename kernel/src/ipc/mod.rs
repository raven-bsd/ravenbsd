// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Kernel-side scheme IPC: registry, per-process namespaces, packet routing and capture.
//!
//! A process registers a scheme name with [`registry::register`]. Clients look the name up in
//! their namespace, get a [`SchemeFile`] handle and submit request packets to the owning process.
//! The owner receives packets through `RECV`, replies through `SEND`, and the client's request
//! buffer is captured in isolated frames mapped into the owner's address space.
//!
//! Server death is handled in [`on_process_exit`], called by `process::notify_exit` before the
//! address space is released. Pending requests are completed with `EIO`, registry entries are
//! removed, and captures are unmapped while the server's page tables still exist.

pub mod capture;
pub mod model;
pub mod mount;
pub mod protocol;
pub mod registry;
pub(crate) mod retirement;
pub mod router;

use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU32, AtomicU64, Ordering};

/// Live in-flight scheme requests (S36b diagnostic).
static LIVE_REQUESTS: AtomicU64 = AtomicU64::new(0);

/// Number of live `PendingRequest` objects (S36b diagnostic).
pub fn live_requests() -> u64 {
    LIVE_REQUESTS.load(Ordering::Acquire)
}

/// K147 fixed-cost stage trace, enabled by `k147-trace` on the kernel command line.
///
/// The first call parses the command line once; every later check is a cached atomic load.
pub(crate) fn trace_k147() -> bool {
    static STATE: AtomicU8 = AtomicU8::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let enabled = crate::memory::paging::cmdline()
                .split_ascii_whitespace()
                .any(|token| token == "k147-trace");
            STATE.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
            enabled
        }
    }
}

use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use raven_kmem::{Shared, SharedReservation};

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, Rights};
use spin::Mutex;

use crate::process::Process;
use crate::sched::thread::Thread;
use crate::sched::wait::WaitQueue;

use self::capture::Capture;
use self::protocol::{InternalReply, MAX_GROUPS, Opcode, SchemePacket};

/// A registered scheme name owned by one process.
pub struct SchemeServer {
    /// Registered name.
    pub name: String,
    /// Owning process (weak; the process owns the strong server object).
    pub owner: Weak<Process>,
    /// Kernel-assigned provider instance identity; a restart gets a new value.
    pub provider: u64,
    /// Set when the owner exits.
    pub dead: AtomicBool,
}

impl SchemeServer {
    /// The provider instance identity issued at registration.
    pub fn provider_id(&self) -> u64 {
        self.provider
    }

    /// True while the owner exists and has not exited.
    pub fn is_live(&self) -> bool {
        if self.dead.load(Ordering::Acquire) {
            return false;
        }
        let Some(owner) = self.owner.upgrade() else {
            return false;
        };
        *owner.state.lock() == crate::process::ProcessState::Running
    }
}

/// One open scheme file.
pub struct SchemeFile {
    /// Allocated with the OFD; a final drop cannot grow the provider FIFO.
    pub(crate) close_slot: Option<retirement::Slot>,
    /// Kernel-assigned file id (also the `file_id` of the `OPEN` packet).
    pub id: u64,
    /// Provider instance identity of the serving registration.
    pub provider: u64,
    /// Owning server process.
    pub server: Arc<Process>,
    /// Server file id returned by the server's `Open` response.
    pub server_cookie: AtomicU64,
    /// Server-side references this kernel object accounts for: one successful `OPEN` plus one
    /// `DUP` notification per duplicate. `CLOSE` is delivered for this many references only when
    /// the last kernel handle (and in-flight request) is gone.
    pub server_refs: AtomicU32,
    /// Set once this description takes a BSD `flock`; the last drop releases the OFD locks.
    pub has_flock: AtomicBool,
    /// Final `DT_*` node type committed with this OFD (zero until an `OPEN_FINAL` commit).
    pub node_type: AtomicU32,
    /// Kernel-bound provider identity for broker opens.
    pub(crate) exec_origin: Mutex<Option<mount::ExecOrigin>>,
    /// Deny public data calls even when the file provider handles them via CALL.
    pub(crate) execute_only: bool,
}

impl SchemeFile {
    /// The server file id carried on the wire after `OPEN`.
    ///
    /// The server keys its open-file description by this value. A zero cookie falls back to the
    /// kernel id for servers that do not return one.
    pub fn server_id(&self) -> u64 {
        let cookie = self.server_cookie.load(Ordering::Acquire);
        if cookie != 0 { cookie } else { self.id }
    }
}

impl Drop for SchemeFile {
    fn drop(&mut self) {
        if self.has_flock.load(Ordering::Acquire) {
            crate::syscall::record_lock::release_ofd(self.id);
        }
        let references = self.server_refs.swap(0, Ordering::AcqRel);
        let Some(slot) = self.close_slot.take() else {
            return;
        };
        router::defer_close(
            &self.server,
            slot,
            self.server_id(),
            self.server_cookie.load(Ordering::Acquire),
            references,
        );
    }
}

/// Captures owned by one request.
#[derive(Default)]
pub struct RequestBuffers {
    /// Primary request/response buffer.
    pub buffer: Option<Capture>,
    /// Second buffer for `Call` responses.
    pub response: Option<Capture>,
    /// Validated output bytes of a kernel-only capture.
    pub kernel_data: Option<Vec<u8>>,
}

impl RequestBuffers {
    fn copy_back(&mut self, status: i32, result_len: u64) {
        if let Some(capture) = self.buffer.as_mut() {
            if capture.kernel_output() {
                self.kernel_data = self
                    .kernel_data
                    .take()
                    .and_then(|output| capture.copy_back_kernel(status, result_len, output));
            } else {
                capture.copy_back(status, result_len);
            }
        }
        if let Some(capture) = self.response.as_mut() {
            capture.copy_back(status, result_len);
        }
    }

    fn cancel_copy_back(&mut self) {
        if let Some(capture) = self.buffer.as_mut() {
            capture.cancel_copy_back();
        }
        if let Some(capture) = self.response.as_mut() {
            capture.cancel_copy_back();
        }
    }

    fn take_captures(&mut self) -> [Option<Capture>; 2] {
        [self.buffer.take(), self.response.take()]
    }
}

/// Kernel-recorded caller context stamped onto one request packet.
///
/// It is captured when the request is submitted, so a later `umask` change cannot alter a create
/// already in flight (FreeBSD computes `cmode` in `kern_openat` before `vn_open_cred`). A broker
/// that delegated its served request (`PROC_DELEGATE`) replaces this stamp with the original
/// client's, which is how a backing filesystem authenticates the proxied create.
#[derive(Clone, Copy)]
pub struct CreationStamp {
    /// Client real user id.
    pub uid: u32,
    /// Client effective user id.
    pub euid: u32,
    /// Client real group id.
    pub gid: u32,
    /// Client effective group id.
    pub egid: u32,
    /// Number of valid supplementary groups.
    pub group_count: u32,
    /// Supplementary groups.
    pub groups: [u32; MAX_GROUPS],
    /// File-creation mask at submit time.
    pub umask: u32,
    /// Requested creation mode (zero when the opcode carries none).
    pub mode: u32,
}

/// Provider authority bound to one live request by `BIND_OFD`.
///
/// `file` is the exact provider OFD a nested `FORWARD` may reach; the mount id and node type are
/// recorded for the R05 walk and for diagnostics.
pub struct RequestBinding {
    /// Mount control id that authorized the operation.
    pub mount: u64,
    /// The live control, so a later detach is visible to the nested call.
    pub control: Arc<crate::ipc::mount::MountControl>,
    /// Exact provider root OFD.
    pub file: Shared<SchemeFile>,
    /// Final node type reported by the broker.
    pub node_type: u32,
    /// Exact provider OFD committed by the final `BIND_OFD`, once the walk reaches the entry.
    pub final_ofd: Option<mount::ExecOrigin>,
}

/// These fields remain authoritative after the server replaces the wire packet.
/// Cancellation, accounting and bounds checks must never consult reply fields.
struct RequestInfo {
    file_id: u64,
    trace_id: u64,
    buffer_len: u64,
    response_len: u64,
}

/// One packet slot, protected by the same lock as completion. Until `done`
/// it contains the request. Afterwards it holds only an accepted reply, or
/// `None` on transport failure (an important distinction for Linux traps).
struct Exchange {
    packet: Option<SchemePacket>,
    payload: Option<[u64; 2]>,
    grant: Option<KernelGrant>,
}

type KernelGrant = (Shared<crate::syscall::file_backing::FileMapGrant>, u8);

/// One in-flight request.
pub struct PendingRequest {
    /// Immutable kernel-only request correlation; not derived from user `TRACE_SET`.
    pub dtrace: crate::syscall::dtrace::RequestTrace,
    /// Kernel request id echoed by the server.
    pub id: u64,
    /// Client process.
    pub client: Arc<Process>,
    /// Server process.
    pub server: Arc<Process>,
    /// Scheme file, when the request operates on one.
    pub file: Option<Shared<SchemeFile>>,
    /// Operation.
    pub opcode: Opcode,
    info: RequestInfo,
    /// Authenticated caller context stamped onto the packet at delivery.
    pub stamp: CreationStamp,
    /// Captured buffers, released when the request completes.
    pub buffers: Mutex<RequestBuffers>,
    /// Set when the request completed or was cancelled.
    pub done: AtomicBool,
    /// Serializes completion so two contenders (a reply and a cancellation/death) produce one
    /// terminal status, one copy-back and one capture release.
    completion: Mutex<Exchange>,
    /// Set when the client exited while the request was in flight.
    pub cancelled: AtomicBool,
    /// Provider authority recorded by `BIND_OFD` for a nested `FORWARD`.
    pub binding: Mutex<Option<RequestBinding>>,
    /// Mount id and exact OFD installed by the last `OPEN_FINAL` reply.
    pub fsnode_attach: Mutex<Option<(u64, Handle)>>,
    /// Managed page stage for a kernel-issued provider page request.
    pub managed: Mutex<Option<crate::syscall::file_backing::ManagedPageRequest>>,
    /// An internal reply never publishes objects or bytes through a user response.
    pub(crate) internal: Option<InternalReply>,
    /// Response status (0 or positive errno).
    pub status: AtomicI32,
    /// Result length reported by the server.
    pub result_len: AtomicU64,
    /// Thread that submitted the request (`0` when there is no thread context).
    pub client_tid: u32,
    /// Server thread that received the request (`0` until delivery).
    ///
    /// Non-zero exactly while the client -> server donation edge exists, so it is both the edge
    /// owner marker and the id to remove on completion.
    pub server_tid: AtomicU32,
    /// Client waiters.
    pub waiters: WaitQueue,
}

// A queued request including Shared's two counters must fit the 2 KiB slab class.
const _: () = assert!(size_of::<PendingRequest>() + 2 * size_of::<usize>() <= 2048);

impl PendingRequest {
    /// Create a request. `packet` already carries the request fields; capture addresses are
    /// filled in when the server receives the request.
    pub fn new(
        client: Arc<Process>,
        server: Arc<Process>,
        file: Option<Shared<SchemeFile>>,
        opcode: Opcode,
        packet: SchemePacket,
        buffers: RequestBuffers,
    ) -> Result<Shared<Self>, Errno> {
        Self::new_with_stamp(client, server, file, opcode, packet, buffers, None)
    }

    /// Create a request with an explicit caller stamp.
    ///
    /// `Some(stamp)` is used by the broker's `FORWARD`: the authenticated stamp of the live
    /// parent request is copied directly into the child admission, never through the
    /// thread-local delegation slot, so a failed child cannot taint the next request.
    pub fn new_with_stamp(
        client: Arc<Process>,
        server: Arc<Process>,
        file: Option<Shared<SchemeFile>>,
        opcode: Opcode,
        packet: SchemePacket,
        buffers: RequestBuffers,
        stamp: Option<CreationStamp>,
    ) -> Result<Shared<Self>, Errno> {
        let storage = SharedReservation::reserve().map_err(|_| Errno::ENOMEM)?;
        Ok(Self::construct(
            storage, client, server, file, opcode, packet, buffers, stamp, None,
        ))
    }

    pub(crate) fn new_internal(
        client: &Arc<Process>,
        file: &Shared<SchemeFile>,
        packet: SchemePacket,
        buffers: RequestBuffers,
        contract: InternalReply,
    ) -> Result<Shared<Self>, Errno> {
        let storage = SharedReservation::reserve().map_err(|_| Errno::ENOMEM)?;
        Ok(Self::construct(
            storage,
            Arc::clone(client),
            Arc::clone(&file.server),
            Some(file.clone()),
            contract.opcode(),
            packet,
            buffers,
            None,
            Some(contract),
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn construct(
        storage: SharedReservation<Self>,
        client: Arc<Process>,
        server: Arc<Process>,
        file: Option<Shared<SchemeFile>>,
        opcode: Opcode,
        packet: SchemePacket,
        buffers: RequestBuffers,
        stamp: Option<CreationStamp>,
        internal: Option<InternalReply>,
    ) -> Shared<Self> {
        let dtrace = if crate::syscall::dtrace::capture::enabled() {
            crate::syscall::dtrace::context::stamp(
                &client,
                &server,
                crate::sched::current_thread().map_or(0, |t| t.tid),
                packet.request_id,
                u32::from(opcode.as_u16()),
            )
        } else {
            crate::syscall::dtrace::RequestTrace::EMPTY
        };
        // Register the submitting thread's base priority now; a later delivery opens the call
        // edge from this client to the receiving server thread (L6).
        let client_tid = crate::sched::current_thread().map_or(0, |thread| {
            crate::sync::register_thread(&thread);
            thread.tid
        });
        LIVE_REQUESTS.fetch_add(1, Ordering::Relaxed);
        let stamp = stamp
            .or_else(|| router::take_delegation(client_tid))
            .unwrap_or_else(|| {
                let ids = client.ids.lock();
                CreationStamp {
                    uid: ids.uid,
                    euid: ids.euid,
                    gid: ids.gid,
                    egid: ids.egid,
                    group_count: ids.group_count.min(MAX_GROUPS as u32),
                    groups: ids.groups,
                    umask: client.umask(),
                    mode: packet.mode,
                }
            });
        let info = RequestInfo {
            file_id: packet.file_id,
            trace_id: packet.trace_id,
            buffer_len: packet.buffer_len,
            response_len: packet.response_len,
        };
        // All delivery fields are known before publication. Captures retain
        // their addresses until the request is retired.
        let mut packet = packet;
        if packet.trace_id == 0 && dtrace.generation != 0 {
            packet.trace_id = dtrace.record.root;
        }
        if let Some(buffer) = buffers.buffer.as_ref() {
            packet.buffer_addr = buffer.address();
        }
        if let Some(response) = buffers.response.as_ref() {
            packet.response_addr = response.address();
        }
        packet.uid = stamp.uid;
        packet.euid = stamp.euid;
        packet.gid = stamp.gid;
        packet.egid = stamp.egid;
        packet.group_count = stamp.group_count;
        packet.groups = stamp.groups;
        packet.mode = stamp.mode;
        packet.umask = stamp.umask;
        storage.init(Self {
            dtrace,
            id: packet.request_id,
            client,
            server,
            file,
            opcode,
            info,
            stamp,
            buffers: Mutex::new(buffers),
            done: AtomicBool::new(false),
            completion: Mutex::new(Exchange {
                packet: Some(packet),
                payload: None,
                grant: None,
            }),
            cancelled: AtomicBool::new(false),
            binding: Mutex::new(None),
            fsnode_attach: Mutex::new(None),
            managed: Mutex::new(None),
            internal,
            status: AtomicI32::new(0),
            result_len: AtomicU64::new(0),
            client_tid,
            server_tid: AtomicU32::new(0),
            waiters: WaitQueue::new(),
        })
    }

    /// Encode directly from the request slot, before touching user memory.
    fn encode_request(&self, out: &mut [u8]) -> Result<(), Errno> {
        let exchange = self.completion.lock();
        if self.done.load(Ordering::Acquire) {
            return Err(Errno::EIO);
        }
        protocol::encode(exchange.packet.as_ref().ok_or(Errno::EIO)?, out)
            .map_err(|_| Errno::EPROTO)
    }

    /// Return the original input and output limits, even during a racing SEND.
    pub fn capacities(&self) -> (u64, u64) {
        (self.info.buffer_len, self.info.response_len)
    }

    pub(crate) fn take_kernel_grant(&self) -> Result<KernelGrant, Errno> {
        self.completion.lock().grant.take().ok_or(Errno::EPROTO)
    }

    /// Only read a published reply. A failed request never echoes its input.
    pub fn response(&self) -> Result<SchemePacket, Errno> {
        if !self.done.load(Ordering::Acquire) {
            return Err(Errno::EIO);
        }
        self.completion.lock().packet.ok_or(Errno::EIO)
    }

    /// Complete the request, release captures and wake the client.
    ///
    /// Exactly one contender claims completion under `completion`; a late reply races a
    /// cancellation or a peer's teardown but never produces a second status, copy-back or
    /// release. `done` is published after the terminal values and the buffers are settled, so a
    /// waiter that observes it also observes the status, the length and the copied-back bytes.
    pub fn complete(&self, status: i32, result_len: u64, response: Option<SchemePacket>) {
        self.complete_inner(status, result_len, response, 0, None, false);
    }

    /// Stage one network payload report for the reply that completes this request.
    pub fn stage_net_payload(&self, payload: [u64; 2]) -> Result<(), Errno> {
        let mut pending = self.completion.lock();
        if self.done.load(Ordering::Acquire) || self.cancelled.load(Ordering::Acquire) {
            return Err(Errno::ESRCH);
        }
        if pending.payload.is_some() {
            return Err(Errno::EALREADY);
        }
        pending.payload = Some(payload);
        Ok(())
    }

    /// Complete with the actual sender TID; the existing claim remains the single winner.
    pub(crate) fn complete_at(
        &self,
        status: i32,
        result_len: u64,
        response: Option<SchemePacket>,
        sender: u32,
        grant: Option<KernelGrant>,
    ) -> bool {
        self.complete_inner(status, result_len, response, sender, grant, false)
    }

    fn complete_inner(
        &self,
        status: i32,
        result_len: u64,
        response: Option<SchemePacket>,
        sender: u32,
        grant: Option<KernelGrant>,
        cancelled: bool,
    ) -> bool {
        let mut managed;
        let captures;
        {
            let mut exchange = self.completion.lock();
            if self.done.load(Ordering::Acquire) {
                return false;
            }
            self.cancelled.store(cancelled, Ordering::Release);
            managed = if self.opcode == Opcode::Call && self.file.is_none() {
                self.managed.lock().take()
            } else {
                None
            };
            let status = managed.as_mut().map_or(status, |page| {
                page.complete(status, self.cancelled.load(Ordering::Acquire))
            });
            self.status.store(status, Ordering::Release);
            self.result_len.store(result_len, Ordering::Release);
            exchange.packet = response;
            exchange.grant = grant;
            let mut buffers = self.buffers.lock();
            captures = if cancelled {
                // The client is gone. Keep the copy-backed frames mapped until the server retires
                // the request; a server still touching the buffer must see live kernel-owned
                // memory.
                buffers.cancel_copy_back();
                [None, None]
            } else {
                buffers.copy_back(status, result_len);
                buffers.take_captures()
            };
            drop(buffers);
            if let Some(reported) = exchange.payload.take()
                && !cancelled
                && response.is_some()
                && let Some([rx, tx]) =
                    protocol::accounted_payload(self.opcode, status, result_len, reported)
            {
                self.client.usage.net[0].fetch_add(rx, Ordering::Relaxed);
                self.client.usage.net[1].fetch_add(tx, Ordering::Relaxed);
            }
            crate::syscall::dtrace::context::request_event(
                self.dtrace,
                if cancelled { 7 } else { 6 },
                sender,
                status,
                if cancelled {
                    3
                } else if response.is_some() {
                    1
                } else {
                    2
                },
            );
            self.done.store(true, Ordering::Release);
        }
        drop(captures);
        // Last use can wake the provider and enqueue delayed writeback.
        // No IPC completion lock may be held across that handoff.
        drop(managed);
        // The call is over (reply, cancellation or either side's death): the client's priority no
        // longer donates to the server.
        self.end_donation();
        // Drop the completed request from the client's outstanding list. One-way requests
        // (CLOSE/DUP) have no waiter to remove them, so without this a long-lived client would
        // accumulate every completed notification in kernel memory.
        self.client
            .client_requests
            .lock()
            .retain(|item| item.id != self.id);
        self.waiters.wake_all();
        true
    }

    /// Release the captured buffers after the server is done with them.
    ///
    /// Idempotent.  A cancelled request deliberately keeps its captures mapped until the server
    /// retires or skips it, because the server may still touch the buffer.  Once that happens the
    /// server-side release must free them even if a dead client thread's abandoned syscall frame
    /// still holds this request's `Shared` (the S40 teardown case).
    pub fn release_captures(&self) {
        let captures = self.buffers.lock().take_captures();
        drop(captures);
    }

    /// Fail the request with `errno`.
    pub fn fail(&self, error: Errno) {
        self.complete(i32::from(error.0), 0, None);
    }

    /// Cancel a request whose client is exiting.
    pub fn cancel(&self) {
        self.cancel_with(Errno::EIO);
    }

    /// Return true when cancellation won and may need to notify a provider that took delivery.
    pub(crate) fn cancel_with(&self, error: Errno) -> bool {
        if !self.complete_inner(i32::from(error.0), 0, None, 0, None, true) {
            return false;
        }
        let withdrawn = if self.internal.is_some() {
            let mut queue = self.server.scheme_queue.lock();
            queue
                .iter()
                .position(|item| item.id == self.id)
                .and_then(|index| queue.remove(index))
        } else {
            None
        };
        if withdrawn.is_some() {
            self.release_captures();
        }
        self.server.scheme_waiters.wake_all();
        withdrawn.is_none()
    }

    /// Open the client -> server donation edge once `server` receives this request.
    ///
    /// Called from the router's delivery path, where both the client's tid (captured at submit)
    /// and the receiving server thread are known. One-way notifications (CLOSE/DUP) have no
    /// blocked client and get no edge. Completion removes the edge, so a request that finishes
    /// between the delivery check and the store is cleaned up by the post-store `done` check.
    pub fn begin_donation(&self, server: &Arc<Thread>) {
        if self.client_tid == 0
            || self.server_tid.load(Ordering::Acquire) != 0
            || matches!(self.opcode, Opcode::Close | Opcode::Dup)
        {
            return;
        }
        if !crate::sync::donation_begin_call(self.client_tid, server) {
            return;
        }
        self.server_tid.store(server.tid, Ordering::Release);
        if self.done.load(Ordering::Acquire) {
            self.end_donation();
        }
    }

    /// Remove the donation edge, if one exists (reply, cancel, client death or server death).
    pub fn end_donation(&self) {
        let server = self.server_tid.swap(0, Ordering::AcqRel);
        if server != 0 {
            crate::sync::donation_end_call(self.client_tid, server);
        }
    }
}

static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_FILE_ID: AtomicU64 = AtomicU64::new(1);

/// Allocate a new request id.
pub fn next_request_id() -> u64 {
    NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed)
}

/// Allocate a new scheme-file id.
pub fn next_file_id() -> u64 {
    NEXT_FILE_ID.fetch_add(1, Ordering::Relaxed)
}

/// Pop one queued server request without holding the lock across completion.
fn pop_queued(
    queue: &Mutex<alloc::collections::VecDeque<Shared<PendingRequest>>>,
) -> Option<Shared<PendingRequest>> {
    queue.lock().pop_front()
}

/// Pop one tracked request without holding the lock across completion.
fn pop_request(
    requests: &Mutex<alloc::vec::Vec<Shared<PendingRequest>>>,
) -> Option<Shared<PendingRequest>> {
    requests.lock().pop()
}

/// K449 diagnostic: total request entries in the per-process scheme, active and client queues.
#[cfg(target_arch = "x86_64")]
pub fn pending_counts() -> (usize, usize, usize) {
    let mut queued = 0usize;
    let mut active = 0usize;
    let mut client = 0usize;
    for process in crate::process::processes() {
        queued = queued.saturating_add(process.scheme_queue.lock().len());
        active = active.saturating_add(process.active_requests.lock().len());
        client = client.saturating_add(process.client_requests.lock().len());
    }
    (queued, active, client)
}

/// Fail pending requests and remove the registry entries of an exiting process.
///
/// Called from `process::notify_exit` before the address space is released, so capture mappings
/// can still be removed.  Every drain is one request at a time: the teardown runs from the page
/// fault/exception/EXIT path on a bounded kernel stack, and a temporary request `Vec` here was
/// part of the S40 stack overflow.  The lock is released before `fail`/`cancel` because completion
/// touches the same client list and the request waits.
pub fn on_process_exit(process: &Arc<Process>) {
    // S38/S39: the process-exit close hook runs on every architecture.  Clear the dying
    // process's event registrations before its handle table is replaced, so no registration
    // survives the keys it was registered against.
    crate::event::on_process_exit(process);
    // S33 leak evidence: the exiting process's outstanding client requests. A completed request
    // is removed from the list, so a long OPEN/CLOSE/DUP loop leaves this at zero; the fixture
    // prints it for the loop client. Gated by a boot command-line flag like s24/s25.
    if crate::memory::paging::cmdline()
        .split_ascii_whitespace()
        .any(|token| token == "s33-ipccheck")
    {
        let outstanding = process.client_requests.lock().len();
        crate::kprintln!("s33: {} outstanding={}", process.path, outstanding);
    }

    registry::on_process_exit(process);
    // A deferred last-close notice for a dead server has no receiver; drop it before it keeps
    // the dead processes alive through its two `Arc<Process>` fields.
    router::on_process_exit(process);

    while let Some(request) = pop_queued(&process.scheme_queue) {
        request.fail(Errno::EIO);
        request.release_captures();
    }

    while let Some(request) = pop_request(&process.active_requests) {
        request.fail(Errno::EIO);
        request.release_captures();
    }

    while let Some(request) = pop_request(&process.client_requests) {
        if request.opcode == Opcode::Dup {
            // A DUP still in the server queue belonged to a descriptor that died with this
            // client; remove it and roll the server reference back. A delivered DUP stays with
            // the server and its reference is released by the CLOSE notification.
            if router::withdraw_undelivered_dup(&request) {
                request.fail(Errno::EIO);
                request.release_captures();
            }
            continue;
        }
        if request.opcode == Opcode::Close || request.opcode == Opcode::Cancel {
            // Last-close and cancellation notifications must still reach the server after the
            // client is gone, so the server can retire its deferred work.
            continue;
        }
        request.cancel();
    }

    process.scheme_waiters.wake_all();

    // S125 evidence: server slot usage must return to zero, and the global high-water mark
    // shows whether the pool is sized for two captures per concurrent CALL.
    if crate::memory::paging::cmdline()
        .split_ascii_whitespace()
        .any(|token| token == "s125-capturecheck")
    {
        let stats = capture::slot_stats();
        let pool = process.capture_slots.lock().stats();
        crate::kprintln!(
            "s125: exit {} server_captures={} server_capture_peak={} server_pages={} server_page_peak={} active={} global_peak={} page_active={} page_peak={} acquires={} releases={} frames={}",
            process.path,
            pool.captures,
            pool.capture_peak,
            pool.pages,
            pool.page_peak,
            stats.active,
            stats.peak,
            stats.pages,
            stats.page_peak,
            stats.acquires,
            stats.releases,
            capture::frames_in_use()
        );
    }

    // S32 leak probe: capture frames still owned after the process's requests were drained.
    // Zero means every copy-backed capture was released exactly once.
    if crate::memory::paging::cmdline()
        .split_ascii_whitespace()
        .any(|token| token == "s32-capturecheck")
    {
        let stats = crate::memory::frame::stats();
        // The init is the last process to exit; its line is the end-of-test baseline even when
        // an intermediate cancelled capture is deliberately still mapped for an in-flight reply.
        if process.path == "/init" {
            crate::kprintln!(
                "s32: final frames={} free_bytes={}",
                capture::frames_in_use(),
                stats.free_bytes
            );
        }
        crate::kprintln!(
            "s32: capture frames={} free_bytes={}",
            capture::frames_in_use(),
            stats.free_bytes
        );
    }
}

/// Sample S40 after publishing waitability. During IPC teardown the
/// parent is still legitimately asleep on `process.waiters`. A server
/// may retain a cancelled capture until its late reply.
pub(crate) fn report_exit(process: &Process) {
    if crate::memory::paging::cmdline()
        .split_ascii_whitespace()
        .any(|token| token == "s40-teardowncheck")
    {
        crate::kprintln!(
            "s40: exit {} client={} active={} queued={} wait={} scheme={} captures={}",
            process.path,
            process.client_requests.lock().len(),
            process.active_requests.lock().len(),
            process.scheme_queue.lock().len(),
            process.waiters.len(),
            process.scheme_waiters.len(),
            capture::frames_in_use()
        );
    }
}

impl Drop for PendingRequest {
    fn drop(&mut self) {
        LIVE_REQUESTS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Look up a scheme-file object through a handle with the required rights.
pub fn file_from_handle(
    process: &Arc<Process>,
    handle: raven_abi::types::Handle,
    rights: Rights,
) -> Result<Shared<SchemeFile>, Errno> {
    let handles = process.handles.lock();
    match handles.get(handle, rights)? {
        crate::process::handle::Object::SchemeFile(file) => Ok(file.clone()),
        _ => Err(Errno::EBADF),
    }
}
