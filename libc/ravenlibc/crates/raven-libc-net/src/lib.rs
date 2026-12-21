// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Sockets over the `net:` scheme, the resolver seams and the interface calls.
//!
//! The crate translates the BSD socket model onto `raven-proto-net` (doc 12 sections 3.1-3.2,
//! 3.7). Every call is explicit about the two worlds: a `Sock` is a kernel handle token, an
//! `Endpoint` is the wire IPv4 endpoint, and the C-ABI pointer conversion is the shell's.
//! All public methods take `&self`; the socket record table is behind a `RefCell` and the shell
//! supplies the process/thread lock.
//!
//! [`NetBackend`], [`SocketFds`] and [`NetEnv`] are the seams. `FakeNetd` implements them on the
//! host; `backend_platform` and `fdglue` adapt C55. The crate is class P
//! (`#![forbid(unsafe_code)]`), `no_std` plus `alloc`, and never calls a clock, an RNG or the
//! network except through a seam.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::unreachable,
    clippy::todo,
    clippy::unimplemented
)]
#![allow(clippy::arithmetic_side_effects)] // RavenBSD: all lengths and offsets are slice-checked.
#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing
    )
)]

extern crate alloc;

use alloc::vec::Vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, Ordering};

use raven_libc_abi::errno::Errno;
use raven_libc_platform::Handle;
use raven_libc_platform::fd::{InheritedSocket, SocketEndpoint, SocketMeta};
use raven_libc_platform::lock::{Lock, guard};
use raven_proto_net::{Call, Endpoint, IfaceRequest, IfaceResponse};

pub mod addr;
pub mod backend_platform;
pub mod block;
pub mod cmsg;
pub mod dnsio;
pub mod fake;
pub mod fdglue;
pub mod flags;
pub mod iface;
pub mod ifnames;
pub mod itoa;
pub mod mptcp;
pub mod msg;
pub mod netdb;
pub mod opts;
pub mod probe;
pub mod ready;
pub mod record;
pub mod socket;
pub mod unix;

pub use addr::{SockAddr, parse_sockaddr, write_sockaddr};
pub use cmsg::{Cmsg, encode_cmsg, iter_cmsgs, len as cmsg_len, space as cmsg_space};
pub use dnsio::NetDns;
pub use fake::FakeNetd;
pub use iface::{IfAddr, MAX_IFNAME};
pub use ifnames::NetIfNames;
pub use netdb::{getaddrinfo, getnameinfo, make_env};

pub use probe::NetProbe;
pub use record::{SocketRec, SocketState, SocketTable};
pub use socket::{RecvMsg, SendErr};
pub use unix::{NoUnix, UnixBackend};

/// A kernel handle token for one `net:` socket.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Sock(pub u32);

/// The process socket-table lock.
///
/// The shell publishes one `Net` and every method takes `&self`; this lock serialises the
/// `SocketTable` cell only. It is never held across a backend call, a wait or an fd call:
/// `FreeBSD uipc_socket.c::soreceive_generic` keeps the endpoint's own receive lock while it
/// blocks, and unrelated endpoints continue. Here the endpoint lives in netd, so the local
/// identity/metadata table needs only the short critical section.
#[derive(Default)]
pub(crate) struct NetLock {
    held: AtomicBool,
}

impl NetLock {
    /// An unlocked table lock.
    pub(crate) const fn new() -> Self {
        Self {
            held: AtomicBool::new(false),
        }
    }
}

impl Lock for NetLock {
    fn acquire(&self) {
        while self.held.swap(true, Ordering::Acquire) {
            core::hint::spin_loop();
        }
    }

    fn release(&self) {
        self.held.store(false, Ordering::Release);
    }
}

/// A completed `READ`: length, optional datagram source, truncation bit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadDone {
    /// Number of bytes written into the caller's buffer.
    pub len: usize,
    /// Datagram source; `None` for a connected stream or a connected datagram socket.
    pub from: Option<Endpoint>,
    /// Whether the datagram was larger than the buffer (only with [`Caps::udp_trunc_flag`]).
    pub truncated: bool,
}

/// The non-`Err` reply of a `CALL`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallReply {
    /// Success without a body.
    Ok,
    /// An endpoint from `GETSOCKNAME`/`GETPEERNAME`.
    Endpoint(Endpoint),
    /// An integer from `GETSOCKOPT`.
    Value(i32),
    /// A newly accepted socket handle.
    Accepted(Sock),
}

/// One entry passed to [`NetBackend::wait`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WaitItem {
    /// The socket.
    pub sock: Sock,
    /// Wait for readability.
    pub want_read: bool,
    /// Wait for writability.
    pub want_write: bool,
    /// The socket became readable.
    pub got_read: bool,
    /// The socket became writable.
    pub got_write: bool,
    /// An error condition was reported.
    pub got_err: bool,
    /// The peer closed the connection.
    pub got_hup: bool,
}

/// The netd capabilities the implementation switches on (PG-40/41/42).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Caps {
    /// PG-40: `OPEN net:tcp`/`net:udp` without an endpoint; `BIND` port 0 picks a port.
    pub bare_open: bool,
    /// PG-41: `READ` flags bit 1 means the datagram was larger than the buffer.
    pub udp_trunc_flag: bool,
    /// PG-41: UDP `CONNECT` fails `ENETUNREACH` without a route.
    pub udp_route_fail: bool,
    /// PG-41: `ACCEPT` carries the peer endpoint.
    pub accept_peer: bool,
    /// PG-41: `READ_PEEK` is available.
    pub peek_flag: bool,
    /// PG-42: `IfaceInfo.index` is stable.
    pub ifindex: bool,
    /// PG-42: IPv6 endpoints (protocol v2).
    pub ipv6: bool,
}

/// The only way the crate reaches netd.
pub trait NetBackend {
    /// The advertised capability switches.
    fn caps(&self) -> Caps;
    /// `OPEN` a `net:` path.
    fn open(&self, path: &str) -> Result<Sock, Errno>;
    /// `READ` at most `buf.len()` bytes.
    fn read(&self, s: Sock, buf: &mut [u8]) -> Result<ReadDone, Errno>;
    /// `READ_PEEK`: inspect the next data without consuming it.
    ///
    /// The default consumes, so a backend without PG-41 must override this only when it
    /// advertises [`Caps::peek_flag`].
    fn peek(&self, s: Sock, buf: &mut [u8]) -> Result<ReadDone, Errno> {
        self.read(s, buf)
    }
    /// `WRITE` one stream segment or datagram.
    fn write(&self, s: Sock, data: &[u8], to: Option<Endpoint>) -> Result<usize, Errno>;
    /// Send a typed `CALL`.
    fn call(&self, s: Sock, c: Call) -> Result<CallReply, Errno>;
    /// Close a socket handle.
    fn close(&self, s: Sock);
    /// Wait for readiness; `Ok(0)` means the timeout expired.
    fn wait(&self, items: &mut [WaitItem], timeout_ms: Option<u64>) -> Result<usize, Errno>;
    /// Send one interface-control request.
    fn iface(&self, req: IfaceRequest) -> Result<IfaceResponse, Errno>;

    /// Send a `LIST` request and collect the whole stream.
    ///
    /// The wire reply is one `Count` followed by that many `Iface` records; the single-reply
    /// `iface` method cannot express it, so implementations that know the stream override this.
    fn iface_list(&self) -> Result<Vec<IfaceResponse>, Errno> {
        let first = self.iface(IfaceRequest::List)?;
        Ok(alloc::vec![first])
    }

    /// Send one encoded `SOL_MPTCP` control request and receive the raw reply.
    ///
    /// The default rejects the request; a backend that speaks the MPTCP opcode overrides it.
    fn mptcp_control(&self, _s: Sock, _request: &[u8], _reply: &mut [u8]) -> Result<usize, Errno> {
        Err(Errno::ENOPROTOOPT)
    }
}

/// The adapter over the C55 fd table.
pub trait SocketFds {
    /// Keep a handle-producing socket operation out of the exec snapshot
    /// until its handle, event and socket record have all been published.
    type Change<'a>
    where
        Self: 'a;
    /// Enter descriptor-change admission before creating a native handle.
    fn begin_change(&self) -> Result<Self::Change<'_>, Errno>;

    /// Install a pending (`None`) or already-open socket and return the libc fd.
    fn install(&self, s: Option<Sock>, cloexec: bool, nonblock: bool) -> Result<i32, Errno>;
    /// Attach the kernel handle to a pending socket.
    fn attach(&self, ofd: u32, s: Sock);
    /// Attach the notification event that makes the socket `poll`-ready. Backends without an
    /// event source keep the default no-op.
    fn event(&self, _ofd: u32, _s: Sock) {}
    /// Resolve a libc fd.
    fn resolve(&self, fd: i32) -> Result<FdInfo, Errno>;
    /// The last reference to an OFD went away.
    fn release(&self, ofd: u32);
    /// Socket identities restored from the `execve` inheritance block.
    fn inherited(&self) -> Vec<InheritedSocket> {
        Vec::new()
    }
    /// Record the socket identity for the next `execve` inheritance block.
    fn set_meta(&self, _ofd: u32, _meta: SocketMeta) {}
}

/// One resolved fd.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FdInfo {
    /// The OFD token used by the socket record table.
    pub ofd: u32,
    /// The kernel handle, absent for a pending socket.
    pub sock: Option<Sock>,
    /// Whether the descriptor has `O_NONBLOCK`.
    pub nonblock: bool,
}

/// The clock, entropy and wall-clock seam.
pub trait NetEnv {
    /// Milliseconds on an arbitrary monotonic origin.
    fn monotonic_ms(&self) -> u64;
    /// Fill `buf`; `false` means no entropy is available.
    fn entropy(&self, buf: &mut [u8]) -> bool;
    /// Seconds since the Unix epoch.
    fn now_secs(&self) -> i64;
}

/// The socket translation object.
pub struct Net<B: NetBackend, F: SocketFds, E: NetEnv, U: UnixBackend = NoUnix> {
    pub(crate) backend: B,
    pub(crate) fds: F,
    pub(crate) env: E,
    pub(crate) unix: Option<U>,
    pub(crate) table: RefCell<SocketTable>,
    pub(crate) lock: NetLock,
    pub(crate) dns: RefCell<dnsio::DnsState>,
}

impl<B: NetBackend, F: SocketFds, E: NetEnv> Net<B, F, E, NoUnix> {
    /// Build a net layer without an `AF_UNIX` backend (the on-target default).
    pub fn new(backend: B, fds: F, env: E) -> Self {
        Self::with_unix(backend, fds, env, None)
    }
}

impl<B: NetBackend, F: SocketFds, E: NetEnv, U: UnixBackend> Net<B, F, E, U> {
    /// Re-resolve every socket record's cached handle after `fork`.
    ///
    /// The child's `fork_child_inherit` gives each socket OFD a fresh scheme handle. The
    /// `SocketRec.sock` cache is used by later `CALL`s (including the `Call::Event` attach); if
    /// it keeps the parent's handle, those calls can hit the server file after its parent handle
    /// was released (EBADF). The fd's OFD is the authority.
    pub fn refresh_handles(&self) {
        let entries: Vec<(u32, i32)> =
            self.table_read(|table| table.iter().map(|(ofd, rec)| (*ofd, rec.fd)).collect());
        let mut updates: Vec<(u32, Sock)> = Vec::new();
        for (ofd, fd) in entries {
            if let Ok(info) = self.fds.resolve(fd)
                && let Some(sock) = info.sock
            {
                updates.push((ofd, sock));
            }
        }
        self.table_write(|table| {
            for (ofd, sock) in updates {
                if let Some(rec) = table.get_mut(ofd) {
                    rec.sock = Some(sock);
                }
            }
        });
    }
    /// Build a net layer with an optional `AF_UNIX` backend.
    pub fn with_unix(backend: B, fds: F, env: E, unix: Option<U>) -> Self {
        let net = Self {
            backend,
            fds,
            env,
            unix,
            table: RefCell::new(SocketTable::new()),
            lock: NetLock::new(),
            dns: RefCell::new(dnsio::DnsState::default()),
        };
        net.rehydrate_inherited();
        net
    }

    /// Run `f` with the socket table under the table lock.
    pub(crate) fn table_read<R>(&self, f: impl FnOnce(&SocketTable) -> R) -> R {
        let _guard = guard(&self.lock);
        f(&self.table.borrow())
    }

    /// Run `f` with the socket table under the table lock.
    pub(crate) fn table_write<R>(&self, f: impl FnOnce(&mut SocketTable) -> R) -> R {
        let _guard = guard(&self.lock);
        f(&mut self.table.borrow_mut())
    }

    /// Rebuild the socket records for sockets inherited across `execve`.
    ///
    /// The generic fd table restored the OFD, handle and event; this adds the metadata the
    /// socket layer needs (`domain`, `type`, `proto`, state) so `recvmsg`/`sendmsg` and
    /// `getsockopt(SO_TYPE)` work on the inherited descriptor.
    fn rehydrate_inherited(&self) {
        for inherited in self.fds.inherited() {
            let meta = inherited.socket;
            let mut rec = SocketRec::new(
                meta.domain,
                meta.ty,
                meta.proto,
                SocketState::from_code(meta.state),
                inherited.fd,
            );
            rec.sock = (inherited.handle != Handle::NONE).then_some(Sock(inherited.handle.0));
            rec.nonblock = inherited.status & raven_libc_abi::fcntl::O_NONBLOCK as u32 != 0;
            rec.local = meta.local.map(|endpoint| Endpoint {
                ip: endpoint.ip,
                port: endpoint.port,
            });
            rec.peer = meta.peer.map(|endpoint| Endpoint {
                ip: endpoint.ip,
                port: endpoint.port,
            });
            let _ = self.table_write(|table| table.insert(inherited.ofd, rec));
        }
    }

    /// Publish every live socket's identity to the platform OFD for the next `execve`.
    ///
    /// The table key is the OFD, which is the lifetime the metadata belongs to. Resolving the
    /// recorded fd would lose a socket whose original descriptor was closed after `dup2` onto
    /// stdio (the OpenSSH re-exec shape): the OFD still lives on the duplicated fd, but the
    /// original number is gone.
    pub fn sync_meta(&self) -> Result<(), Errno> {
        let entries = self.table_read(|table| {
            let mut entries = Vec::new();
            entries
                .try_reserve_exact(table.len())
                .map_err(|_| Errno::ENOMEM)?;
            for (ofd, rec) in table.iter() {
                entries.push((
                    *ofd,
                    SocketMeta {
                        domain: rec.domain,
                        ty: rec.ty,
                        proto: rec.proto,
                        state: rec.state.code(),
                        local: rec.local.map(|endpoint| SocketEndpoint {
                            ip: endpoint.ip,
                            port: endpoint.port,
                        }),
                        peer: rec.peer.map(|endpoint| SocketEndpoint {
                            ip: endpoint.ip,
                            port: endpoint.port,
                        }),
                    },
                ));
            }
            Ok::<_, Errno>(entries)
        })?;
        for (ofd, meta) in entries {
            self.fds.set_meta(ofd, meta);
        }
        Ok(())
    }

    /// The backend capabilities.
    #[must_use]
    pub fn caps(&self) -> Caps {
        self.backend.caps()
    }

    /// The environment seam.
    #[must_use]
    pub fn env(&self) -> &E {
        &self.env
    }

    /// The backend seam.
    #[must_use]
    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// The fd seam.
    #[must_use]
    pub fn fds(&self) -> &F {
        &self.fds
    }
}

/// Associated `errno` constants for the ABI newtype.
///
/// `raven-libc-abi` expresses the numbers as plain `i32` constants; the net layer wants the
/// typed `Errno` in matches and `Result`s.
pub trait ErrnoExt {
    /// Invalid argument.
    const EINVAL: Errno;
    /// Address family not supported.
    const EAFNOSUPPORT: Errno;
    /// Bad file descriptor.
    const EBADF: Errno;
    /// Try again.
    const EAGAIN: Errno;
    /// No buffer space.
    const ENOBUFS: Errno;
    /// Message too long.
    const EMSGSIZE: Errno;
    /// Socket is not connected.
    const ENOTCONN: Errno;
    /// Broken pipe.
    const EPIPE: Errno;
    /// Connection reset.
    const ECONNRESET: Errno;
    /// Connection refused.
    const ECONNREFUSED: Errno;
    /// Address not available.
    const EADDRNOTAVAIL: Errno;
    /// Already connected.
    const EISCONN: Errno;
    /// Operation in progress.
    const EINPROGRESS: Errno;
    /// Timed out.
    const ETIMEDOUT: Errno;
    /// Operation not supported.
    const EOPNOTSUPP: Errno;
    /// Protocol option not available.
    const ENOPROTOOPT: Errno;
    /// No such device.
    const ENODEV: Errno;
    /// No such device or address.
    const ENXIO: Errno;
    /// Not a socket.
    const ENOTSOCK: Errno;
    /// Destination address required.
    const EDESTADDRREQ: Errno;
    /// Protocol not supported.
    const EPROTONOSUPPORT: Errno;
    /// Socket type not supported.
    const ESOCKTNOSUPPORT: Errno;
    /// I/O error.
    const EIO: Errno;
    /// Protocol error.
    const EPROTO: Errno;
    /// Function not implemented.
    const ENOSYS: Errno;
    /// Too many open files.
    const EMFILE: Errno;
    /// Bad address.
    const EFAULT: Errno;
    /// No memory.
    const ENOMEM: Errno;
    /// Inappropriate ioctl.
    const ENOTTY: Errno;
    /// Network unreachable.
    const ENETUNREACH: Errno;
    /// Name too long.
    const ENAMETOOLONG: Errno;
}

impl ErrnoExt for Errno {
    const EINVAL: Errno = Errno(raven_libc_abi::generated::errno::EINVAL as u16);
    const EAFNOSUPPORT: Errno = Errno(raven_libc_abi::generated::errno::EAFNOSUPPORT as u16);
    const EBADF: Errno = Errno(raven_libc_abi::generated::errno::EBADF as u16);
    const EAGAIN: Errno = Errno(raven_libc_abi::generated::errno::EAGAIN as u16);
    const ENOBUFS: Errno = Errno(raven_libc_abi::generated::errno::ENOBUFS as u16);
    const EMSGSIZE: Errno = Errno(raven_libc_abi::generated::errno::EMSGSIZE as u16);
    const ENOTCONN: Errno = Errno(raven_libc_abi::generated::errno::ENOTCONN as u16);
    const EPIPE: Errno = Errno(raven_libc_abi::generated::errno::EPIPE as u16);
    const ECONNRESET: Errno = Errno(raven_libc_abi::generated::errno::ECONNRESET as u16);
    const ECONNREFUSED: Errno = Errno(raven_libc_abi::generated::errno::ECONNREFUSED as u16);
    const EADDRNOTAVAIL: Errno = Errno(raven_libc_abi::generated::errno::EADDRNOTAVAIL as u16);
    const EISCONN: Errno = Errno(raven_libc_abi::generated::errno::EISCONN as u16);
    const EINPROGRESS: Errno = Errno(raven_libc_abi::generated::errno::EINPROGRESS as u16);
    const ETIMEDOUT: Errno = Errno(raven_libc_abi::generated::errno::ETIMEDOUT as u16);
    const EOPNOTSUPP: Errno = Errno(raven_libc_abi::generated::errno::EOPNOTSUPP as u16);
    const ENOPROTOOPT: Errno = Errno(raven_libc_abi::generated::errno::ENOPROTOOPT as u16);
    const ENODEV: Errno = Errno(raven_libc_abi::generated::errno::ENODEV as u16);
    const ENXIO: Errno = Errno(raven_libc_abi::generated::errno::ENXIO as u16);
    const ENOTSOCK: Errno = Errno(raven_libc_abi::generated::errno::ENOTSOCK as u16);
    const EDESTADDRREQ: Errno = Errno(raven_libc_abi::generated::errno::EDESTADDRREQ as u16);
    const EPROTONOSUPPORT: Errno = Errno(raven_libc_abi::generated::errno::EPROTONOSUPPORT as u16);
    const ESOCKTNOSUPPORT: Errno = Errno(raven_libc_abi::generated::errno::ESOCKTNOSUPPORT as u16);
    const EIO: Errno = Errno(raven_libc_abi::generated::errno::EIO as u16);
    const EPROTO: Errno = Errno(raven_libc_abi::generated::errno::EPROTO as u16);
    const ENOSYS: Errno = Errno(raven_libc_abi::generated::errno::ENOSYS as u16);
    const EMFILE: Errno = Errno(raven_libc_abi::generated::errno::EMFILE as u16);
    const EFAULT: Errno = Errno(raven_libc_abi::generated::errno::EFAULT as u16);
    const ENOMEM: Errno = Errno(raven_libc_abi::generated::errno::ENOMEM as u16);
    const ENOTTY: Errno = Errno(raven_libc_abi::generated::errno::ENOTTY as u16);
    const ENETUNREACH: Errno = Errno(raven_libc_abi::generated::errno::ENETUNREACH as u16);
    const ENAMETOOLONG: Errno = Errno(raven_libc_abi::generated::errno::ENAMETOOLONG as u16);
}

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;
