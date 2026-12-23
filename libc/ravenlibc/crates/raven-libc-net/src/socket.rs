// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The socket translation layer.
use crate::ErrnoExt;

use alloc::vec;
use alloc::vec::Vec;

use raven_libc_abi::errno::Errno;
use raven_libc_abi::socket::{
    AF_INET, AF_INET6, AF_UNIX, MSG_CTRUNC, MSG_DONTWAIT, MSG_NOSIGNAL, MSG_PEEK, MSG_TRUNC,
    MSG_WAITALL, SO_ERROR, SO_LINGER, SO_PEERCRED, SO_REUSEPORT, SOCK_CLOEXEC, SOCK_DGRAM,
    SOCK_NONBLOCK, SOCK_STREAM, SOL_SOCKET,
};
use raven_proto_net::{Call, Endpoint, Shutdown as WireShutdown, SockOpt};

use crate::addr::{SockAddr, parse_sockaddr, write_sockaddr, write_unnamed_unix};
use crate::block::Deadline;
use crate::flags;
use crate::msg::{gather, total_len};
use crate::opts::{self, RecordOption};
use crate::ready::{self, PollInterest};
use crate::record::{SocketRec, SocketState};
use crate::unix::UnixShutdown;
use crate::{CallReply, Caps, Net, NetBackend, NetEnv, Sock, SocketFds, UnixBackend, WaitItem};

/// Returned by `recvmsg`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecvMsg {
    /// Bytes received.
    pub len: usize,
    /// Full source-address length (POSIX truncation rule).
    pub name_len: usize,
    /// Bytes of control data.
    pub control_len: usize,
    /// Output `MSG_*` flags.
    pub flags: i32,
}

/// The `sendmsg` error, with the shell's SIGPIPE decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SendErr {
    /// The errno to report.
    pub errno: Errno,
    /// Whether the shell must raise `SIGPIPE`.
    pub raise_sigpipe: bool,
}

impl<B: NetBackend, F: SocketFds, E: NetEnv, U: UnixBackend> Net<B, F, E, U> {
    /// `socket`.
    pub fn socket(&self, domain: i32, ty: i32, proto: i32) -> Result<i32, Errno> {
        // FreeBSD kern_socket() strips the descriptor flags and then lets socreate() look
        // up the domain; an unknown family is EAFNOSUPPORT before any type validation.
        if domain != AF_INET && domain != AF_INET6 {
            return Err(Errno::EAFNOSUPPORT);
        }
        if domain == AF_INET6 && !self.backend.caps().ipv6 {
            return Err(Errno::EAFNOSUPPORT);
        }
        let (base, cloexec, nonblock) = flags::split_type(ty)?;
        validate_proto(base, proto)?;
        let _change = self.fds.begin_change()?;
        let caps = self.backend.caps();
        let mptcp = proto == crate::mptcp::IPPROTO_MPTCP;
        let (handle, state) = if caps.bare_open || mptcp {
            let mut buffer = [0u8; 16];
            let path = crate::msg::bare_path_proto(proto, base, &mut buffer)?;
            (Some(self.backend.open(path)?), SocketState::Open)
        } else {
            (None, SocketState::Pending)
        };
        let fd = self.fds.install(handle, cloexec, nonblock)?;
        let info = self.fds.resolve(fd)?;
        let mut rec = SocketRec::new(domain, base, proto, state, fd);
        rec.sock = handle;
        rec.nonblock = nonblock || info.nonblock;
        if let Err(error) = self.table_write(|table| table.insert(info.ofd, rec)) {
            if let Some(handle) = handle {
                self.backend.close(handle);
            }
            self.fds.release(info.ofd);
            return Err(error);
        }
        Ok(fd)
    }

    /// `socketpair(AF_UNIX, ...)`.
    pub fn socketpair(&self, domain: i32, ty: i32, proto: i32) -> Result<[i32; 2], Errno> {
        if domain != AF_UNIX {
            return Err(Errno::EAFNOSUPPORT);
        }
        let (base, cloexec, nonblock) = flags::split_type(ty)?;
        if proto != 0 {
            return Err(Errno::EPROTONOSUPPORT);
        }
        let unix = self.unix.as_ref().ok_or(Errno::EAFNOSUPPORT)?;
        let _change = self.fds.begin_change()?;
        let (left, right) = unix.pair_flags(base, nonblock, cloexec)?;
        let first = self.install_pair_socket(base, left, cloexec, nonblock)?;
        let second = match self.install_pair_socket(base, right, cloexec, nonblock) {
            Ok(fd) => fd,
            Err(error) => {
                self.close_hook(self.fds.resolve(first)?.ofd);
                return Err(error);
            }
        };
        Ok([first, second])
    }

    fn install_pair_socket(
        &self,
        ty: i32,
        sock: Sock,
        cloexec: bool,
        nonblock: bool,
    ) -> Result<i32, Errno> {
        let fd = self.fds.install(Some(sock), cloexec, nonblock)?;
        let info = self.fds.resolve(fd)?;
        let mut rec = SocketRec::new(AF_UNIX, ty, 0, SocketState::Connected, fd);
        rec.sock = Some(sock);
        rec.nonblock = nonblock || info.nonblock;
        self.table_write(|table| table.insert(info.ofd, rec))?;
        Ok(fd)
    }

    /// `bind`.
    pub fn bind(&self, fd: i32, addr: &[u8]) -> Result<(), Errno> {
        let _change = self.fds.begin_change()?;
        let info = self.fds.resolve(fd)?;
        let parsed = parse_sockaddr(addr)?;
        let (sock, endpoint, port0) = self.table_read(|table| {
            let rec = table.get(info.ofd).ok_or(Errno::ENOTSOCK)?;
            if rec.local.is_some() {
                return Err(Errno::EINVAL);
            }
            check_family(rec, &parsed)?;
            if matches!(parsed, SockAddr::Un { .. }) {
                return Err(Errno::EAFNOSUPPORT);
            }
            let endpoint = parsed.to_endpoint().ok_or(Errno::EAFNOSUPPORT)?;
            Ok((rec.sock, endpoint, endpoint.port == 0))
        })?;
        // The handle is opened at `socket()` both for a bare-open transport and for MPTCP
        // (`socket()` opens it regardless of the cap), so the bind must be sent whenever the
        // handle already exists. Keying on `caps().bare_open` dropped the bind for MPTCP.
        if let Some(sock) = sock {
            self.backend.call(sock, Call::Bind(endpoint))?;
            let mut local = endpoint;
            if port0 {
                match self.backend.call(sock, Call::GetSockName) {
                    Ok(CallReply::Endpoint(chosen)) => local = chosen,
                    _ => return Err(Errno::EADDRNOTAVAIL),
                }
            }
            self.table_write(|table| {
                let rec = table.get_mut(info.ofd).ok_or(Errno::ENOTSOCK)?;
                rec.local = Some(local);
                rec.state = SocketState::Bound;
                Ok(())
            })?;
            return Ok(());
        }
        self.table_write(|table| {
            let rec = table.get_mut(info.ofd).ok_or(Errno::ENOTSOCK)?;
            if port0 {
                rec.bound_port0 = true;
            }
            rec.local = Some(endpoint);
            rec.state = SocketState::Bound;
            Ok(())
        })
    }

    /// `listen`.
    pub fn listen(&self, fd: i32, backlog: i32) -> Result<(), Errno> {
        let _change = self.fds.begin_change()?;
        let info = self.fds.resolve(fd)?;
        let (existing, open, backlog) = self.table_read(|table| {
            let rec = table.get(info.ofd).ok_or(Errno::ENOTSOCK)?;
            if rec.ty != SOCK_STREAM {
                return Err(Errno::EOPNOTSUPP);
            }
            if !matches!(rec.state, SocketState::Bound | SocketState::Open) {
                return Err(Errno::EINVAL);
            }
            let local = rec.local.ok_or(Errno::EINVAL)?;
            if local.port == 0 {
                return Err(Errno::EADDRNOTAVAIL);
            }
            let backlog = clamp_backlog(backlog)?;
            match rec.sock {
                Some(sock) => Ok((Some(sock), None, backlog)),
                None => Ok((None, Some((rec.proto, rec.ty, local)), backlog)),
            }
        })?;
        let sock = match existing {
            Some(sock) => sock,
            None => {
                let (proto, ty, local) = open.ok_or(Errno::EBADF)?;
                let mut buffer = [0u8; 64];
                let path = crate::msg::socket_path_proto(proto, ty, local, &mut buffer)?;
                let sock = self.backend.open(path)?;
                self.fds.attach(info.ofd, sock);
                self.table_write(|table| {
                    if let Some(rec) = table.get_mut(info.ofd) {
                        rec.sock = Some(sock);
                    }
                });
                if let Err(error) = self.apply_pending_wire(info.ofd, sock) {
                    self.backend.close(sock);
                    self.table_write(|table| {
                        if let Some(rec) = table.get_mut(info.ofd) {
                            rec.sock = None;
                        }
                    });
                    return Err(error);
                }
                sock
            }
        };
        self.backend.call(sock, Call::Listen { backlog })?;
        self.fds.event(info.ofd, sock);
        self.table_write(|table| {
            let rec = table.get_mut(info.ofd).ok_or(Errno::ENOTSOCK)?;
            rec.state = SocketState::Listening;
            rec.accepting = true;
            Ok(())
        })
    }

    /// `accept`/`accept4`.
    pub fn accept(
        &self,
        fd: i32,
        addr_out: &mut [u8],
        flags_in: i32,
    ) -> Result<(i32, usize), Errno> {
        if flags_in & !(SOCK_CLOEXEC | SOCK_NONBLOCK) != 0 {
            return Err(Errno::EINVAL);
        }
        let info = self.fds.resolve(fd)?;
        let (sock, domain, ty, proto, nonblock, rcvtimeo) = self.table_read(|table| {
            let rec = table.get(info.ofd).ok_or(Errno::ENOTSOCK)?;
            if rec.state != SocketState::Listening || rec.ty != SOCK_STREAM {
                return Err(Errno::EINVAL);
            }
            Ok((
                rec.sock.ok_or(Errno::EBADF)?,
                rec.domain,
                rec.ty,
                rec.proto,
                rec.nonblock || info.nonblock,
                rec.rcvtimeo_ms,
            ))
        })?;
        let deadline = Deadline::new(&self.env, rcvtimeo);
        loop {
            let change = self.fds.begin_change()?;
            match self.backend.call(sock, Call::Accept) {
                Ok(CallReply::Accepted(new_sock)) => {
                    let peer = match self.backend.call(new_sock, Call::GetPeerName) {
                        Ok(CallReply::Endpoint(endpoint)) => Some(endpoint),
                        _ => None,
                    };
                    let new_nonblock = flags_in & SOCK_NONBLOCK != 0;
                    let cloexec = flags_in & SOCK_CLOEXEC != 0;
                    let new_fd =
                        self.fds
                            .install(Some(new_sock), cloexec, new_nonblock || nonblock)?;
                    let new_info = self.fds.resolve(new_fd)?;
                    let mut rec = SocketRec::new(domain, ty, proto, SocketState::Connected, new_fd);
                    rec.sock = Some(new_sock);
                    rec.peer = peer;
                    rec.nonblock = new_nonblock || nonblock || new_info.nonblock;
                    self.table_write(|table| table.insert(new_info.ofd, rec))?;
                    let name_len = match peer {
                        Some(endpoint) => {
                            write_sockaddr(&SockAddr::from_endpoint(endpoint), addr_out)
                        }
                        None => 0,
                    };
                    return Ok((new_fd, name_len));
                }
                Ok(_) => return Err(Errno::EPROTO),
                Err(error) if error == Errno::EAGAIN => {
                    // This attempt installed nothing. An idle accept must
                    // not keep exec from taking its descriptor snapshot.
                    drop(change);
                    if nonblock {
                        return Err(Errno::EAGAIN);
                    }
                    if deadline.expired(&self.env) {
                        return Err(Errno::EAGAIN);
                    }
                    self.wait_one(sock, true, deadline.remaining(&self.env))?;
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// `connect`.
    pub fn connect(&self, fd: i32, addr: &[u8]) -> Result<(), Errno> {
        let _change = self.fds.begin_change()?;
        let info = self.fds.resolve(fd)?;
        let parsed = parse_sockaddr(addr)?;
        let endpoint = match parsed {
            SockAddr::In { .. } => parsed.to_endpoint().ok_or(Errno::EAFNOSUPPORT)?,
            SockAddr::In6 { .. } => return Err(Errno::EAFNOSUPPORT),
            SockAddr::Un { .. } => return Err(Errno::EAFNOSUPPORT),
        };
        if endpoint.port == 0 {
            return Err(Errno::ECONNREFUSED);
        }
        let (sock, was_pending, proto, ty, local, rec_nonblock, sndtimeo) =
            self.table_read(|table| {
                let rec = table.get(info.ofd).ok_or(Errno::ENOTSOCK)?;
                check_family(rec, &parsed)?;
                if rec.state == SocketState::Connected && rec.ty == SOCK_STREAM {
                    return Err(Errno::EISCONN);
                }
                Ok((
                    rec.sock,
                    rec.sock.is_none(),
                    rec.proto,
                    rec.ty,
                    rec.local,
                    rec.nonblock,
                    rec.sndtimeo_ms,
                ))
            })?;
        let nonblock = info.nonblock || rec_nonblock;
        if was_pending {
            self.table_write(|table| {
                if let Some(rec) = table.get_mut(info.ofd) {
                    rec.peek_buf.clear();
                }
            });
            let mut buffer = [0u8; 64];
            let path = crate::msg::socket_path_proto(proto, ty, endpoint, &mut buffer)?;
            let sock = self.backend.open(path)?;
            self.fds.attach(info.ofd, sock);
            self.table_write(|table| {
                if let Some(rec) = table.get_mut(info.ofd) {
                    rec.sock = Some(sock);
                }
            });
            if let (Some(local), true) = (local, ty == SOCK_STREAM)
                && local.port != 0
                && let Err(error) = self.backend.call(sock, Call::Bind(local))
            {
                return Err(error);
            }
            if let Err(error) = self.apply_pending_wire(info.ofd, sock) {
                self.backend.close(sock);
                self.table_write(|table| {
                    if let Some(rec) = table.get_mut(info.ofd) {
                        rec.sock = None;
                    }
                });
                return Err(error);
            }
            // Opening `net:tcp/<endpoint>` selects the interface; the scheme still needs the
            // explicit `CONNECT` that starts the handshake.
            if let Err(error) = self.backend.call(sock, Call::Connect(endpoint)) {
                // A closed loopback port is refused inside the sender's context. FreeBSD
                // `tcp_usr_connect` still reports EINPROGRESS for a nonblocking connect and
                // leaves ECONNREFUSED in `so_error` for the next poll/SO_ERROR; keep that
                // verdict when the server has already torn the socket down.
                if error == Errno::ECONNREFUSED && nonblock {
                    self.table_write(|table| {
                        if let Some(rec) = table.get_mut(info.ofd) {
                            rec.state = SocketState::Connecting;
                            rec.so_error = i32::from(Errno::ECONNREFUSED.0);
                        }
                    });
                    return Err(Errno::EINPROGRESS);
                }
                return Err(error);
            }
            self.fds.event(info.ofd, sock);
            self.table_write(|table| {
                if let Some(rec) = table.get_mut(info.ofd) {
                    rec.peer = Some(endpoint);
                    rec.state = SocketState::Connecting;
                    rec.so_error = 0;
                }
            });
            if nonblock {
                return Err(Errno::EINPROGRESS);
            }
            // A blocking connect waits for the handshake. The scheme CONNECT starts it and may
            // already know the loopback verdict; a remote or queued handshake becomes writable
            // when it completes, and SO_ERROR carries a refusal. FreeBSD
            // `sys/netinet/tcp_usrreq.c:tcp_usr_connect` and NetBSD `tcp_usr_connect` return only
            // after the state leaves SYN_SENT, or with the connection error.
            let deadline = Deadline::new(&self.env, sndtimeo);
            if deadline.expired(&self.env) {
                self.set_state(info.ofd, SocketState::Open);
                return Err(Errno::ETIMEDOUT);
            }
            match self.wait_one(sock, false, deadline.remaining(&self.env)) {
                Ok(()) => {}
                Err(Errno::EAGAIN) => {
                    self.set_state(info.ofd, SocketState::Open);
                    return Err(Errno::ETIMEDOUT);
                }
                Err(error) => {
                    self.set_state(info.ofd, SocketState::Open);
                    return Err(error);
                }
            }
            return match self.backend.call(
                sock,
                Call::GetSockOpt {
                    opt: SockOpt::Error,
                },
            ) {
                Ok(CallReply::Value(0)) => {
                    self.set_state(info.ofd, SocketState::Connected);
                    Ok(())
                }
                Ok(CallReply::Value(value)) => {
                    self.set_so_error(info.ofd, value);
                    Err(error_from_i32(value))
                }
                Ok(_) => Err(Errno::EPROTO),
                Err(error) => Err(error),
            };
        }
        let sock = sock.ok_or(Errno::EBADF)?;
        let result = self.backend.call(sock, Call::Connect(endpoint));
        match result {
            Ok(_) => {
                self.fds.event(info.ofd, sock);
                self.table_write(|table| {
                    if let Some(rec) = table.get_mut(info.ofd) {
                        rec.peer = Some(endpoint);
                        rec.state = if nonblock {
                            SocketState::Connecting
                        } else {
                            SocketState::Connected
                        };
                    }
                });
                if nonblock {
                    Err(Errno::EINPROGRESS)
                } else {
                    Ok(())
                }
            }
            Err(error) if error == Errno::EAGAIN || error == Errno::EINPROGRESS => {
                self.fds.event(info.ofd, sock);
                self.table_write(|table| {
                    if let Some(rec) = table.get_mut(info.ofd) {
                        rec.state = SocketState::Connecting;
                        rec.peer = Some(endpoint);
                    }
                });
                if nonblock {
                    Err(Errno::EINPROGRESS)
                } else {
                    let deadline = Deadline::new(&self.env, sndtimeo);
                    if deadline.expired(&self.env) {
                        self.set_state(info.ofd, SocketState::Open);
                        return Err(Errno::ETIMEDOUT);
                    }
                    self.wait_one(sock, false, deadline.remaining(&self.env))?;
                    match self.backend.call(
                        sock,
                        Call::GetSockOpt {
                            opt: SockOpt::Error,
                        },
                    ) {
                        Ok(CallReply::Value(0)) => {
                            self.set_state(info.ofd, SocketState::Connected);
                            Ok(())
                        }
                        Ok(CallReply::Value(value)) => {
                            self.set_so_error(info.ofd, value);
                            Err(error_from_i32(value))
                        }
                        Err(error) => Err(error),
                        _ => Err(Errno::EPROTO),
                    }
                }
            }
            Err(error) => Err(error),
        }
    }

    /// `sendmsg` (the shell's `send`/`sendto` wrappers use this).
    pub fn sendmsg(
        &self,
        fd: i32,
        name: Option<&[u8]>,
        iov: &[&[u8]],
        control: &[u8],
        flags_in: i32,
    ) -> Result<usize, SendErr> {
        if let Err(error) = flags::send_supported(flags_in) {
            return Err(SendErr {
                errno: error,
                raise_sigpipe: false,
            });
        }
        let total = total_len(iov);
        if total > raven_proto_net::MAX_DATAGRAM {
            return Err(SendErr {
                errno: Errno::EMSGSIZE,
                raise_sigpipe: false,
            });
        }
        let mut small = [0u8; 4096];
        let mut large: Vec<u8>;
        let data: &[u8] = if total <= small.len() {
            match gather(iov, &mut small) {
                Ok(used) => small.get(..used).unwrap_or(&[]),
                Err(error) => {
                    return Err(SendErr {
                        errno: error,
                        raise_sigpipe: false,
                    });
                }
            }
        } else {
            large = vec![0u8; total];
            match gather(iov, &mut large) {
                Ok(used) => large.get(..used).unwrap_or(&[]),
                Err(error) => {
                    return Err(SendErr {
                        errno: error,
                        raise_sigpipe: false,
                    });
                }
            }
        };
        let destination = match name {
            Some(bytes) if !bytes.is_empty() => match parse_sockaddr(bytes) {
                Ok(parsed) => parsed.to_endpoint(),
                Err(error) => {
                    return Err(SendErr {
                        errno: error,
                        raise_sigpipe: false,
                    });
                }
            },
            _ => None,
        };
        let info = match self.fds.resolve(fd) {
            Ok(info) => info,
            Err(error) => {
                return Err(SendErr {
                    errno: error,
                    raise_sigpipe: false,
                });
            }
        };
        let (mut sock, domain, ty, rec_nonblock, sndtimeo, proto, write_shut) = match self
            .table_read(|table| {
                let rec = table.get(info.ofd).ok_or(Errno::ENOTSOCK)?;
                Ok((
                    rec.sock,
                    rec.domain,
                    rec.ty,
                    rec.nonblock,
                    rec.sndtimeo_ms,
                    rec.proto,
                    rec.write_shut(),
                ))
            }) {
            Ok(capture) => capture,
            Err(error) => {
                return Err(SendErr {
                    errno: error,
                    raise_sigpipe: false,
                });
            }
        };
        if write_shut {
            return Err(SendErr {
                errno: Errno::EPIPE,
                raise_sigpipe: flags_in & MSG_NOSIGNAL == 0,
            });
        }
        let mut opened_now = false;
        if sock.is_none() {
            if ty != SOCK_DGRAM || destination.is_none() {
                return Err(SendErr {
                    errno: Errno::EDESTADDRREQ,
                    raise_sigpipe: false,
                });
            }
            let endpoint = destination.unwrap_or_default();
            let _change = self.fds.begin_change().map_err(|errno| SendErr {
                errno,
                raise_sigpipe: false,
            })?;
            let mut buffer = [0u8; 64];
            let path = match crate::msg::socket_path_proto(proto, ty, endpoint, &mut buffer) {
                Ok(path) => path,
                Err(error) => {
                    return Err(SendErr {
                        errno: error,
                        raise_sigpipe: false,
                    });
                }
            };
            let new_sock = match self.backend.open(path) {
                Ok(sock) => sock,
                Err(error) => {
                    return Err(SendErr {
                        errno: error,
                        raise_sigpipe: false,
                    });
                }
            };
            self.fds.attach(info.ofd, new_sock);
            self.table_write(|table| {
                if let Some(rec) = table.get_mut(info.ofd) {
                    rec.sock = Some(new_sock);
                    rec.peer = Some(endpoint);
                    rec.state = SocketState::Connected;
                }
            });
            opened_now = true;
            if let Err(error) = self.apply_pending_wire(info.ofd, new_sock) {
                return Err(SendErr {
                    errno: error,
                    raise_sigpipe: false,
                });
            }
            sock = Some(new_sock);
        }
        let sock = match sock.ok_or(Errno::EBADF) {
            Ok(sock) => sock,
            Err(error) => {
                return Err(SendErr {
                    errno: error,
                    raise_sigpipe: false,
                });
            }
        };
        if !control.is_empty() && domain != AF_UNIX {
            return Err(SendErr {
                errno: Errno::EOPNOTSUPP,
                raise_sigpipe: false,
            });
        }
        let nonblock = rec_nonblock || info.nonblock || flags_in & MSG_DONTWAIT != 0;
        let deadline = Deadline::new(&self.env, sndtimeo);
        if domain == AF_UNIX && !control.is_empty() {
            let Some(unix) = self.unix.as_ref() else {
                return Err(SendErr {
                    errno: Errno::EAFNOSUPPORT,
                    raise_sigpipe: false,
                });
            };
            loop {
                match unix.unix_sendmsg(&self.backend, sock, data, control, flags_in) {
                    Ok(count) => return Ok(count),
                    Err(Errno::EAGAIN) => {
                        if nonblock || deadline.expired(&self.env) {
                            return Err(SendErr {
                                errno: Errno::EAGAIN,
                                raise_sigpipe: false,
                            });
                        }
                        if let Err(error) =
                            self.wait_one(sock, false, deadline.remaining(&self.env))
                        {
                            return Err(SendErr {
                                errno: error,
                                raise_sigpipe: false,
                            });
                        }
                    }
                    Err(Errno::EPIPE) => {
                        return Err(SendErr {
                            errno: Errno::EPIPE,
                            raise_sigpipe: flags_in & MSG_NOSIGNAL == 0,
                        });
                    }
                    Err(error) => {
                        return Err(SendErr {
                            errno: error,
                            raise_sigpipe: false,
                        });
                    }
                }
            }
        }
        loop {
            let write_to = if opened_now { None } else { destination };
            let result = if domain == AF_UNIX {
                match self.unix.as_ref() {
                    Some(unix) => unix.unix_write(&self.backend, sock, data),
                    None => Err(Errno::EAFNOSUPPORT),
                }
            } else {
                self.backend.write(sock, data, write_to)
            };
            match result {
                Ok(count) => return Ok(count),
                Err(Errno::EAGAIN) => {
                    if nonblock {
                        return Err(SendErr {
                            errno: Errno::EAGAIN,
                            raise_sigpipe: false,
                        });
                    }
                    if deadline.expired(&self.env) {
                        return Err(SendErr {
                            errno: Errno::EAGAIN,
                            raise_sigpipe: false,
                        });
                    }
                    if let Err(error) = self.wait_one(sock, false, deadline.remaining(&self.env)) {
                        return Err(SendErr {
                            errno: error,
                            raise_sigpipe: false,
                        });
                    }
                }
                Err(Errno::EPIPE) => {
                    return Err(SendErr {
                        errno: Errno::EPIPE,
                        raise_sigpipe: flags_in & MSG_NOSIGNAL == 0,
                    });
                }
                Err(error) => {
                    self.set_state(info.ofd, SocketState::Closed);
                    return Err(SendErr {
                        errno: error,
                        raise_sigpipe: false,
                    });
                }
            }
        }
    }

    /// `recvmsg` (the shell's `recv`/`recvfrom` wrappers use this).
    pub fn recvmsg(
        &self,
        fd: i32,
        name_out: &mut [u8],
        iov: &mut [&mut [u8]],
        control_out: &mut [u8],
        flags_in: i32,
    ) -> Result<RecvMsg, Errno> {
        flags::recv_supported(flags_in)?;
        let info = self.fds.resolve(fd)?;
        let (read_shut, sock, domain, ty, rec_nonblock, rcvtimeo, peer) =
            self.table_read(|table| {
                let rec = table.get(info.ofd).ok_or(Errno::ENOTSOCK)?;
                Ok((
                    rec.read_shut(),
                    rec.sock,
                    rec.domain,
                    rec.ty,
                    rec.nonblock,
                    rec.rcvtimeo_ms,
                    rec.peer,
                ))
            })?;
        if read_shut {
            return Ok(RecvMsg {
                len: 0,
                name_len: 0,
                control_len: 0,
                flags: 0,
            });
        }
        let sock = sock.ok_or(Errno::ENOTCONN)?;
        let nonblock = rec_nonblock || info.nonblock || flags_in & MSG_DONTWAIT != 0;
        if domain == AF_UNIX && !control_out.is_empty() {
            if flags_in & MSG_PEEK != 0 {
                return Err(Errno::EOPNOTSUPP);
            }
            let max_read = total_len_iov(iov).min(raven_proto_net::MAX_DATAGRAM);
            let mut buffer = vec![0u8; max_read];
            let deadline = Deadline::new(&self.env, rcvtimeo);
            let unix = self.unix.as_ref().ok_or(Errno::EAFNOSUPPORT)?;
            loop {
                match unix.unix_recvmsg(
                    &self.backend,
                    sock,
                    &mut buffer,
                    control_out.len(),
                    flags_in,
                ) {
                    Ok(received) => {
                        let mut out_flags = received.flags;
                        let control_len = if received.control.len() > control_out.len() {
                            // The adapter must never grow the C buffer; treat a would-be overflow as
                            // a truncated record rather than reporting success with a short copy.
                            out_flags |= MSG_CTRUNC;
                            0
                        } else {
                            received.control.len()
                        };
                        if let Some(slot) = control_out.get_mut(..control_len) {
                            slot.copy_from_slice(
                                received.control.get(..control_len).unwrap_or(&[]),
                            );
                        }
                        let data = buffer.get(..received.len.min(buffer.len())).unwrap_or(&[]);
                        let used = scatter(data, iov);
                        return Ok(RecvMsg {
                            len: used,
                            name_len: 0,
                            control_len,
                            flags: out_flags,
                        });
                    }
                    Err(Errno::EAGAIN) => {
                        if nonblock || deadline.expired(&self.env) {
                            return Err(Errno::EAGAIN);
                        }
                        self.wait_one(sock, true, deadline.remaining(&self.env))?;
                    }
                    Err(error) => {
                        self.set_state(info.ofd, SocketState::Closed);
                        return Err(error);
                    }
                }
            }
        }
        let want_all = flags_in & MSG_WAITALL != 0 && ty == SOCK_STREAM;
        let max_read = total_len_iov(iov).min(raven_proto_net::MAX_DATAGRAM);
        let deadline = Deadline::new(&self.env, rcvtimeo);
        // The net scheme has no `READ_PEEK`; emulate POSIX `MSG_PEEK` by reading
        // ahead once into the record and serving both the peek and the next
        // read from that buffer (FreeBSD `soreceive` with `MSG_PEEK` returns
        // the receive queue without advancing it).
        if flags_in & MSG_PEEK != 0 && !self.backend.caps().peek_flag {
            // Only the stream path can be reproduced by reading ahead: a
            // datagram peek must not consume the datagram, and the scheme has
            // no atomic peek for it.
            if ty != SOCK_STREAM {
                return Err(Errno::EOPNOTSUPP);
            }
            let mut peek = self.table_read(|table| {
                Ok::<_, Errno>(
                    table
                        .get(info.ofd)
                        .map(|rec| rec.peek_buf.clone())
                        .unwrap_or_default(),
                )
            })?;
            loop {
                if peek.len() >= max_read {
                    break;
                }
                let mut buffer = vec![0u8; max_read.saturating_sub(peek.len())];
                let read_len = buffer.len();
                match self.backend.read(sock, &mut buffer) {
                    Ok(done) => {
                        peek.extend_from_slice(buffer.get(..done.len.min(read_len)).unwrap_or(&[]));
                        if done.len == 0 || !want_all {
                            break;
                        }
                    }
                    Err(Errno::EAGAIN) if !peek.is_empty() => break,
                    Err(Errno::EAGAIN) => {
                        if nonblock || deadline.expired(&self.env) {
                            self.store_peek(info.ofd, &peek);
                            return Err(Errno::EAGAIN);
                        }
                        if let Err(error) = self.wait_one(sock, true, deadline.remaining(&self.env))
                        {
                            self.store_peek(info.ofd, &peek);
                            return Err(error);
                        }
                    }
                    Err(error) => {
                        self.store_peek(info.ofd, &peek);
                        self.set_state(info.ofd, SocketState::Closed);
                        return Err(error);
                    }
                }
            }
            let len = peek.len().min(max_read);
            let used = scatter(peek.get(..len).unwrap_or(&[]), iov);
            let name_len = match peer {
                Some(endpoint) => write_sockaddr(&SockAddr::from_endpoint(endpoint), name_out),
                None => 0,
            };
            self.store_peek(info.ofd, &peek);
            return Ok(RecvMsg {
                len: used,
                name_len,
                control_len: 0,
                flags: 0,
            });
        }
        let mut collected = self.table_write(|table| {
            let rec = table.get_mut(info.ofd).ok_or(Errno::ENOTSOCK)?;
            let mut collected = Vec::new();
            if !rec.peek_buf.is_empty() {
                let take = rec.peek_buf.len().min(max_read);
                collected.extend(rec.peek_buf.drain(..take));
            }
            Ok(collected)
        })?;
        if !collected.is_empty() && (!want_all || collected.len() >= max_read) {
            let used = scatter(&collected, iov);
            let name_len = match peer {
                Some(endpoint) => write_sockaddr(&SockAddr::from_endpoint(endpoint), name_out),
                None => 0,
            };
            return Ok(RecvMsg {
                len: used,
                name_len,
                control_len: 0,
                flags: 0,
            });
        }
        let mut first_from = None;
        let mut first_truncated = false;
        loop {
            let mut stack = [0u8; 4096];
            let target_len = max_read.saturating_sub(collected.len());
            let mut large = Vec::new();
            let read_len = target_len;
            if read_len == 0 {
                break;
            }
            let peek = flags_in & MSG_PEEK != 0;
            let result = if read_len <= stack.len() {
                let buffer = stack.get_mut(..read_len).unwrap_or(&mut []);
                if domain == AF_UNIX {
                    match self.unix.as_ref() {
                        Some(unix) if peek => unix.unix_peek(&self.backend, sock, buffer),
                        Some(unix) => unix.unix_read(&self.backend, sock, buffer),
                        None => Err(Errno::EAFNOSUPPORT),
                    }
                } else if peek {
                    self.backend.peek(sock, buffer)
                } else {
                    self.backend.read(sock, buffer)
                }
            } else {
                large = vec![0u8; read_len];
                if domain == AF_UNIX {
                    match self.unix.as_ref() {
                        Some(unix) if peek => unix.unix_peek(&self.backend, sock, &mut large),
                        Some(unix) => unix.unix_read(&self.backend, sock, &mut large),
                        None => Err(Errno::EAFNOSUPPORT),
                    }
                } else if peek {
                    self.backend.peek(sock, &mut large)
                } else {
                    self.backend.read(sock, &mut large)
                }
            };
            let done = match result {
                Ok(done) => done,
                Err(Errno::EAGAIN) => {
                    if nonblock {
                        return Err(Errno::EAGAIN);
                    }
                    if deadline.expired(&self.env) {
                        return Err(Errno::EAGAIN);
                    }
                    self.wait_one(sock, true, deadline.remaining(&self.env))?;
                    continue;
                }
                Err(error) => {
                    self.set_state(info.ofd, SocketState::Closed);
                    return Err(error);
                }
            };
            let data: &[u8] = if read_len <= stack.len() {
                stack.get(..done.len).unwrap_or(&[])
            } else {
                large.get(..done.len).unwrap_or(&[])
            };
            if collected.is_empty() {
                first_from = done.from.or(peer);
                first_truncated = done.truncated;
            }
            collected.extend_from_slice(data);
            if collected.len() >= max_read || ty == SOCK_DGRAM || !want_all || done.len == 0 {
                break;
            }
        }
        let used = scatter(&collected, iov);
        let name_len = match first_from {
            Some(endpoint) => write_sockaddr(&SockAddr::from_endpoint(endpoint), name_out),
            None => 0,
        };
        if let Some(slot) = control_out.get_mut(..0) {
            slot.fill(0);
        }
        let mut out_flags = 0i32;
        if first_truncated && self.backend.caps().udp_trunc_flag {
            out_flags |= MSG_TRUNC;
        }
        Ok(RecvMsg {
            len: used,
            name_len,
            control_len: 0,
            flags: out_flags,
        })
    }

    /// `shutdown`.
    pub fn shutdown(&self, fd: i32, how: i32) -> Result<(), Errno> {
        let _change = self.fds.begin_change()?;
        let info = self.fds.resolve(fd)?;
        let (domain, sock, state, wire) = self.table_read(|table| {
            let rec = table.get(info.ofd).ok_or(Errno::ENOTSOCK)?;
            let wire = match how {
                0 => WireShutdown::Read,
                1 => WireShutdown::Write,
                2 => WireShutdown::Both,
                _ => return Err(Errno::EINVAL),
            };
            let sock = rec.sock.ok_or(Errno::ENOTCONN)?;
            Ok((rec.domain, sock, rec.state, wire))
        })?;
        if domain == AF_UNIX {
            let unix = self.unix.as_ref().ok_or(Errno::EAFNOSUPPORT)?;
            let selector = UnixShutdown::from_posix(how).ok_or(Errno::EINVAL)?;
            unix.shutdown(sock, selector)?;
        } else {
            self.backend.call(sock, Call::Shutdown { how: wire })?;
        }
        let (read, write) = match state {
            SocketState::Shutdown { read, write } => (read, write),
            _ => (false, false),
        };
        self.table_write(|table| {
            let rec = table.get_mut(info.ofd).ok_or(Errno::ENOTSOCK)?;
            rec.state = SocketState::Shutdown {
                read: read || matches!(wire, WireShutdown::Read | WireShutdown::Both),
                write: write || matches!(wire, WireShutdown::Write | WireShutdown::Both),
            };
            Ok(())
        })
    }

    /// `getsockname`.
    pub fn getsockname(&self, fd: i32, out: &mut [u8]) -> Result<usize, Errno> {
        let info = self.fds.resolve(fd)?;
        let (domain, local, sock) = self.table_read(|table| {
            let rec = table.get(info.ofd).ok_or(Errno::ENOTSOCK)?;
            Ok((rec.domain, rec.local, rec.sock))
        })?;
        if domain == AF_UNIX {
            return Ok(write_unnamed_unix(out));
        }
        let local = if let Some(local) = local {
            Some(local)
        } else if let Some(sock) = sock {
            match self.backend.call(sock, Call::GetSockName) {
                Ok(CallReply::Endpoint(endpoint)) => Some(endpoint),
                Ok(_) => return Err(Errno::EPROTO),
                Err(error) => return Err(error),
            }
        } else {
            Some(Endpoint {
                ip: [0, 0, 0, 0],
                port: 0,
            })
        };
        Ok(match local {
            Some(endpoint) => write_sockaddr(&SockAddr::from_endpoint(endpoint), out),
            None => 0,
        })
    }

    /// `getpeername`.
    pub fn getpeername(&self, fd: i32, out: &mut [u8]) -> Result<usize, Errno> {
        let info = self.fds.resolve(fd)?;
        let (domain, state, peer, sock) = self.table_read(|table| {
            let rec = table.get(info.ofd).ok_or(Errno::ENOTSOCK)?;
            Ok((rec.domain, rec.state, rec.peer, rec.sock))
        })?;
        if domain == AF_UNIX {
            if state != SocketState::Connected {
                return Err(Errno::ENOTCONN);
            }
            return Ok(write_unnamed_unix(out));
        }
        let peer = if let Some(peer) = peer {
            Some(peer)
        } else if let Some(sock) = sock {
            match self.backend.call(sock, Call::GetPeerName) {
                Ok(CallReply::Endpoint(endpoint)) => Some(endpoint),
                Ok(_) => None,
                Err(Errno::ENOTCONN) => None,
                Err(error) => return Err(error),
            }
        } else {
            None
        };
        let peer = peer.ok_or(Errno::ENOTCONN)?;
        Ok(write_sockaddr(&SockAddr::from_endpoint(peer), out))
    }

    /// `getpeereid`: the creator uid/gid of a connected `AF_UNIX` endpoint.
    pub fn getpeereid(&self, fd: i32) -> Result<(u32, u32), Errno> {
        let info = self.fds.resolve(fd)?;
        let (domain, sock) = self.table_read(|table| {
            let rec = table.get(info.ofd).ok_or(Errno::ENOTSOCK)?;
            Ok((rec.domain, rec.sock))
        })?;
        if domain != AF_UNIX {
            return Err(Errno::EOPNOTSUPP);
        }
        let sock = sock.ok_or(Errno::ENOTCONN)?;
        let cred = self
            .unix
            .as_ref()
            .ok_or(Errno::EOPNOTSUPP)?
            .peercred(sock)?;
        Ok((cred.uid, cred.gid))
    }

    /// `getsockopt`.
    pub fn getsockopt(
        &self,
        fd: i32,
        level: i32,
        name: i32,
        out: &mut [u8],
    ) -> Result<usize, Errno> {
        enum Action {
            Done(Result<usize, Errno>),
            Mptcp {
                sock: Sock,
                control: crate::mptcp::Control,
            },
            PeerCred {
                sock: Sock,
            },
            SoError {
                sock: Sock,
                cached: i32,
            },
            Wire {
                sock: Sock,
                wire: SockOpt,
            },
        }

        let info = self.fds.resolve(fd)?;
        if unsupported_provider_option(level, name) {
            return Err(Errno::ENOPROTOOPT);
        }
        let action = self.table_write(|table| {
            let rec = table.get_mut(info.ofd).ok_or(Errno::ENOTSOCK)?;
            if level == crate::mptcp::SOL_MPTCP {
                if rec.ty != SOCK_STREAM || rec.domain != AF_INET {
                    return Err(Errno::ENOPROTOOPT);
                }
                let control = match name {
                    crate::mptcp::MPTCP_INFO => crate::mptcp::Control::Info,
                    crate::mptcp::MPTCP_SUBFLOW_ADDRS => crate::mptcp::Control::Subflows,
                    _ => return Err(Errno::ENOPROTOOPT),
                };
                let sock = rec.sock.ok_or(Errno::ENOTCONN)?;
                return Ok(Action::Mptcp { sock, control });
            }
            if level == SOL_SOCKET && name == SO_PEERCRED {
                if rec.domain != AF_UNIX {
                    return Err(Errno::EOPNOTSUPP);
                }
                let sock = rec.sock.ok_or(Errno::ENOTCONN)?;
                return Ok(Action::PeerCred { sock });
            }
            if level == SOL_SOCKET && name == SO_ERROR {
                if rec.so_error != 0 {
                    let value = rec.so_error;
                    rec.so_error = 0;
                    rec.state = SocketState::Open;
                    return Ok(Action::Done(opts::write_i32(out, value)));
                }
                // The pending error lives in netd/`raven-tcpip`; read it once and let the server
                // clear it (`FreeBSD sogetopt`). The cached value is the blocking-connect result
                // and must not mask a deferred refusal with a zero default.
                if let Some(sock) = rec.sock {
                    return Ok(Action::SoError {
                        sock,
                        cached: rec.so_error,
                    });
                }
                let value = rec.so_error;
                rec.so_error = 0;
                if rec.state == SocketState::Connecting {
                    rec.state = SocketState::Connected;
                }
                return Ok(Action::Done(opts::write_i32(out, value)));
            }
            if let Some(is_read) = opts::timeout_slot(name) {
                let millis = if is_read {
                    rec.rcvtimeo_ms
                } else {
                    rec.sndtimeo_ms
                };
                let (sec, usec) = match millis {
                    Some(value) => ((value / 1000) as i64, ((value % 1000) * 1000) as i64),
                    None => (0, 0),
                };
                return Ok(Action::Done(opts::write_timeval(out, sec, usec)));
            }
            if opts::stored_option(level, name) {
                return Ok(Action::Done(match name {
                    13 => {
                        let slot = out.get_mut(..8).ok_or(Errno::EINVAL)?;
                        slot.get_mut(..4)
                            .ok_or(Errno::EINVAL)?
                            .copy_from_slice(&rec.opts.linger[0].to_le_bytes());
                        slot.get_mut(4..8)
                            .ok_or(Errno::EINVAL)?
                            .copy_from_slice(&rec.opts.linger[1].to_le_bytes());
                        Ok(8)
                    }
                    9 => opts::write_i32(out, rec.opts.keepalive),
                    15 => opts::write_i32(out, rec.opts.reuseport),
                    6 => opts::write_i32(out, rec.opts.broadcast),
                    10 => opts::write_i32(out, rec.opts.oobinline),
                    26 => opts::write_i32(out, rec.opts.v6only),
                    _ => Err(Errno::ENOPROTOOPT),
                }));
            }
            if let Some(option) = opts::record_option(name) {
                let value = match option {
                    RecordOption::Type => rec.ty,
                    RecordOption::Domain => rec.domain,
                    RecordOption::Protocol => default_proto(rec.ty, rec.proto),
                    RecordOption::AcceptConn => i32::from(rec.state == SocketState::Listening),
                };
                return Ok(Action::Done(opts::write_i32(out, value)));
            }
            let wire = opts::wire_option(level, name).ok_or(Errno::ENOPROTOOPT)?;
            if wire == SockOpt::TcpNoMptcp && rec.ty != SOCK_STREAM {
                return Err(Errno::ENOPROTOOPT);
            }
            if rec.sock.is_none() {
                if let Some((_, value)) =
                    rec.wire.pending.iter().rev().find(|(opt, _)| *opt == wire)
                {
                    return Ok(Action::Done(opts::write_i32(out, *value)));
                }
                return Ok(Action::Done(opts::write_i32(out, 0)));
            }
            let sock = rec.sock.ok_or(Errno::EBADF)?;
            Ok(Action::Wire { sock, wire })
        })?;
        match action {
            Action::Done(result) => result,
            Action::Mptcp { sock, control } => {
                let mut request = [0u8; 64];
                let used = control.encode(&mut request)?;
                let mut reply = [0u8; 256];
                let count = self.backend.mptcp_control(
                    sock,
                    request.get(..used).unwrap_or(&[]),
                    &mut reply,
                )?;
                crate::mptcp::decode_reply(reply.get(..count).unwrap_or(&[]), name, out)
            }
            Action::PeerCred { sock } => {
                let cred = self
                    .unix
                    .as_ref()
                    .ok_or(Errno::EOPNOTSUPP)?
                    .peercred(sock)?;
                let slot = out.get_mut(..12).ok_or(Errno::EINVAL)?;
                let pid = i32::try_from(cred.pid).unwrap_or(i32::MAX);
                slot.get_mut(0..4)
                    .ok_or(Errno::EINVAL)?
                    .copy_from_slice(&pid.to_ne_bytes());
                slot.get_mut(4..8)
                    .ok_or(Errno::EINVAL)?
                    .copy_from_slice(&cred.uid.to_ne_bytes());
                slot.get_mut(8..12)
                    .ok_or(Errno::EINVAL)?
                    .copy_from_slice(&cred.gid.to_ne_bytes());
                Ok(12)
            }
            Action::SoError { sock, cached } => {
                let value = match self.backend.call(
                    sock,
                    Call::GetSockOpt {
                        opt: SockOpt::Error,
                    },
                ) {
                    Ok(CallReply::Value(value)) => value,
                    // The refusal tore the server socket down; the cached verdict is the only
                    // remaining copy of `so_error`.
                    Err(_) if cached != 0 => cached,
                    Err(error) => return Err(error),
                    _ => return Err(Errno::EPROTO),
                };
                self.table_write(|table| {
                    if let Some(rec) = table.get_mut(info.ofd) {
                        rec.so_error = 0;
                        if value != 0 {
                            rec.state = SocketState::Open;
                        } else if rec.state == SocketState::Connecting {
                            rec.state = SocketState::Connected;
                        }
                    }
                });
                opts::write_i32(out, value)
            }
            Action::Wire { sock, wire } => {
                match self.backend.call(sock, Call::GetSockOpt { opt: wire }) {
                    Ok(CallReply::Value(value)) => opts::write_i32(out, value),
                    Ok(_) => Err(Errno::EPROTO),
                    Err(error) => Err(error),
                }
            }
        }
    }

    /// `setsockopt`.
    pub fn setsockopt(&self, fd: i32, level: i32, name: i32, value: &[u8]) -> Result<(), Errno> {
        enum Action {
            Done(Result<(), Errno>),
            Mptcp {
                sock: Sock,
                control: crate::mptcp::Control,
            },
            Wire {
                sock: Sock,
                wire: SockOpt,
                value: i32,
            },
        }

        let info = self.fds.resolve(fd)?;
        if unsupported_provider_option(level, name) {
            return Err(Errno::ENOPROTOOPT);
        }
        let ipv6 = self.backend.caps().ipv6;
        let action = self.table_write(|table| {
            let rec = table.get_mut(info.ofd).ok_or(Errno::ENOTSOCK)?;
            if level == crate::mptcp::SOL_MPTCP {
                if rec.proto != crate::mptcp::IPPROTO_MPTCP {
                    return Err(Errno::ENOPROTOOPT);
                }
                let control = match name {
                    crate::mptcp::MPTCP_PM_CMD_ADD_ADDR => {
                        crate::mptcp::Control::AddAddr(crate::mptcp::PmAddr::decode(value)?)
                    }
                    crate::mptcp::MPTCP_PM_CMD_DEL_ADDR => {
                        crate::mptcp::Control::DelAddr(*value.first().ok_or(Errno::EINVAL)?)
                    }
                    crate::mptcp::MPTCP_PM_CMD_SET_FLAGS => {
                        crate::mptcp::Control::SetFlags(crate::mptcp::PmAddr::decode(value)?)
                    }
                    _ => return Err(Errno::ENOPROTOOPT),
                };
                let sock = rec.sock.ok_or(Errno::ENOTCONN)?;
                return Ok(Action::Mptcp { sock, control });
            }
            if let Some(is_read) = opts::timeout_slot(name) {
                let (sec, usec) = opts::read_timeval(value)?;
                let millis = opts::timeout_ms(sec, usec);
                if is_read {
                    rec.rcvtimeo_ms = millis;
                } else {
                    rec.sndtimeo_ms = millis;
                }
                return Ok(Action::Done(Ok(())));
            }
            if opts::stored_option(level, name) {
                match name {
                    13 => rec.opts.linger = opts::read_linger(value)?,
                    9 => rec.opts.keepalive = opts::read_i32(value)?,
                    15 => rec.opts.reuseport = opts::read_i32(value)?,
                    6 => rec.opts.broadcast = opts::read_i32(value)?,
                    10 => rec.opts.oobinline = opts::read_i32(value)?,
                    26 => {
                        if !ipv6 {
                            return Err(Errno::ENOPROTOOPT);
                        }
                        rec.opts.v6only = opts::read_i32(value)?;
                    }
                    _ => return Err(Errno::ENOPROTOOPT),
                }
                return Ok(Action::Done(Ok(())));
            }
            let wire = opts::wire_option(level, name).ok_or(Errno::ENOPROTOOPT)?;
            if !wire.is_writable() {
                return Err(Errno::EINVAL);
            }
            let parsed = opts::read_i32(value)?;
            if wire == SockOpt::TcpNoMptcp {
                if rec.ty != SOCK_STREAM {
                    return Err(Errno::ENOPROTOOPT);
                }
                if parsed > 1 {
                    return Err(Errno::EINVAL);
                }
            }
            if parsed < 0 || (wire == SockOpt::IpTos && parsed > 255) {
                return Err(Errno::EINVAL);
            }
            if let Some(sock) = rec.sock {
                Ok(Action::Wire {
                    sock,
                    wire,
                    value: parsed,
                })
            } else {
                rec.wire.pending.push((wire, parsed));
                Ok(Action::Done(Ok(())))
            }
        })?;
        match action {
            Action::Done(result) => result,
            Action::Mptcp { sock, control } => {
                let mut request = [0u8; 64];
                let used = control.encode(&mut request)?;
                let mut reply = [0u8; 256];
                let count = self.backend.mptcp_control(
                    sock,
                    request.get(..used).unwrap_or(&[]),
                    &mut reply,
                )?;
                let mut sink = [0u8; 4];
                crate::mptcp::decode_reply(
                    reply.get(..count).unwrap_or(&[]),
                    crate::mptcp::MPTCP_INFO,
                    &mut sink,
                )
                .map(|_| ())
            }
            Action::Wire { sock, wire, value } => match self
                .backend
                .call(sock, Call::SetSockOpt { opt: wire, value })
            {
                Ok(CallReply::Ok) => Ok(()),
                Ok(_) => Err(Errno::EPROTO),
                Err(error) => Err(error),
            },
        }
    }

    /// `sockatmark`.
    pub fn sockatmark(&self, fd: i32) -> Result<i32, Errno> {
        let info = self.fds.resolve(fd)?;
        self.table_read(|table| {
            let rec = table.get(info.ofd).ok_or(Errno::ENOTSOCK)?;
            if rec.ty != SOCK_STREAM {
                return Err(Errno::ENOTTY);
            }
            Ok(0)
        })
    }

    /// Called by the fd table when the last descriptor reference is dropped.
    pub fn close_hook(&self, ofd: u32) {
        let removed = self.table_write(|table| table.remove(ofd));
        if let Some(rec) = removed
            && let Some(sock) = rec.sock
        {
            self.backend.close(sock);
        }
    }

    /// The poll registration for a descriptor.
    pub fn poll_interest(&self, fd: i32) -> Result<PollInterest, Errno> {
        let info = self.fds.resolve(fd)?;
        self.table_read(|table| {
            let rec = table.get(info.ofd).ok_or(Errno::ENOTSOCK)?;
            ready::interest(rec)
        })
    }

    /// Map a backend wait result to `revents`.
    #[must_use]
    pub fn poll_revents(&self, _fd: i32, events: i16, ev: &WaitItem) -> i16 {
        ready::revents(events, ev)
    }

    /// Whether `fd` holds bytes read ahead by `MSG_PEEK`.
    ///
    /// `read(2)` is translated by the platform layer, not by this table, so the
    /// C `read` wrapper asks here first and drains the peek buffer through
    /// `recvmsg` when it is non-empty.
    #[must_use]
    pub fn peek_pending(&self, fd: i32) -> bool {
        let Ok(info) = self.fds.resolve(fd) else {
            return false;
        };
        self.table_read(|table| {
            table
                .get(info.ofd)
                .is_some_and(|rec| !rec.peek_buf.is_empty())
        })
    }

    /// `if_nametoindex`; unknown names are `ENODEV`.
    pub fn if_nametoindex(&self, name: &[u8]) -> Result<u32, Errno> {
        crate::iface::nametoindex(&self.backend, name)
    }

    /// `if_indextoname`.
    pub fn if_indextoname(&self, idx: u32, out: &mut [u8; 16]) -> Result<usize, Errno> {
        crate::iface::indextoname(&self.backend, idx, out)
    }

    /// `if_nameindex`.
    pub fn if_nameindex(&self) -> Result<Vec<(u32, Vec<u8>)>, Errno> {
        crate::iface::nameindex(&self.backend)
    }

    /// `getifaddrs`.
    pub fn getifaddrs(&self) -> Result<Vec<crate::IfAddr>, Errno> {
        crate::iface::getifaddrs(&self.backend)
    }

    /// Configure the `AF_UNIX` backend after construction.
    pub fn set_unix(&mut self, unix: Option<U>) {
        self.unix = unix;
    }

    fn set_state(&self, ofd: u32, state: SocketState) {
        self.table_write(|table| {
            if let Some(rec) = table.get_mut(ofd) {
                rec.state = state;
            }
        });
    }

    fn set_so_error(&self, ofd: u32, value: i32) {
        self.table_write(|table| {
            if let Some(rec) = table.get_mut(ofd) {
                rec.so_error = value;
                rec.state = SocketState::Open;
            }
        });
    }

    fn store_peek(&self, ofd: u32, peek: &[u8]) {
        self.table_write(|table| {
            if let Some(rec) = table.get_mut(ofd) {
                rec.peek_buf.clear();
                rec.peek_buf.extend_from_slice(peek);
            }
        });
    }

    /// Apply the options stored before a handle existed, then drop the applied prefix.
    fn apply_pending_wire(&self, ofd: u32, sock: Sock) -> Result<(), Errno> {
        let pending = self.table_read(|table| {
            table
                .get(ofd)
                .map(|rec| rec.wire.pending.clone())
                .unwrap_or_default()
        });
        if pending.is_empty() {
            return Ok(());
        }
        apply_wire(&self.backend, sock, &pending)?;
        self.table_write(|table| {
            if let Some(rec) = table.get_mut(ofd) {
                let count = pending.len().min(rec.wire.pending.len());
                if rec.wire.pending.get(..count) == pending.get(..count) {
                    rec.wire.pending.drain(..count);
                }
            }
        });
        Ok(())
    }

    fn wait_one(&self, sock: Sock, read: bool, timeout_ms: Option<u64>) -> Result<(), Errno> {
        let mut item = WaitItem {
            sock,
            want_read: read,
            want_write: !read,
            ..WaitItem::default()
        };
        match self
            .backend
            .wait(core::slice::from_mut(&mut item), timeout_ms)
        {
            Ok(0) => Err(Errno::EAGAIN),
            Ok(_) => {
                if item.got_err {
                    Err(Errno::EIO)
                } else {
                    Ok(())
                }
            }
            Err(error) => Err(error),
        }
    }
}

/// Options the netd protocol cannot carry.
///
/// FreeBSD `sosetopt`/`sogetopt` apply these to the kernel socket object and reject an
/// option the socket layer does not implement with `ENOPROTOOPT`. Raven's socket object
/// lives in netd, and `raven-proto-net::SockOpt` has no wire id for these names, so storing
/// them in the libc record and returning success would report an operation the provider
/// never received.
const fn unsupported_provider_option(level: i32, name: i32) -> bool {
    level == SOL_SOCKET && matches!(name, SO_LINGER | SO_REUSEPORT)
}

fn validate_proto(ty: i32, proto: i32) -> Result<(), Errno> {
    let accepted = if ty == SOCK_STREAM {
        proto == 0 || proto == 6 || proto == crate::mptcp::IPPROTO_MPTCP
    } else {
        proto == 0 || proto == 17
    };
    if accepted {
        Ok(())
    } else {
        Err(Errno::EPROTONOSUPPORT)
    }
}

fn default_proto(ty: i32, proto: i32) -> i32 {
    if proto != 0 {
        proto
    } else if ty == SOCK_STREAM {
        6
    } else {
        17
    }
}

fn check_family(rec: &SocketRec, addr: &SockAddr) -> Result<(), Errno> {
    let expected = i32::from(addr.family());
    if rec.domain == expected {
        Ok(())
    } else {
        Err(Errno::EAFNOSUPPORT)
    }
}

fn clamp_backlog(backlog: i32) -> Result<u16, Errno> {
    let value = if backlog <= 0 { 128 } else { backlog.min(4096) };
    u16::try_from(value).map_err(|_| Errno::EINVAL)
}

fn apply_wire<B: NetBackend + ?Sized>(
    backend: &B,
    sock: Sock,
    pending: &[(SockOpt, i32)],
) -> Result<(), Errno> {
    for (option, value) in pending.iter().copied() {
        match backend.call(sock, Call::SetSockOpt { opt: option, value }) {
            Ok(CallReply::Ok) => {}
            Ok(_) => return Err(Errno::EPROTO),
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn error_from_i32(value: i32) -> Errno {
    if value <= 0 || value > i32::from(u16::MAX) {
        Errno::EIO
    } else {
        Errno(value as u16)
    }
}

fn total_len_iov(iov: &[&mut [u8]]) -> usize {
    iov.iter()
        .fold(0usize, |sum, part| sum.saturating_add(part.len()))
}

/// Copy `data` across mutable iovecs; the caller checked the total length.
fn scatter(data: &[u8], iov: &mut [&mut [u8]]) -> usize {
    let mut position = 0usize;
    for part in iov.iter_mut() {
        if position >= data.len() {
            break;
        }
        let count = part.len().min(data.len().saturating_sub(position));
        let end = position.saturating_add(count);
        if let (Some(target), Some(source)) = (part.get_mut(..count), data.get(position..end)) {
            target.copy_from_slice(source);
        }
        position = end;
    }
    position
}

/// Re-exported so tests and the shell can name the capability struct.
pub type NetCaps = Caps;

#[cfg(test)]
#[path = "socket_ut.rs"]
mod tests;
