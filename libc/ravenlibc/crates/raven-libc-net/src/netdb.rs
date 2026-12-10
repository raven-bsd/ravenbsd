// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! netdb glue over C51's resolver.

use alloc::vec::Vec;

use raven_libc_abi::socket::{AF_INET, AF_INET6, AF_UNSPEC};
use raven_libc_nss::FileSource;
use raven_libc_resolv::{
    AddrInfoRec, Clock, DnsIo, Eai, Entropy, Env, Family, Hints, HostOrder, IfNames, Probe,
    SockAddr,
};

use crate::{Net, NetBackend, NetEnv, SocketFds, UnixBackend};

/// Translate a public FreeBSD `AF_*` value to the resolver's Linux-valued family.
///
/// Only the families the resolver understands are mapped. Public `AF_CCITT` is 10 and must
/// not become the resolver's IPv6 value.
#[must_use]
pub fn resolver_family(af: i32) -> Option<i32> {
    match af {
        AF_UNSPEC => Some(raven_libc_resolv::AF_UNSPEC),
        AF_INET => Some(raven_libc_resolv::AF_INET),
        AF_INET6 => Some(raven_libc_resolv::AF_INET6),
        _ => None,
    }
}

/// Translate a resolver family back to the public FreeBSD-valued family.
#[must_use]
pub fn public_family(af: i32) -> i32 {
    match af {
        raven_libc_resolv::AF_INET6 => AF_INET6,
        raven_libc_resolv::AF_INET => AF_INET,
        _ => af,
    }
}

/// Bundle the six resolver seams from one `Net`.
#[must_use]
pub fn make_env<'a>(
    files: &'a dyn FileSource,
    io: &'a dyn DnsIo,
    clock: &'a dyn Clock,
    entropy: &'a dyn Entropy,
    probe: &'a dyn Probe,
    ifnames: &'a dyn IfNames,
) -> Env<'a> {
    Env {
        files,
        io,
        clock,
        entropy,
        probe,
        ifnames,
    }
}

/// The musl `AI_ADDRCONFIG` family filter, preserved from `raven-libc-resolv::gai`.
fn addrconfig(hints: &Hints, env: &Env) -> (i32, bool) {
    let mut family = hints.family;
    let mut no_family = false;
    if hints.flags & raven_libc_resolv::AI_ADDRCONFIG != 0 {
        for candidate in [Family::V4, Family::V6] {
            if family == candidate.other().af() {
                continue;
            }
            if env.probe.family_usable(candidate) {
                continue;
            }
            if family == candidate.af() {
                no_family = true;
            }
            family = candidate.other().af();
        }
    }
    (family, no_family)
}

/// Reserve the exact record capacity, mapping a failed reservation to `EAI_MEMORY`.
fn reserve(out: &mut Vec<AddrInfoRec>, expected: usize) -> Result<(), Eai> {
    out.try_reserve_exact(expected).map_err(|_| Eai::Memory)
}

/// Build the `serv` x `name` cross product with a fallible result allocation.
///
/// OpenBSD `getaddrinfo_async.c::addrinfo_add` allocates each result node with `calloc`
/// and returns `EAI_MEMORY` when it fails. This is the record-list half of the same
/// contract: the capacity for every returned record is reserved before one is built, so
/// a failed reservation returns `EAI_MEMORY` with no partial list.
fn records(
    host: Option<&str>,
    serv: Option<&str>,
    hints: &Hints,
    env: &Env,
    order: &HostOrder,
) -> Result<Vec<AddrInfoRec>, Eai> {
    if host.is_none() && serv.is_none() {
        return Err(Eai::NoName);
    }
    if hints.flags & !raven_libc_resolv::AI_MASK != 0 {
        return Err(Eai::BadFlags);
    }
    if !hints.family_valid() {
        return Err(Eai::Family);
    }
    let (family, no_family) = addrconfig(hints, env);
    let services = raven_libc_resolv::lookup_serv(
        env.files,
        serv,
        hints.protocol,
        hints.socktype,
        hints.flags,
    )?;
    let name = raven_libc_resolv::lookup_name(host, family, hints.flags, env, order)?;
    if no_family {
        return Err(Eai::NoData);
    }
    let canon = if name.canon.is_empty() {
        None
    } else {
        Some(name.canon.clone())
    };
    let addresses = name.addrs.len().min(raven_libc_resolv::MAXADDRS);
    let services_len = services.len().min(raven_libc_resolv::MAXSERVS);
    let expected = addresses.saturating_mul(services_len);
    let mut out: Vec<AddrInfoRec> = Vec::new();
    reserve(&mut out, expected)?;
    for address in name.addrs.iter().take(addresses) {
        for service in services.iter().take(services_len) {
            let sockaddr = SockAddr::with_scope(address.ip(), service.port, address.scope);
            out.push(AddrInfoRec {
                flags: hints.flags,
                family: address.family.af(),
                socktype: service.socktype,
                protocol: service.proto,
                addr: sockaddr,
                canonname: canon.clone(),
            });
        }
    }
    if out.is_empty() {
        return Err(Eai::NoName);
    }
    Ok(out)
}

/// `getaddrinfo` over the real net seams.
pub fn getaddrinfo<B: NetBackend, F: SocketFds, E: NetEnv, U: UnixBackend>(
    net: &Net<B, F, E, U>,
    files: &dyn FileSource,
    host: Option<&str>,
    serv: Option<&str>,
    hints: &Hints,
) -> Result<Vec<AddrInfoRec>, Eai> {
    let dns = net.dns_io();
    let probe = net.probe();
    let ifnames = net.ifnames();
    let environment = make_env(files, &dns, &dns, &dns, &probe, &ifnames);
    let nss = raven_libc_nss::load_cached(files, net.env.monotonic_ms());
    let order = HostOrder::from_nss(&nss);
    records(host, serv, hints, &environment, &order)
}

/// `getnameinfo` over the real net seams.
pub fn getnameinfo<B: NetBackend, F: SocketFds, E: NetEnv, U: UnixBackend>(
    net: &Net<B, F, E, U>,
    files: &dyn FileSource,
    addr: &SockAddr,
    hostlen: usize,
    servlen: usize,
    flags: i32,
) -> Result<(Option<alloc::string::String>, Option<alloc::string::String>), Eai> {
    let dns = net.dns_io();
    let probe = net.probe();
    let ifnames = net.ifnames();
    let environment = make_env(files, &dns, &dns, &dns, &probe, &ifnames);
    let nss = raven_libc_nss::load_cached(files, net.env.monotonic_ms());
    let order = HostOrder::from_nss(&nss);
    raven_libc_resolv::getnameinfo(addr, hostlen, servlen, flags, &environment, &order)
}

#[cfg(test)]
#[path = "netdb_ut.rs"]
mod tests;
