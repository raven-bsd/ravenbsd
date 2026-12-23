// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Tests for the public resolver identity: retained configuration and fallible results.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use raven_libc_abi::socket::{AF_INET, AF_INET6, AF_UNSPEC};
use raven_libc_nss::FileSource;
use raven_libc_nss::retained::Snapshots;
use raven_libc_platform::backend::FakeSys;
use raven_libc_resolv::{AddrInfoRec, Eai, Hints};

use super::*;
use crate::FakeNetd;
use crate::block::Deadline;

/// OpenBSD `asr.c` `RELOAD_DELAY` in milliseconds.
const DONOR_RELOAD_DELAY_MS: u64 = 15_000;

struct Files {
    snapshots: alloc::boxed::Box<Snapshots>,
    data: RefCell<BTreeMap<String, Vec<u8>>>,
    nsswitch: Cell<usize>,
    hosts: Cell<usize>,
    resolv: Cell<usize>,
}

impl Files {
    fn new() -> Self {
        let mut data = BTreeMap::new();
        data.insert(
            String::from("/etc/nsswitch.conf"),
            b"hosts: files dns\n".to_vec(),
        );
        data.insert(String::from("/etc/hosts"), Vec::new());
        data.insert(
            String::from("/etc/resolv.conf"),
            b"nameserver 192.0.2.7\noptions timeout:2 attempts:2\n".to_vec(),
        );
        Self {
            snapshots: alloc::boxed::Box::default(),
            data: RefCell::new(data),
            nsswitch: Cell::new(0),
            hosts: Cell::new(0),
            resolv: Cell::new(0),
        }
    }

    fn put(&self, path: &str, bytes: &[u8]) {
        self.data
            .borrow_mut()
            .insert(String::from(path), bytes.to_vec());
    }

    fn reads(&self) -> (usize, usize, usize) {
        (self.nsswitch.get(), self.hosts.get(), self.resolv.get())
    }
}

impl FileSource for Files {
    fn snapshots(&self) -> Option<&Snapshots> {
        Some(&self.snapshots)
    }

    fn read_file(&self, path: &str, _max: usize) -> Result<Vec<u8>, i32> {
        match path {
            "/etc/nsswitch.conf" => self.nsswitch.set(self.nsswitch.get().saturating_add(1)),
            "/etc/hosts" => self.hosts.set(self.hosts.get().saturating_add(1)),
            "/etc/resolv.conf" => self.resolv.set(self.resolv.get().saturating_add(1)),
            _ => {}
        }
        self.data
            .borrow()
            .get(path)
            .cloned()
            .ok_or(raven_libc_abi::errno::ENOENT)
    }
}

fn net() -> (Net<FakeNetd, FakeNetd, FakeNetd>, FakeNetd) {
    let fake = FakeNetd::new();
    (Net::new(fake.clone(), fake.clone(), fake.clone()), fake)
}

fn hints() -> Hints {
    Hints {
        family: AF_INET,
        socktype: raven_libc_resolv::SOCK_STREAM,
        ..Hints::default()
    }
}

#[test]
fn independent_sources_at_the_same_time_keep_distinct_resolver_snapshots() {
    let (net, fake) = net();
    let first = Files::new();
    let second = Files::new();
    first.put("/etc/hosts", b"192.0.2.61 source.example\n");
    second.put("/etc/hosts", b"192.0.2.62 source.example\n");
    fake.add_dns_answer(b"dns.example", 1, &[192, 0, 2, 63]);
    for (files, expected) in [(&first, 61), (&second, 62), (&first, 61), (&second, 62)] {
        let host = getaddrinfo(&net, files, Some("source.example"), Some("80"), &hints()).unwrap();
        assert_eq!(host[0].addr.ip.as_bytes(), &[192, 0, 2, expected]);
        let dns = getaddrinfo(&net, files, Some("dns.example"), Some("80"), &hints()).unwrap();
        assert_eq!(dns[0].addr.ip.as_bytes(), &[192, 0, 2, 63]);
        assert_eq!(files.reads(), (1, 1, 1));
    }
}

#[test]
fn resolver_identity_retains_the_config_snapshot() {
    let (net, fake) = net();
    fake.add_dns_answer(b"one.example", 1, &[192, 0, 2, 11]);
    fake.add_dns_answer(b"two.example", 1, &[192, 0, 2, 12]);
    let files = Files::new();
    let first = getaddrinfo(&net, &files, Some("one.example"), Some("80"), &hints()).expect("one");
    let second = getaddrinfo(&net, &files, Some("two.example"), Some("80"), &hints()).expect("two");
    assert_eq!(first[0].addr.ip.as_bytes(), &[192, 0, 2, 11]);
    assert_eq!(second[0].addr.ip.as_bytes(), &[192, 0, 2, 12]);
    assert_eq!(files.reads(), (1, 1, 1));
}

#[test]
fn resolver_identity_reloads_config_and_applies_the_source_policy() {
    let (net, fake) = net();
    fake.add_dns_answer(b"one.example", 1, &[192, 0, 2, 21]);
    fake.add_dns_answer(b"two.example", 1, &[192, 0, 2, 22]);
    let files = Files::new();
    let first = getaddrinfo(&net, &files, Some("one.example"), Some("80"), &hints()).expect("one");
    assert_eq!(first[0].addr.ip.as_bytes(), &[192, 0, 2, 21]);
    assert_eq!(files.reads(), (1, 1, 1));

    // Within the donor reload delay the changed files are not re-read.
    fake.advance(DONOR_RELOAD_DELAY_MS - 1);
    files.put(
        "/etc/nsswitch.conf",
        b"hosts: files [NOTFOUND=return] dns\n",
    );
    files.put("/etc/resolv.conf", b"nameserver 192.0.2.8\n");
    let _ = getaddrinfo(&net, &files, Some("two.example"), Some("80"), &hints());
    assert_eq!(files.reads(), (1, 1, 1));

    // After the delay the NSS policy is reloaded and stops before DNS.
    fake.advance(1);
    fake.clear_log();
    let missing = getaddrinfo(&net, &files, Some("missing.example"), Some("80"), &hints());
    assert_eq!(missing, Err(Eai::NoName));
    assert_eq!(files.reads(), (2, 2, 1));
    assert!(!fake.log().iter().any(|entry| matches!(
        entry,
        crate::fake::WireLog::Open(path) if path.starts_with(b"net:udp")
    )));

    // A later reload restores DNS and re-reads the resolver configuration.
    fake.advance(DONOR_RELOAD_DELAY_MS);
    files.put("/etc/nsswitch.conf", b"hosts: files dns\n");
    files.put(
        "/etc/resolv.conf",
        b"nameserver 192.0.2.9\noptions timeout:2 attempts:2\n",
    );
    let resolved =
        getaddrinfo(&net, &files, Some("two.example"), Some("80"), &hints()).expect("two");
    assert_eq!(resolved[0].addr.ip.as_bytes(), &[192, 0, 2, 22]);
    assert_eq!(files.reads(), (3, 3, 2));
}

#[test]
fn resolver_identity_reports_memory_without_a_partial_list() {
    // Force the exact fallible reservation used by `records`: a record count that cannot
    // be represented as a capacity makes `try_reserve_exact` fail. The returned list must
    // stay empty so the caller's `EAI_MEMORY` cleanup has nothing partial to free.
    let mut out: Vec<AddrInfoRec> = Vec::new();
    let impossible = usize::MAX
        .checked_div(core::mem::size_of::<AddrInfoRec>())
        .unwrap_or(usize::MAX)
        .saturating_add(1);
    assert_eq!(reserve(&mut out, impossible), Err(Eai::Memory));
    assert!(out.is_empty());

    // The ordinary reservation still succeeds and the list builds.
    let (net, fake) = net();
    fake.add_dns_answer(b"mem.example", 1, &[192, 0, 2, 31]);
    let files = Files::new();
    let all_services = Hints {
        family: AF_INET,
        socktype: 0,
        protocol: 0,
        ..Hints::default()
    };
    let result = getaddrinfo(&net, &files, Some("mem.example"), Some("80"), &all_services)
        .expect("ordinary allocation");
    assert_eq!(result.len(), 2);
}

#[test]
fn public_family_translates_to_the_resolver_domain() {
    assert_eq!(
        resolver_family(AF_UNSPEC),
        Some(raven_libc_resolv::AF_UNSPEC)
    );
    assert_eq!(resolver_family(AF_INET), Some(raven_libc_resolv::AF_INET));
    assert_eq!(resolver_family(AF_INET6), Some(raven_libc_resolv::AF_INET6));
}

#[test]
fn resolver_family_translates_back_to_the_public_profile() {
    assert_eq!(public_family(raven_libc_resolv::AF_UNSPEC), AF_UNSPEC);
    assert_eq!(public_family(raven_libc_resolv::AF_INET), AF_INET);
    assert_eq!(public_family(raven_libc_resolv::AF_INET6), AF_INET6);
}

#[test]
fn the_resolver_ipv6_value_is_not_a_public_family() {
    // The resolver's IPv6 value (10) is not a public socket family in this profile, so it
    // must not be accepted as one by the public-to-resolver direction.
    assert_eq!(resolver_family(raven_libc_resolv::AF_INET6), None);
}

/// The shell's network clock adapter over the deterministic kernel model.
///
/// `FakeSys` mirrors `kernel/src/syscall/basic.rs::clock_get`: it accepts the wire ids
/// `REALTIME = 0` and `MONOTONIC = 1` and returns `EINVAL` for every other id.
struct NetworkClock<'a> {
    kernel: &'a FakeSys,
}

impl NetEnv for NetworkClock<'_> {
    fn monotonic_ms(&self) -> u64 {
        crate::block::monotonic_ms(self.kernel)
    }

    fn entropy(&self, _buf: &mut [u8]) -> bool {
        true
    }

    fn now_secs(&self) -> i64 {
        0
    }
}

#[test]
fn network_clock_advances_across_wait_retries() {
    let fake = FakeNetd::new();
    fake.add_dns_answer(b"reload.example", 1, &[192, 0, 2, 51]);
    let kernel = FakeSys::new();

    // The adapter must request the kernel wire monotonic clock; the public value is not one.
    let before = NetworkClock { kernel: &kernel }.monotonic_ms();
    kernel.advance_ns(20_000_000);
    let env = NetworkClock { kernel: &kernel };
    assert_eq!(env.monotonic_ms() - before, 20);

    // One deadline is reused across readiness retries and counts down as time advances.
    let deadline = Deadline::new(&env, Some(50));
    kernel.advance_ns(10_000_000);
    assert_eq!(deadline.remaining(&env), Some(40));

    // The resolver's retained snapshot must see the advancing stamp and reload after the
    // OpenBSD `asr_check_reload` interval.
    let net = Net::new(fake.clone(), fake.clone(), NetworkClock { kernel: &kernel });
    let files = Files::new();
    let first =
        getaddrinfo(&net, &files, Some("reload.example"), Some("80"), &hints()).expect("first");
    assert_eq!(first[0].addr.ip.as_bytes(), &[192, 0, 2, 51]);
    assert_eq!(files.reads(), (1, 1, 1));

    kernel.advance_ns((DONOR_RELOAD_DELAY_MS - 1) * 1_000_000);
    files.put(
        "/etc/nsswitch.conf",
        b"hosts: files [NOTFOUND=return] dns\n",
    );
    files.put("/etc/resolv.conf", b"nameserver 192.0.2.8\n");
    let _ = getaddrinfo(&net, &files, Some("reload.example"), Some("80"), &hints());
    assert_eq!(files.reads(), (1, 1, 1));

    kernel.advance_ns(1_000_000);
    fake.clear_log();
    let missing = getaddrinfo(&net, &files, Some("missing.example"), Some("80"), &hints());
    assert_eq!(missing, Err(Eai::NoName));
    assert_eq!(files.reads(), (2, 2, 1));
    assert!(!fake.log().iter().any(|entry| matches!(
        entry,
        crate::fake::WireLog::Open(path) if path.starts_with(b"net:udp")
    )));
}
