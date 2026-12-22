// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Scheme server loop, request dispatch and deferred replies.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use core::time::Duration;

use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_ipc::protocol::{
    self, Attachment, MAX_ATTACHMENTS, MAX_DATA, MAX_TRANSFER, OFFSET_EXPLICIT, Opcode,
    PACKET_SIZE, REPLY_HANDLE, SchemePacket,
};
use raven_proto_fs::{Credentials, OpenFlags, Stat};

use crate::kernel::{Kernel, RtKernel};
use crate::sync::SpinLock;

const _: () = assert!(raven_proto_fs::MAX_GROUPS == protocol::MAX_GROUPS);

/// One provider `FsNode` reply: the typed bytes plus an optional OFD attachment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FsNodeOut {
    /// Bytes written into the captured response (the typed header plus any directory records).
    pub written: usize,
    /// An OFD to attach to the client; exactly one for a successful `OPEN_FINAL`.
    pub attach: Option<Handle>,
}

impl FsNodeOut {
    /// A reply with no attachment.
    pub const fn plain(written: usize) -> Self {
        Self {
            written,
            attach: None,
        }
    }
}

/// A handler failure or a deferred reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandlerError {
    /// Complete the request with this errno.
    Errno(Errno),
    /// Keep the request open and complete it later with [`Completer::complete`].
    Defer(u64),
}

impl From<Errno> for HandlerError {
    fn from(error: Errno) -> Self {
        Self::Errno(error)
    }
}

/// The result type of every [`Handler`] method.
pub type HandlerResult<T> = Result<T, HandlerError>;

/// A `CALL` reply, optionally carrying up to four S25 attachments.
///
/// A server that only uses the captured response buffer returns
/// [`CallReply::new`] from [`Handler::call_attach`].  To attach handles it
/// fills `data`/`data_len` (the client-visible inline bytes), calls
/// [`CallReply::attach`], and leaves `written` at zero: the kernel copies the
/// inline data and then the 8-byte `[handle, rights_mask]` pairs into the
/// client response buffer.  For an attachment-free reply the kernel keeps the
/// legacy capture path and only `written` is used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallReply {
    /// Bytes written into the captured response buffer (no-attachment replies).
    pub written: usize,
    /// Inline data copied by the kernel for an attachment reply.
    pub data: [u8; MAX_DATA],
    /// Length of [`CallReply::data`].
    pub data_len: u32,
    /// Server-table handles to attach.
    pub attachments: [Attachment; MAX_ATTACHMENTS],
    /// Number of populated attachments.
    pub attach_count: u32,
    // Local lifetime only; never serialized in the attachment array.
    retained: [bool; MAX_ATTACHMENTS],
}

impl CallReply {
    /// A reply that only uses the conventional captured response buffer.
    pub const fn new(written: usize) -> Self {
        Self {
            written,
            data: [0u8; MAX_DATA],
            data_len: 0,
            attachments: [Attachment {
                handle: 0,
                rights_mask: 0,
            }; MAX_ATTACHMENTS],
            attach_count: 0,
            retained: [false; MAX_ATTACHMENTS],
        }
    }

    /// A reply whose inline data is copied to the client ahead of any handles.
    pub fn with_data(data: &[u8]) -> HandlerResult<Self> {
        if data.len() > MAX_DATA {
            return Err(Errno::E2BIG.into());
        }
        let mut reply = Self::new(0);
        reply.data[..data.len()].copy_from_slice(data);
        reply.data_len = u32::try_from(data.len()).map_err(|_| Errno::E2BIG)?;
        Ok(reply)
    }

    /// Append one server-table handle with a rights-reduction mask.
    /// Dispatch closes the source after the send attempt, even on failure.
    pub fn attach(&mut self, handle: Handle, rights_mask: u32) -> HandlerResult<()> {
        self.append(handle, rights_mask, false)
    }

    /// Attach a source owned by the handler, e.g. a subscription which
    /// the provider continues to signal. The handler must keep it live
    /// through SEND and close it itself. Use an owned duplicate instead
    /// if another thread could close it before the reply is delivered.
    pub fn attach_retained(&mut self, handle: Handle, rights_mask: u32) -> HandlerResult<()> {
        self.append(handle, rights_mask, true)
    }

    fn append(&mut self, handle: Handle, rights_mask: u32, retained: bool) -> HandlerResult<()> {
        let index = usize::try_from(self.attach_count).map_err(|_| Errno::E2BIG)?;
        if index >= MAX_ATTACHMENTS {
            return Err(Errno::E2BIG.into());
        }
        self.attachments[index] = Attachment {
            handle: handle.0,
            rights_mask,
        };
        self.retained[index] = retained;
        self.attach_count = u32::try_from(index + 1).map_err(|_| Errno::E2BIG)?;
        Ok(())
    }
}

/// A request received by [`Server::poll`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Packet {
    /// Server-side request handle used by `SEND`.
    pub handle: Handle,
    /// Decoded S11 packet.
    pub packet: SchemePacket,
}

impl Packet {
    /// The request's inline or captured bytes.
    ///
    /// A router uses this before dispatch to classify a `CALL`; the capture is
    /// valid in the server's address space for the request lifetime.
    pub fn request_bytes(&self) -> Result<&[u8], Errno> {
        if self.packet.buffer_len == 0 {
            Ok(self.packet.data_bytes())
        } else {
            request_buffer(&self.packet)
        }
    }
}

/// The result of [`Handler::open`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opened {
    /// A server-chosen file id, returned as the response cookie.
    File(u64),
    /// A handle to attach to the response (`REPLY_HANDLE`, S25).
    Attach(Handle),
    /// Attach with a nonzero rights ceiling (zero means unrestricted on the wire).
    AttachMasked(Handle, core::num::NonZeroU32),
}

impl Opened {
    /// Restrict the client's rights independently of the server's transfer right.
    pub fn attach_with_rights(
        handle: Handle,
        rights: raven_abi::types::Rights,
    ) -> Result<Self, Errno> {
        let mask = core::num::NonZeroU32::new(rights.0).ok_or(Errno::EINVAL)?;
        Ok(Self::AttachMasked(handle, mask))
    }

    fn mask(self) -> u32 {
        match self {
            Self::AttachMasked(_, mask) => mask.get(),
            _ => 0,
        }
    }
}

/// Per-request context passed to the handler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ctx {
    /// Server-side request handle.
    pub request: Handle,
    /// Convenience token generated by the server; a handler may return it in
    /// [`HandlerError::Defer`].
    pub token: u64,
    /// Captured request buffer length (zero when absent).
    pub buffer_len: u64,
    /// Captured response buffer length (zero when absent).
    pub response_len: u64,
    /// Caller credentials attached by the kernel.
    pub credentials: Credentials,
    /// Length of the per-process root prefix in the `Open` path; zero means unrooted (K224).
    pub root_len: u32,
    /// Broker proxy id of the directory base for a relative `OPEN_AT` (`0` when none).
    pub base_proxy: u64,
    /// Broker proxy id of the pinned root anchor (`0` when unrooted).
    pub root_proxy: u64,
    /// Trace id stamped on the request by the kernel; zero means "not traced" (`R-OBS-6`).
    pub trace_id: u64,
}

impl Ctx {
    /// Apply this served request's authenticated caller context to the next scheme request this
    /// thread submits.
    ///
    /// A namespace broker (`vfsd`) calls this immediately before forwarding a create to the
    /// backing filesystem, so the backing server authenticates the original caller rather than
    /// the broker. Possession of the live request handle is the delegation right; the kernel
    /// refuses a handle the caller does not serve or does not hold with `WRITE`.
    pub fn delegate(&self) -> Result<(), Errno> {
        delegate(self.request)
    }
}

/// Apply the served request's authenticated caller context to the next scheme request this
/// thread submits. This is the broker API used by [`Ctx::delegate`] and by call paths that keep
/// only the request handle.
pub fn delegate(request: Handle) -> Result<(), Errno> {
    let value = crate::sys::syscall6(
        raven_abi::syscall::PROC_DELEGATE,
        request.0 as usize,
        0,
        0,
        0,
        0,
        0,
    );
    Errno::from_ret(value).map(|_| ())
}

/// A scheme server handler.
///
/// Every method defaults to `-ENOSYS`. Return `Err(HandlerError::Defer(token))` from any method to
/// keep the request open; the same token is later passed to [`Completer::complete`]. Tokens must
/// be unique among the requests currently deferred by one server.
pub trait Handler {
    /// Provider-facing typed node operation (opcode 12).
    ///
    /// The request is the `raven-proto-fs::fsnode` record carried in the packet's inline data;
    /// the reply is one 64-byte inline record. The default is `ENOSYS` until a provider opts in.
    fn fsnode(&mut self, request: &[u8], response: &mut [u8], ctx: &Ctx) -> HandlerResult<usize> {
        let _ = (request, response, ctx);
        Err(Errno::ENOSYS.into())
    }

    /// Provider `FsNode` reply with an optional OFD attachment.
    ///
    /// The default forwards to [`Handler::fsnode`] and attaches nothing. A provider implements
    /// this for `OPEN_FINAL` when it has minted the exact OFD with `OPEN_NODE`.
    fn fsnode_out(
        &mut self,
        request: &[u8],
        response: &mut [u8],
        ctx: &Ctx,
    ) -> HandlerResult<FsNodeOut> {
        self.fsnode(request, response, ctx).map(FsNodeOut::plain)
    }

    /// Open `path` (relative to the server root) with raw S11 wire flags.
    ///
    /// This is the pre-K66 entry point kept for servers that still interpret the
    /// legacy `READ`/`WRITE`/`CREATE` bits themselves.  New servers override
    /// [`Handler::open_with`] instead; the default implementation validates the
    /// wire flags and forwards the raw bits here.
    fn open(&mut self, path: &str, flags: u32, mode: u32, ctx: &Ctx) -> HandlerResult<Opened> {
        let _ = (path, flags, mode, ctx);
        Err(Errno::ENOSYS.into())
    }

    /// Open a byte path; the default requires UTF-8 and defers to [`Handler::open_with`].
    ///
    /// The R05 broker overrides this to resolve non-UTF-8 components. A captured OPEN carries
    /// the exact bytes in the request buffer; the inline path is used only for legacy callers.
    fn open_bytes(
        &mut self,
        path: &[u8],
        flags: OpenFlags,
        mode: u32,
        ctx: &Ctx,
    ) -> HandlerResult<Opened> {
        let path = core::str::from_utf8(path).map_err(|_| Errno::EINVAL)?;
        self.open_with(path, flags, mode, ctx)
    }

    /// Open `path` with validated K66 open flags and the create mode.
    ///
    /// `mode` is the requested creation mode from the `Open` packet when
    /// `flags.create()` is set; it is zero otherwise. A server must not apply
    /// its own fixed mode: the authenticated mask is applied at inode creation.
    fn open_with(
        &mut self,
        path: &str,
        flags: OpenFlags,
        mode: u32,
        ctx: &Ctx,
    ) -> HandlerResult<Opened> {
        self.open(path, u32::from(flags.to_wire()), mode, ctx)
    }

    /// Read from `file` at `offset` into `buffer`.
    fn read(&mut self, file: u64, offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
        let _ = (file, offset, buffer);
        Err(Errno::ENOSYS.into())
    }

    /// Write `buffer` to `file` at `offset`.
    fn write(&mut self, file: u64, offset: u64, buffer: &[u8]) -> HandlerResult<usize> {
        let _ = (file, offset, buffer);
        Err(Errno::ENOSYS.into())
    }

    /// Positional read at `offset`; the open-file-description cursor must not move (PG-22).
    fn pread(&mut self, file: u64, offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
        let _ = (file, offset, buffer);
        Err(Errno::ENOSYS.into())
    }

    /// Positional write at `offset`; the open-file-description cursor must not move (PG-22).
    fn pwrite(&mut self, file: u64, offset: u64, buffer: &[u8]) -> HandlerResult<usize> {
        let _ = (file, offset, buffer);
        Err(Errno::ENOSYS.into())
    }

    /// Move the sequential cursor and return the new offset (PG-22).
    fn seek(&mut self, file: u64, offset: i64, whence: u32) -> HandlerResult<u64> {
        let _ = (file, offset, whence);
        Err(Errno::ENOSYS.into())
    }

    /// Close `file`.
    fn close(&mut self, file: u64) -> HandlerResult<()> {
        let _ = file;
        Err(Errno::ENOSYS.into())
    }

    /// Duplicate `file`, returning the new server file id.
    fn dup(&mut self, file: u64) -> HandlerResult<u64> {
        let _ = file;
        Err(Errno::ENOSYS.into())
    }

    /// Stat `file`.
    fn fstat(&mut self, file: u64) -> HandlerResult<Stat> {
        let _ = file;
        Err(Errno::ENOSYS.into())
    }

    /// Typed `CALL` on `file`; `request` and `response` are captured client buffers.
    fn call(&mut self, file: u64, request: &[u8], response: &mut [u8]) -> HandlerResult<usize> {
        let _ = (file, request, response);
        Err(Errno::ENOSYS.into())
    }

    /// Typed `CALL` with optional S25 reply attachments.
    ///
    /// The default forwards to [`Handler::call`] and attaches nothing, so
    /// existing servers keep their behaviour.  A server that returns handles
    /// fills a [`CallReply`] instead of writing the whole reply through the
    /// captured buffer.
    fn call_attach(
        &mut self,
        file: u64,
        request: &[u8],
        response: &mut [u8],
    ) -> HandlerResult<CallReply> {
        Ok(CallReply::new(self.call(file, request, response)?))
    }

    /// Read with the per-request context.
    fn read_with(
        &mut self,
        file: u64,
        offset: u64,
        buffer: &mut [u8],
        ctx: &Ctx,
    ) -> HandlerResult<usize> {
        let _ = ctx;
        self.read(file, offset, buffer)
    }

    /// Positional read with the per-request context.
    fn pread_with(
        &mut self,
        file: u64,
        offset: u64,
        buffer: &mut [u8],
        ctx: &Ctx,
    ) -> HandlerResult<usize> {
        let _ = ctx;
        self.pread(file, offset, buffer)
    }

    /// Write with the per-request context.
    fn write_with(
        &mut self,
        file: u64,
        offset: u64,
        buffer: &[u8],
        ctx: &Ctx,
    ) -> HandlerResult<usize> {
        let _ = ctx;
        self.write(file, offset, buffer)
    }

    /// Positional write with the per-request context.
    fn pwrite_with(
        &mut self,
        file: u64,
        offset: u64,
        buffer: &[u8],
        ctx: &Ctx,
    ) -> HandlerResult<usize> {
        let _ = ctx;
        self.pwrite(file, offset, buffer)
    }

    /// Seek with the per-request context.
    fn seek_with(&mut self, file: u64, offset: i64, whence: u32, ctx: &Ctx) -> HandlerResult<u64> {
        let _ = ctx;
        self.seek(file, offset, whence)
    }

    /// Close with the per-request context.
    fn close_with(&mut self, file: u64, ctx: &Ctx) -> HandlerResult<()> {
        let _ = ctx;
        self.close(file)
    }

    /// Duplicate with the per-request context.
    fn dup_with(&mut self, file: u64, ctx: &Ctx) -> HandlerResult<u64> {
        let _ = ctx;
        self.dup(file)
    }

    /// Stat with the per-request context.
    fn fstat_with(&mut self, file: u64, ctx: &Ctx) -> HandlerResult<Stat> {
        let _ = ctx;
        self.fstat(file)
    }

    /// Typed `CALL` with attachments and the per-request context.
    fn call_with(
        &mut self,
        file: u64,
        request: &[u8],
        response: &mut [u8],
        ctx: &Ctx,
    ) -> HandlerResult<CallReply> {
        let _ = ctx;
        self.call_attach(file, request, response)
    }

    /// Cancel a request currently deferred under `token` (PG-9).
    ///
    /// Remove the handler's deferred work and return the final result for the original request:
    /// `Ok(count)` for a short successful completion, or `Err(EINTR)` when interrupted. `ENOSYS`
    /// means cancellation is unsupported and leaves the original request deferred; `ENOENT` means
    /// another completion path already owns it.
    fn cancel(&mut self, token: u64, ctx: &Ctx) -> HandlerResult<usize> {
        let _ = (token, ctx);
        Err(Errno::ENOSYS.into())
    }
}

struct Deferred {
    token: u64,
    request: Handle,
    packet: SchemePacket,
}

/// One reply's response fields, grouped to keep `send_response` readable.
struct Reply<'a> {
    result: Result<(), Errno>,
    server_cookie: Option<u64>,
    /// New file offset for a `Seek` reply.
    offset: Option<u64>,
    result_len: usize,
    data: Option<[u8; 64]>,
    attachments: &'a [Attachment],
}

impl<'a> Reply<'a> {
    const fn ok() -> Self {
        Self {
            result: Ok(()),
            server_cookie: None,
            offset: None,
            result_len: 0,
            data: None,
            attachments: &[],
        }
    }

    const fn error(error: Errno) -> Self {
        Self {
            result: Err(error),
            server_cookie: None,
            offset: None,
            result_len: 0,
            data: None,
            attachments: &[],
        }
    }

    const fn cookie(mut self, cookie: u64) -> Self {
        self.server_cookie = Some(cookie);
        self
    }

    const fn len(mut self, length: usize) -> Self {
        self.result_len = length;
        self
    }

    const fn new_offset(mut self, offset: u64) -> Self {
        self.offset = Some(offset);
        self
    }

    const fn data(mut self, data: [u8; 64]) -> Self {
        self.data = Some(data);
        self
    }

    const fn attach(mut self, attachments: &'a [Attachment]) -> Self {
        self.attachments = attachments;
        self
    }
}

struct ServerShared<K: Kernel> {
    kernel: K,
    provider: Handle,
    deferred: SpinLock<Vec<Deferred>>,
    next_token: AtomicU64,
}

/// A running scheme server.
pub struct Server<K: Kernel = RtKernel> {
    shared: Arc<ServerShared<K>>,
}

/// A cloneable dispatcher for one server.
///
/// The receive loop may hand packets to worker threads; every worker uses this
/// handle so the server-side request table, deferred replies and token
/// sequence stay shared without sharing a mutable `Server`.
pub struct Dispatcher<K: Kernel = RtKernel> {
    shared: Arc<ServerShared<K>>,
}

/// Same-thread diagnostic request binding, scoped to a single dispatch.
pub struct RequestTraceScope<'a, K: Kernel> {
    kernel: &'a K,
    cookie: u64,
    not_send: core::marker::PhantomData<alloc::rc::Rc<()>>,
}

impl<K: Kernel> Drop for RequestTraceScope<'_, K> {
    fn drop(&mut self) {
        if self.cookie != 0 {
            let _ = self.kernel.trace_unbind(self.cookie);
        }
    }
}

impl<K: Kernel> Clone for Dispatcher<K> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl Server<RtKernel> {
    /// Register `name` using the real syscall implementation.
    pub fn register(name: &str) -> Result<Self, Errno> {
        Self::register_with(RtKernel, name)
    }
}

impl<K: Kernel> Server<K> {
    /// Register `name` with a caller-provided kernel implementation.
    pub fn register_with(kernel: K, name: &str) -> Result<Self, Errno> {
        let provider = kernel.scheme_register_handle(name)?;
        Ok(Self {
            shared: Arc::new(ServerShared {
                kernel,
                provider,
                deferred: SpinLock::new(Vec::new()),
                next_token: AtomicU64::new(1),
            }),
        })
    }

    /// The owned `SchemeServer` handle from registration.
    pub fn provider_handle(&self) -> Handle {
        self.shared.provider
    }

    /// A cloneable handle for completing deferred replies.
    pub fn completer(&self) -> Completer<K> {
        Completer {
            shared: Arc::clone(&self.shared),
        }
    }

    /// A cloneable dispatcher for worker threads.
    pub fn dispatcher(&self) -> Dispatcher<K> {
        Dispatcher {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Receive one request, waiting at most `timeout`.
    ///
    /// The real S11 `RECV` has no timeout and blocks until a request arrives; see
    /// [`Kernel::recv_timeout`]. Fake kernels used by host tests honor the timeout.
    pub fn poll(&mut self, timeout: Option<Duration>) -> Option<Packet> {
        let mut bytes = [0u8; PACKET_SIZE];
        let millis = timeout
            .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(u64::MAX);
        let handle = self
            .shared
            .kernel
            .recv_timeout(&mut bytes, millis)
            .ok()
            .flatten()?;
        let packet = protocol::decode(&bytes).ok()?;
        if packet.validate(false).is_err() {
            return None;
        }
        Some(Packet { handle, packet })
    }

    /// Run forever, dispatching requests to `handler`.
    pub fn run(&mut self, handler: &mut dyn Handler) -> ! {
        loop {
            if let Some(packet) = self.poll(None) {
                let _ = self.dispatch(packet, handler);
            }
        }
    }

    /// Dispatch one request and send its response.
    pub fn dispatch(&mut self, packet: Packet, handler: &mut dyn Handler) -> Result<(), Errno> {
        self.shared.dispatch(packet, handler)
    }
}

impl<K: Kernel> Dispatcher<K> {
    /// A completer for requests this worker deferred.
    pub fn completer(&self) -> Completer<K> {
        Completer {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Dispatch one request from any worker thread and send its response.
    pub fn dispatch(&self, packet: Packet, handler: &mut dyn Handler) -> Result<(), Errno> {
        self.shared.dispatch(packet, handler)
    }

    /// Refuse one request with `error` without invoking a handler.
    pub fn reject(&self, packet: Packet, error: Errno) -> Result<(), Errno> {
        self.shared.send_error(packet.handle, packet.packet, error)
    }

    /// Complete one request that was handled outside [`Dispatcher::dispatch`].
    pub fn complete(&self, packet: Packet, result: Result<usize, Errno>) -> Result<(), Errno> {
        let reply = match result {
            Ok(length) => Reply::ok().len(length),
            Err(error) => Reply::error(error),
        };
        self.shared
            .send_response(packet.handle, packet.packet, reply)
    }
}

impl<K: Kernel> ServerShared<K> {
    /// Bind the current handler thread to the request's captured diagnostic context.
    /// Diagnostic failure never changes the application's result.
    fn request_trace_scope(&self, packet: &Packet) -> RequestTraceScope<'_, K> {
        let cookie = if packet.packet.trace_id != 0 {
            self.kernel.trace_bind(packet.handle).unwrap_or(0)
        } else {
            0
        };
        RequestTraceScope {
            kernel: &self.kernel,
            cookie,
            not_send: core::marker::PhantomData,
        }
    }

    fn dispatch(&self, packet: Packet, handler: &mut dyn Handler) -> Result<(), Errno> {
        let _scope = self.request_trace_scope(&packet);
        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        let ctx = Ctx {
            request: packet.handle,
            token,
            buffer_len: packet.packet.buffer_len,
            response_len: packet.packet.response_len,
            credentials: Credentials::new(
                packet.packet.uid,
                packet.packet.euid,
                packet.packet.gid,
                packet.packet.egid,
                packet.packet.groups,
                packet.packet.group_count,
                packet.packet.umask,
            ),
            root_len: packet.packet.root_len,
            base_proxy: packet.packet.offset,
            root_proxy: packet.packet.root_proxy,
            trace_id: packet.packet.trace_id,
        };
        match self.handle(packet.packet, handler, &ctx) {
            Ok(()) => Ok(()),
            Err(HandlerError::Defer(token)) => {
                self.deferred.lock().push(Deferred {
                    token,
                    request: packet.handle,
                    packet: packet.packet,
                });
                Ok(())
            }
            Err(HandlerError::Errno(error)) => self.send_error(packet.handle, packet.packet, error),
        }
    }

    fn handle(
        &self,
        request: SchemePacket,
        handler: &mut dyn Handler,
        ctx: &Ctx,
    ) -> HandlerResult<()> {
        let opcode =
            Opcode::from_u16(request.opcode).ok_or_else(|| HandlerError::from(Errno::EPROTO))?;
        match opcode {
            Opcode::Open => {
                let flags = OpenFlags::from_wire(request.flags)
                    .map_err(|_| HandlerError::from(Errno::EINVAL))?;
                let mode = request.mode;
                let path_bytes = if request.buffer_len > 0 {
                    request_buffer(&request)?
                } else {
                    request.path_bytes()
                };
                match handler.open_bytes(path_bytes, flags, mode, ctx)? {
                    Opened::File(id) => {
                        match self.send_response(ctx.request, request, Reply::ok().cookie(id)) {
                            Ok(()) => Ok(()),
                            Err(error) => {
                                // The client died or the delivery was cancelled. Release the
                                // provisional description; no client can close it.
                                let _ = handler.close(id);
                                Err(HandlerError::from(error))
                            }
                        }
                    }
                    opened @ (Opened::Attach(handle) | Opened::AttachMasked(handle, _)) => {
                        let attachments = [Attachment {
                            handle: handle.0,
                            rights_mask: opened.mask(),
                        }];
                        let result = self.send_response(
                            ctx.request,
                            request,
                            Reply::ok().attach(&attachments),
                        );
                        // SEND consumes the server's source handle whether it is delivered or
                        // cancelled; a failed send must not leak the provider OFD.
                        let _ = self.kernel.close(handle);
                        result.map_err(HandlerError::from)
                    }
                }
            }
            Opcode::Read => {
                let mut empty = [];
                let buffer = if request.buffer_len == 0 {
                    &mut empty[..]
                } else {
                    request_buffer_mut(&request)?
                };
                let written = if request.flags & OFFSET_EXPLICIT != 0 {
                    handler.pread_with(request.file_id, request.offset, buffer, ctx)?
                } else {
                    handler.read_with(request.file_id, request.offset, buffer, ctx)?
                };
                if written > buffer.len() {
                    return Err(Errno::EPROTO.into());
                }
                self.send_response(ctx.request, request, Reply::ok().len(written))
                    .map_err(HandlerError::from)
            }
            Opcode::Write => {
                let buffer = if request.buffer_len == 0 {
                    &[][..]
                } else {
                    request_buffer(&request)?
                };
                let written = if request.flags & OFFSET_EXPLICIT != 0 {
                    handler.pwrite_with(request.file_id, request.offset, buffer, ctx)?
                } else {
                    handler.write_with(request.file_id, request.offset, buffer, ctx)?
                };
                if written > buffer.len() {
                    return Err(Errno::EPROTO.into());
                }
                self.send_response(ctx.request, request, Reply::ok().len(written))
                    .map_err(HandlerError::from)
            }
            Opcode::Close => {
                handler.close_with(request.file_id, ctx)?;
                self.send_response(ctx.request, request, Reply::ok())
                    .map_err(HandlerError::from)
            }
            Opcode::Dup => {
                let id = handler.dup_with(request.file_id, ctx)?;
                self.send_response(ctx.request, request, Reply::ok().cookie(id))
                    .map_err(HandlerError::from)
            }
            Opcode::Fstat => {
                let stat = handler.fstat_with(request.file_id, ctx)?;
                let mut data = [0u8; 64];
                stat.encode(&mut data)
                    .map_err(|_| HandlerError::from(Errno::EPROTO))?;
                self.send_response(ctx.request, request, Reply::ok().data(data))
                    .map_err(HandlerError::from)
            }
            Opcode::Seek => {
                let offset = handler.seek_with(
                    request.file_id,
                    request.offset as i64,
                    u32::from(request.flags),
                    ctx,
                )?;
                self.send_response(ctx.request, request, Reply::ok().new_offset(offset))
                    .map_err(HandlerError::from)
            }
            Opcode::FsNode => {
                let request_bytes = if request.buffer_len == 0 {
                    request.data_bytes()
                } else {
                    request_buffer(&request)?
                };
                let mut empty = [];
                let response_bytes = if request.response_len == 0 {
                    &mut empty[..]
                } else {
                    response_buffer_mut(&request)?
                };
                let out = handler.fsnode_out(request_bytes, response_bytes, ctx)?;
                if out.written > response_bytes.len() {
                    return Err(Errno::EPROTO.into());
                }
                if let Some(handle) = out.attach {
                    let attachments = [Attachment {
                        handle: handle.0,
                        rights_mask: 0,
                    }];
                    let result = self.send_response(
                        ctx.request,
                        request,
                        Reply::ok().len(out.written).attach(&attachments),
                    );
                    // SEND clones the attachment into the caller; the server's source handle
                    // must be consumed whether the reply is delivered or cancelled.
                    let _ = self.kernel.close(handle);
                    result.map_err(HandlerError::from)
                } else {
                    self.send_response(ctx.request, request, Reply::ok().len(out.written))
                        .map_err(HandlerError::from)
                }
            }
            Opcode::Cancel => {
                let target = request.offset;
                if target == 0 {
                    return self
                        .send_error(ctx.request, request, Errno::EPROTO)
                        .map_err(HandlerError::from);
                }
                let token = {
                    let deferred = self.deferred.lock();
                    deferred
                        .iter()
                        .find(|item| item.packet.request_id == target)
                        .map(|item| item.token)
                };
                let Some(token) = token else {
                    return self
                        .send_response(ctx.request, request, Reply::ok())
                        .map_err(HandlerError::from);
                };
                let outcome = match handler.cancel(token, ctx) {
                    Err(HandlerError::Errno(Errno::ENOSYS)) => {
                        return self
                            .send_error(ctx.request, request, Errno::ENOSYS)
                            .map_err(HandlerError::from);
                    }
                    Err(HandlerError::Errno(Errno::ENOENT)) => {
                        return self
                            .send_response(ctx.request, request, Reply::ok())
                            .map_err(HandlerError::from);
                    }
                    Err(HandlerError::Defer(_)) => {
                        return self
                            .send_error(ctx.request, request, Errno::EPROTO)
                            .map_err(HandlerError::from);
                    }
                    other => other,
                };
                let deferred = {
                    let mut table = self.deferred.lock();
                    table
                        .iter()
                        .position(|item| item.token == token)
                        .map(|index| table.remove(index))
                };
                if let Some(deferred) = deferred {
                    let reply = match outcome {
                        Ok(length) => Reply::ok().len(length),
                        Err(HandlerError::Errno(error)) => Reply::error(error),
                        Err(HandlerError::Defer(_)) => Reply::error(Errno::EPROTO),
                    };
                    let _ = self.send_response(deferred.request, deferred.packet, reply);
                }
                self.send_response(ctx.request, request, Reply::ok())
                    .map_err(HandlerError::from)
            }
            Opcode::Call => {
                // A kernel pager request carries its bounded `PagerPacket` in the inline data
                // area and has no captured client buffer. Normal client CALLs use the capture.
                let request_bytes = if request.buffer_len == 0 {
                    request.data_bytes()
                } else {
                    request_buffer(&request)?
                };
                let mut empty = [];
                let response_bytes = if request.response_len == 0 {
                    &mut empty[..]
                } else {
                    response_buffer_mut(&request)?
                };
                let reply =
                    handler.call_with(request.file_id, request_bytes, response_bytes, ctx)?;
                if reply.written > response_bytes.len() {
                    return Err(Errno::EPROTO.into());
                }
                self.send_call_reply(ctx.request, request, &reply)
                    .map_err(HandlerError::from)
            }
        }
    }

    fn send_error(
        &self,
        request_handle: Handle,
        request: SchemePacket,
        error: Errno,
    ) -> Result<(), Errno> {
        self.send_response(request_handle, request, Reply::error(error))
    }

    fn send_response(
        &self,
        request_handle: Handle,
        request: SchemePacket,
        reply: Reply<'_>,
    ) -> Result<(), Errno> {
        let mut response = request;
        response.buffer_len = 0;
        response.data_len = 0;
        match reply.result {
            Ok(()) => {
                response.status = 0;
                if let Some(cookie) = reply.server_cookie {
                    response.server_cookie = cookie;
                }
                if let Some(offset) = reply.offset {
                    response.offset = offset;
                }
                if let Some(data) = reply.data {
                    response.data = data;
                    response.data_len = 64;
                } else {
                    response.buffer_len = u64::try_from(reply.result_len).unwrap_or(u64::MAX);
                }
            }
            Err(error) => {
                response.status = i32::from(error.0);
            }
        }
        if !reply.attachments.is_empty() && response.opcode == Opcode::Open.as_u16() {
            // S25: an OPEN that carries an attached OFD marks the reply so the kernel replaces
            // the provisional description with the installed handle.
            response.flags |= REPLY_HANDLE;
        }
        let mut bytes = [0u8; PACKET_SIZE];
        protocol::encode(&response, &mut bytes).map_err(|_| Errno::EPROTO)?;
        if reply.attachments.is_empty() {
            self.kernel.send(request_handle, &bytes)
        } else {
            self.kernel
                .send_attach(request_handle, &bytes, reply.attachments)
        }
    }

    fn send_attached_call(
        &self,
        request_handle: Handle,
        request: SchemePacket,
        reply: &CallReply,
    ) -> Result<(), Errno> {
        let count = usize::try_from(reply.attach_count).map_err(|_| Errno::E2BIG)?;
        if count == 0 || count > MAX_ATTACHMENTS {
            return Err(Errno::E2BIG);
        }
        let data_len = usize::try_from(reply.data_len).map_err(|_| Errno::E2BIG)?;
        if data_len > MAX_DATA {
            return Err(Errno::E2BIG);
        }
        let mut response = request;
        response.status = 0;
        response.buffer_len = 0;
        response.data_len = reply.data_len;
        response.data = reply.data;
        let mut bytes = [0u8; PACKET_SIZE];
        protocol::encode(&response, &mut bytes).map_err(|_| Errno::EPROTO)?;
        self.kernel
            .send_attach(request_handle, &bytes, &reply.attachments[..count])
    }

    fn send_call_reply(
        &self,
        request_handle: Handle,
        request: SchemePacket,
        reply: &CallReply,
    ) -> Result<(), Errno> {
        let count = usize::try_from(reply.attach_count).map_err(|_| Errno::EPROTO)?;
        if count > MAX_ATTACHMENTS
            || usize::try_from(reply.data_len).unwrap_or(usize::MAX) > MAX_DATA
        {
            return Err(Errno::EPROTO);
        }
        if count == 0 {
            self.send_response(request_handle, request, Reply::ok().len(reply.written))
        } else {
            let result = self.send_attached_call(request_handle, request, reply);
            for (attachment, retained) in reply.attachments.iter().zip(&reply.retained).take(count)
            {
                if !retained {
                    let _ = self.kernel.handle_close(Handle(attachment.handle));
                }
            }
            result
        }
    }
}

/// A cloneable completion handle for deferred requests.
pub struct Completer<K: Kernel = RtKernel> {
    shared: Arc<ServerShared<K>>,
}

impl<K: Kernel> Clone for Completer<K> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<K: Kernel> Completer<K> {
    fn take(&self, token: u64) -> Result<Deferred, Errno> {
        let mut table = self.shared.deferred.lock();
        let index = table
            .iter()
            .position(|item| item.token == token)
            .ok_or(Errno::EINVAL)?;
        Ok(table.remove(index))
    }

    fn close_cleanup(&self, cleanup: &[Handle]) {
        for handle in cleanup {
            let _ = self.shared.kernel.close(*handle);
        }
    }

    /// Complete a deferred request with a result length or an error.
    pub fn complete(&self, token: u64, result: Result<usize, Errno>) -> Result<(), Errno> {
        let deferred = self.take(token)?;
        let mut response = deferred.packet;
        response.buffer_len = 0;
        response.data_len = 0;
        match result {
            Ok(length) => {
                response.status = 0;
                response.buffer_len = u64::try_from(length).unwrap_or(u64::MAX);
            }
            Err(error) => response.status = i32::from(error.0),
        }
        let mut bytes = [0u8; PACKET_SIZE];
        protocol::encode(&response, &mut bytes).map_err(|_| Errno::EPROTO)?;
        self.shared.kernel.send(deferred.request, &bytes)
    }

    /// Complete a deferred request with a typed [`CallReply`].
    pub fn complete_reply(&self, token: u64, reply: &CallReply) -> Result<(), Errno> {
        let deferred = self.take(token)?;
        self.shared
            .send_call_reply(deferred.request, deferred.packet, reply)
    }

    /// Complete a deferred open and release the source handles after the reply.
    ///
    /// The cleanup list is closed whether the reply is sent or the send fails.
    pub fn complete_opened(
        &self,
        token: u64,
        opened: Opened,
        cleanup: &[Handle],
    ) -> Result<(), Errno> {
        let deferred = self.take(token)?;
        let result = match opened {
            Opened::File(id) => {
                self.shared
                    .send_response(deferred.request, deferred.packet, Reply::ok().cookie(id))
            }
            Opened::Attach(handle) | Opened::AttachMasked(handle, _) => {
                let attachments = [Attachment {
                    handle: handle.0,
                    rights_mask: opened.mask(),
                }];
                self.shared.send_response(
                    deferred.request,
                    deferred.packet,
                    Reply::ok().attach(&attachments),
                )
            }
        };
        self.close_cleanup(cleanup);
        result
    }

    /// Complete a deferred request and release its source handles on every path.
    pub fn complete_with_cleanup(
        &self,
        token: u64,
        result: Result<usize, Errno>,
        cleanup: &[Handle],
    ) -> Result<(), Errno> {
        let completed = self.complete(token, result);
        self.close_cleanup(cleanup);
        completed
    }

    /// Discard a deferred request without replying.
    pub fn cancel(&self, token: u64) -> Result<(), Errno> {
        let _ = self.take(token)?;
        Ok(())
    }

    /// Discard a deferred request and release its source handles.
    pub fn cancel_with_cleanup(&self, token: u64, cleanup: &[Handle]) -> Result<(), Errno> {
        let cancelled = self.cancel(token);
        self.close_cleanup(cleanup);
        cancelled
    }
}

fn checked_buffer(addr: u64, len: u64) -> Result<*mut u8, Errno> {
    if len == 0 {
        return Err(Errno::EINVAL);
    }
    if len > MAX_TRANSFER || addr == 0 {
        return Err(Errno::EFAULT);
    }
    usize::try_from(addr)
        .map(|value| value as *mut u8)
        .map_err(|_| Errno::EFAULT)
}

fn request_buffer(request: &SchemePacket) -> Result<&[u8], Errno> {
    let pointer = checked_buffer(request.buffer_addr, request.buffer_len)?;
    let length = usize::try_from(request.buffer_len).map_err(|_| Errno::EFAULT)?;
    // SAFETY: the S11 kernel maps exactly `buffer_len` bytes of the client buffer at
    // `buffer_addr` in this server's address space for the lifetime of the request. The length
    // is bounded by MAX_TRANSFER and the pointer is non-null.
    Ok(unsafe { core::slice::from_raw_parts(pointer, length) })
}

#[allow(clippy::mut_from_ref)] // the mutable slice is the S11 capture, not the immutable packet.
fn request_buffer_mut(request: &SchemePacket) -> Result<&mut [u8], Errno> {
    let pointer = checked_buffer(request.buffer_addr, request.buffer_len)?;
    let length = usize::try_from(request.buffer_len).map_err(|_| Errno::EFAULT)?;
    // SAFETY: the capture is writable for READ (the kernel created it with `writable = true`) and
    // is exclusively owned by this request in the server's address space.
    Ok(unsafe { core::slice::from_raw_parts_mut(pointer, length) })
}

#[allow(clippy::mut_from_ref)] // the mutable slice is the S11 response capture, not the packet.
fn response_buffer_mut(request: &SchemePacket) -> Result<&mut [u8], Errno> {
    let pointer = checked_buffer(request.response_addr, request.response_len)?;
    let length = usize::try_from(request.response_len).map_err(|_| Errno::EFAULT)?;
    // SAFETY: the second S11 capture is writable for CALL responses and is exclusively owned by
    // this request in the server's address space.
    Ok(unsafe { core::slice::from_raw_parts_mut(pointer, length) })
}
