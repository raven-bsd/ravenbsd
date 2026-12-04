// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Parity with `raven-linux-abi` (T4b) and the crate's own frozen-value contract.
//!
//! The parity half parses the Rust source of `raven-linux-abi` exactly as doc 14 4.7 asks
//! (`pub const NAME: u32 = N;`, taking the `x86_64` submodule for per-arch names) and compares
//! every overlapping name with the generated `ALL` tables. The contract half asserts the
//! doc 14 4.6 values that a user of the crate sees.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;

fn repo_path(relative: &str) -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../..")).join(relative)
}

fn read(relative: &str) -> String {
    std::fs::read_to_string(repo_path(relative)).unwrap_or_else(|error| {
        panic!("cannot read {relative}: {error}");
    })
}

/// Parse `[[deviation]]` blocks into (name, against) pairs without a TOML dependency.
fn deviations() -> Vec<(String, String)> {
    let text = read("libc/ravenlibc/abi/deviations.toml");
    let mut rows = Vec::new();
    let mut name = None;
    let mut against = None;
    let mut flush = |name: &mut Option<String>, against: &mut Option<String>| {
        if let (Some(name), Some(against)) = (name.take(), against.take()) {
            rows.push((name, against));
        }
    };
    for line in text.lines() {
        let line = line.trim();
        if line == "[[deviation]]" {
            flush(&mut name, &mut against);
            continue;
        }
        if let Some(value) = line.strip_prefix("name = \"") {
            name = Some(value.trim_end_matches('"').to_string());
        } else if let Some(value) = line.strip_prefix("against = \"") {
            against = Some(value.trim_end_matches('"').to_string());
        }
    }
    flush(&mut name, &mut against);
    rows
}

fn linux_abi_deviations() -> BTreeMap<String, ()> {
    deviations()
        .into_iter()
        .filter(|(_, against)| against == "linux-abi")
        .map(|(name, _)| (name, ()))
        .collect()
}

/// Parse `pub const NAME: u32 = N;` from `flags.rs`, preferring the `x86_64` submodule.
fn parse_flags() -> BTreeMap<String, i64> {
    let text = read("crates/raven-linux-abi/src/flags.rs");
    let mut modules: Vec<String> = Vec::new();
    let mut seen: BTreeMap<String, (bool, i64)> = BTreeMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("pub mod ")
            && let Some(name) = rest.strip_suffix(" {")
        {
            modules.push(name.to_string());
            continue;
        }
        if trimmed == "}" {
            if !modules.is_empty() {
                modules.pop();
            }
            continue;
        }
        let Some(rest) = trimmed.strip_prefix("pub const ") else {
            continue;
        };
        let Some((name, value)) = rest.split_once(": u32 = ") else {
            continue;
        };
        let Some(value) = value.strip_suffix(';') else {
            continue;
        };
        let Ok(value) = value.parse::<i64>() else {
            continue;
        };
        let is_x86 = modules.iter().any(|module| module == "x86_64");
        let slot = seen.entry(name.to_string()).or_insert((false, value));
        if is_x86 && !slot.0 {
            *slot = (true, value);
        }
    }
    seen.into_iter()
        .map(|(name, (_, value))| (name, value))
        .collect()
}

/// Parse `pub const NAME: u16 = N;` from `errno.rs`.
fn parse_errno() -> BTreeMap<String, i64> {
    let text = read("crates/raven-linux-abi/src/errno.rs");
    let mut rows = BTreeMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("pub const ") else {
            continue;
        };
        let Some((name, value)) = rest.split_once(": u16 = ") else {
            continue;
        };
        let Some(value) = value.strip_suffix(';') else {
            continue;
        };
        if let Ok(value) = value.parse::<i64>() {
            rows.insert(name.to_string(), value);
        }
    }
    rows
}

#[test]
fn flag_parity_with_raven_linux_abi() {
    let linux = parse_flags();
    let deviations = linux_abi_deviations();
    let mut compared = 0usize;
    let mut mismatches = Vec::new();
    // The native signal domain is FreeBSD (S713); `raven-linux-abi` keeps the Linux values and
    // is checked by `native_signal_domain_and_linux_keep_their_values` below. The wait selectors
    // are likewise native-domain values.
    const NATIVE_WAIT: &[&str] = &["WEXITED", "WCONTINUED", "WNOWAIT"];
    for group in [
        &raven_libc_abi::fcntl::ALL,
        &raven_libc_abi::mman::ALL,
        &raven_libc_abi::socket::ALL,
        &raven_libc_abi::netinet::ALL,
        &raven_libc_abi::poll::ALL,
        &raven_libc_abi::time::ALL,
        &raven_libc_abi::resource::ALL,
        &raven_libc_abi::misc::ALL,
    ] {
        for (name, value) in *group {
            let Some(their) = linux.get(*name) else {
                continue;
            };
            if deviations.contains_key(*name) || NATIVE_WAIT.contains(name) {
                continue;
            }
            compared += 1;
            if *value != i128::from(*their) {
                mismatches.push(format!("{name}: ours {value}, linux-abi {their}"));
            }
        }
    }
    assert!(mismatches.is_empty(), "{mismatches:#?}");
    assert!(compared > 250, "only {compared} names compared");
    println!("linux-abi flag parity: compared {compared} constants");
}

#[test]
fn native_signal_domain_and_linux_keep_their_values() {
    // FreeBSD sys/sys/signal.h at the S700 pin owns the native numbers; raven-linux-abi keeps
    // the Linux personality numbers and must not be renumbered with the native table.
    let linux = parse_flags();
    for (name, native, linux_value) in [
        ("SIGUSR1", raven_libc_abi::signal::SIGUSR1, 10),
        ("SIGUSR2", raven_libc_abi::signal::SIGUSR2, 12),
        ("SIGCHLD", raven_libc_abi::signal::SIGCHLD, 17),
        ("SIGCONT", raven_libc_abi::signal::SIGCONT, 18),
        ("SIGSTOP", raven_libc_abi::signal::SIGSTOP, 19),
        ("SIGTSTP", raven_libc_abi::signal::SIGTSTP, 20),
        ("SIGURG", raven_libc_abi::signal::SIGURG, 23),
        ("SIGSYS", raven_libc_abi::signal::SIGSYS, 31),
    ] {
        assert_ne!(
            i128::from(native),
            i128::from(linux_value),
            "{name} must not use Linux"
        );
        assert_eq!(
            linux.get(name),
            Some(&linux_value),
            "{name} linux-abi value"
        );
    }
    assert_eq!(raven_libc_abi::signal::SIGUSR1, 30);
    assert_eq!(raven_libc_abi::signal::SIGEMT, 7);
    assert_eq!(raven_libc_abi::signal::SIGBUS, 10);
    assert_eq!(raven_libc_abi::signal::SIGSYS, 12);
    assert_eq!(raven_libc_abi::signal::SIGURG, 16);
    assert_eq!(raven_libc_abi::signal::SIGCHLD, 20);
    assert_eq!(raven_libc_abi::signal::SIGCONT, 19);
    assert_eq!(raven_libc_abi::signal::SIGUSR2, 31);
}

#[test]
fn native_wait_selectors_are_freebsd() {
    // FreeBSD sys/sys/wait.h: WCONTINUED 4, WEXITED 16, WNOWAIT 8. The Linux personality keeps
    // its own values in raven-linux-abi and is not asserted from this native ABI table.
    assert_eq!(raven_libc_abi::misc::WCONTINUED, 4);
    assert_eq!(raven_libc_abi::misc::WEXITED, 16);
    assert_eq!(raven_libc_abi::misc::WNOWAIT, 8);
}

#[test]
fn errno_domains_are_separate() {
    // `raven-linux-abi` is the Linux UAPI table and must not follow the native cutover. The
    // native table is FreeBSD-valued (DR-69); these boundary facts prove neither domain
    // silently aliased the other.
    let linux = parse_errno();
    assert_eq!(linux.len(), 133, "raven-linux-abi errno table changed");
    for name in [
        "EAGAIN",
        "EDEADLK",
        "ENOSYS",
        "EADDRINUSE",
        "EOVERFLOW",
        "EILSEQ",
    ] {
        assert!(linux.contains_key(name), "raven-linux-abi lacks {name}");
        assert!(
            raven_libc_abi::errno::ALL
                .iter()
                .any(|(candidate, _)| *candidate == name),
            "libc native errno lacks {name}"
        );
    }
    for (name, native, linux_value) in [
        ("EAGAIN", 35, 11),
        ("EDEADLK", 11, 35),
        ("ENOSYS", 78, 38),
        ("EADDRINUSE", 48, 98),
        ("EOVERFLOW", 84, 75),
        ("EILSEQ", 86, 84),
    ] {
        let ours = raven_libc_abi::errno::ALL
            .iter()
            .find(|(candidate, _)| *candidate == name)
            .expect("checked above")
            .1;
        let theirs = i128::from(*linux.get(name).expect("checked above"));
        assert_eq!(ours, i128::from(native), "native {name}");
        assert_eq!(theirs, i128::from(linux_value), "linux {name}");
        assert_ne!(ours, theirs, "{name} domains aliased");
    }
    assert_eq!(
        raven_libc_abi::errno::EWOULDBLOCK,
        raven_libc_abi::errno::EAGAIN
    );
    assert_eq!(*linux.get("EWOULDBLOCK").expect("linux alias"), 11);
    println!("native and Linux errno domains are separate");
}

#[test]
fn no_linux_abi_deviation_is_stale() {
    let linux = parse_flags();
    let our = [
        &raven_libc_abi::fcntl::ALL,
        &raven_libc_abi::mman::ALL,
        &raven_libc_abi::signal::ALL,
        &raven_libc_abi::socket::ALL,
        &raven_libc_abi::poll::ALL,
        &raven_libc_abi::time::ALL,
        &raven_libc_abi::resource::ALL,
        &raven_libc_abi::misc::ALL,
    ];
    for name in linux_abi_deviations().keys() {
        let ours = our
            .iter()
            .flat_map(|group| group.iter())
            .find(|(candidate, _)| candidate == name)
            .unwrap_or_else(|| panic!("deviation {name} has no libc constant"));
        let theirs = linux
            .get(name)
            .unwrap_or_else(|| panic!("deviation {name} has no linux-abi constant"));
        assert_ne!(
            ours.1,
            i128::from(*theirs),
            "stale linux-abi deviation for {name}"
        );
    }
}

#[test]
fn errno_values_are_the_frozen_table() {
    assert_eq!(raven_libc_abi::errno::EPERM, 1);
    assert_eq!(raven_libc_abi::errno::ENOENT, 2);
    assert_eq!(raven_libc_abi::errno::EAGAIN, 35);
    assert_eq!(
        raven_libc_abi::errno::EAGAIN,
        raven_libc_abi::errno::EWOULDBLOCK
    );
    assert_eq!(raven_libc_abi::errno::ENOTSUP, 45);
    assert_eq!(
        raven_libc_abi::errno::ENOTSUP,
        raven_libc_abi::errno::EOPNOTSUPP
    );
    assert_eq!(raven_libc_abi::errno::ENOATTR, 87);
    assert_eq!(raven_libc_abi::errno::EDOOFUS, 88);
    assert_eq!(raven_libc_abi::errno::EDEADLK, 11);
    assert_eq!(raven_libc_abi::errno::ENOLCK, 77);
    assert_eq!(raven_libc_abi::errno::EINTEGRITY, 97);
    for value in 1i128..=97 {
        assert!(
            raven_libc_abi::errno::ALL
                .iter()
                .any(|(_, candidate)| *candidate == value),
            "native errno {value} is missing"
        );
    }
    // 97 donor names plus the EWOULDBLOCK and ENOTSUP alias rows.
    // 97 donor names plus the EWOULDBLOCK/ENOTSUP aliases and the K631
    // ETIME/EBADFD extensions.
    assert_eq!(raven_libc_abi::errno::ALL.len(), 101);
}

#[test]
fn errno_classification() {
    assert!(raven_libc_abi::errno::Errno(1).is_linux());
    assert!(raven_libc_abi::errno::Errno(133).is_linux());
    assert!(!raven_libc_abi::errno::Errno(41).is_linux());
    assert!(!raven_libc_abi::errno::Errno(58).is_linux());
    assert!(!raven_libc_abi::errno::Errno(1000).is_linux());
    assert!(raven_libc_abi::errno::Errno(1000).is_bsd_extra());
    assert!(raven_libc_abi::errno::Errno(1013).is_bsd_extra());
    assert!(!raven_libc_abi::errno::Errno(1).is_bsd_extra());
    assert_eq!(raven_libc_abi::errno::Errno(1).name(), Some("EPERM"));
    assert_eq!(raven_libc_abi::errno::Errno(4000).name(), None);
}

#[test]
fn flag_values_are_the_frozen_table() {
    assert_eq!(raven_libc_abi::fcntl::O_ACCMODE, 3);
    assert_eq!(raven_libc_abi::fcntl::O_LARGEFILE, 0);
    assert_eq!(raven_libc_abi::fcntl::AT_FDCWD, -100);
    assert_eq!(raven_libc_abi::mman::MAP_HUGE_16KB, 14 << 26);
    assert_eq!(raven_libc_abi::mman::MAP_32BIT, 0x80000);
    assert_eq!(
        raven_libc_abi::resource::RLIM_INFINITY,
        0x7fff_ffff_ffff_ffff
    );
    assert_eq!(raven_libc_abi::socket::SOMAXCONN, 4096);
    assert_eq!(raven_libc_abi::socket::AF_ROUTE, 128);
    assert_eq!(raven_libc_abi::socket::AF_LINK, 129);
    assert_eq!(raven_libc_abi::signal::SIGRTMIN, 35);
    assert_eq!(raven_libc_abi::signal::SIGRTMAX, 64);
    assert_eq!(raven_libc_abi::signal::NSIG, 32);
    // FreeBSD sys/sys/_sigaltstack.h with sys/{x86,arm64}/include/_limits.h. The generator
    // currently collapses the two per-arch rows to the last value, so x86 is still red here;
    // the hdrgen per-arch fix is the recorded S713 blocker.
    #[cfg(target_arch = "x86_64")]
    {
        assert_eq!(raven_libc_abi::signal::MINSIGSTKSZ, 2048);
        assert_eq!(raven_libc_abi::signal::SIGSTKSZ, 34816);
    }
    #[cfg(target_arch = "aarch64")]
    {
        assert_eq!(raven_libc_abi::signal::MINSIGSTKSZ, 4096);
        assert_eq!(raven_libc_abi::signal::SIGSTKSZ, 36864);
    }
}

#[test]
fn limits_are_the_frozen_table() {
    assert_eq!(raven_libc_abi::limits::ARG_MAX, 131072);
    assert_eq!(raven_libc_abi::limits::NGROUPS_MAX, 1023);
    assert_eq!(raven_libc_abi::limits::HOST_NAME_MAX, 64);
    assert_eq!(raven_libc_abi::limits::PTHREAD_STACK_MIN, 16384);
    assert_eq!(raven_libc_abi::limits::PTHREAD_KEYS_MAX, 128);
    assert_eq!(raven_libc_abi::limits::NL_ARGMAX, 64);
    assert_eq!(raven_libc_abi::limits::SEM_VALUE_MAX, 0x7fffffff);
    assert_eq!(raven_libc_abi::limits::CLK_TCK, 100);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn page_size_is_x86_64_only() {
    assert_eq!(raven_libc_abi::limits::PAGESIZE, 4096);
    assert_eq!(raven_libc_abi::limits::PAGE_SIZE, 4096);
}

#[test]
fn byte_order_and_socket_types_are_the_frozen_table() {
    assert_eq!(raven_libc_abi::netinet::INADDR_BROADCAST, 0xffff_ffff);
    assert_eq!(raven_libc_abi::netinet::INADDR_LOOPBACK, 0x7f00_0001);
    assert_eq!(raven_libc_abi::netinet::TCP_CORK, 3);
    assert_eq!(raven_libc_abi::netinet::TCP_NOPUSH, 3);
    assert_eq!(raven_libc_abi::poll::POLLIN, 1);
    assert_eq!(raven_libc_abi::poll::POLLRDHUP, 0x4000);
    assert_eq!(raven_libc_abi::time::CLOCKS_PER_SEC, 128);
    assert_eq!(raven_libc_abi::misc::FD_SETSIZE, 1024);
    assert_eq!(raven_libc_abi::misc::EAI_OVERFLOW, -12);
    assert_eq!(raven_libc_abi::pthread::PTHREAD_MUTEX_RECURSIVE, 2);
}

#[test]
fn char_signedness_matches_the_compiler() {
    assert_eq!(
        raven_libc_abi::types::CHAR_IS_SIGNED,
        core::ffi::c_char::MIN != 0
    );
    assert_eq!(core::mem::size_of::<raven_libc_abi::types::wchar_t>(), 4);
    assert_eq!(core::mem::size_of::<raven_libc_abi::types::time_t>(), 8);
    assert_eq!(core::mem::size_of::<raven_libc_abi::types::off_t>(), 8);
    assert_eq!(core::mem::size_of::<raven_libc_abi::types::pthread_t>(), 8);
}

#[test]
fn stat_layout_and_zero() {
    let stat = raven_libc_abi::layout::find("stat").expect("stat");
    assert_eq!(
        stat.size,
        core::mem::size_of::<raven_libc_abi::structs::Stat>()
    );
    assert_eq!(
        stat.align,
        core::mem::align_of::<raven_libc_abi::structs::Stat>()
    );
    let zero = raven_libc_abi::structs::Stat::ZERO;
    assert_eq!(zero.st_dev, 0);
    assert_eq!(zero.st_ino, 0);
    assert_eq!(zero.st_nlink, 0);
    assert_eq!(zero.st_blocks, 0);
    assert_eq!(zero.st_spare, [0; 9]);
    assert_eq!(zero.st_birthtim, raven_libc_abi::structs::Timespec::ZERO);
    assert_eq!(zero.st_atim, raven_libc_abi::structs::Timespec::ZERO);
    assert_eq!(zero.st_mtim.tv_nsec, 0);
}

#[test]
fn every_record_runtime_layout_matches_the_constant_table() {
    assert_eq!(raven_libc_abi::layout::STRUCTS.len(), 28);
    assert_eq!(core::mem::size_of::<raven_libc_abi::structs::Flock>(), 32);
    assert_eq!(
        core::mem::offset_of!(raven_libc_abi::structs::Flock, l_start),
        8
    );
    assert_eq!(
        core::mem::size_of::<raven_libc_abi::structs::Utsname>(),
        1280
    );
    assert_eq!(core::mem::size_of::<raven_libc_abi::structs::Passwd>(), 80);
    assert_eq!(
        core::mem::size_of::<raven_libc_abi::structs::Sigaction>(),
        152
    );
    assert_eq!(
        core::mem::offset_of!(raven_libc_abi::structs::Sigaction, sa_mask),
        8
    );
    assert_eq!(core::mem::size_of::<raven_libc_abi::structs::Rusage>(), 272);
}

// --- Direct x86_64 Rust-vs-clang comparison -------------------------------------------------

const C_FIXTURE: &str = r#"
#include <stddef.h>
#include <stdarg.h>

typedef struct { long tv_sec; long tv_nsec; } __ab_timespec;
typedef struct { long tv_sec; long tv_usec; } __ab_timeval;
typedef struct { __ab_timespec it_interval; __ab_timespec it_value; } __ab_itimerspec;
typedef struct { void *iov_base; unsigned long iov_len; } __ab_iovec;
typedef struct { unsigned long st_dev; unsigned long st_ino; unsigned long st_nlink;
  unsigned short st_mode; short st_bsdflags; unsigned int st_uid; unsigned int st_gid;
  int st_padding1; unsigned long st_rdev; __ab_timespec st_atim; __ab_timespec st_mtim;
  __ab_timespec st_ctim; __ab_timespec st_birthtim; long st_size; long st_blocks;
  int st_blksize; unsigned int st_flags; unsigned long st_gen; unsigned long st_filerev;
  unsigned long st_spare[9]; } __ab_stat;
typedef struct { unsigned long d_fileno; long d_off; unsigned short d_reclen;
  unsigned char d_type; unsigned char d_pad0; unsigned short d_namlen;
  unsigned short d_pad1; char d_name[256]; } __ab_dirent;
typedef struct { unsigned char sa_len; unsigned char sa_family; char sa_data[14]; } __ab_sockaddr;
typedef struct { unsigned char sin_len; unsigned char sin_family; unsigned short sin_port;
  unsigned int sin_addr; unsigned char sin_zero[8]; } __ab_sockaddr_in;
typedef struct { unsigned char sin6_len; unsigned char sin6_family; unsigned short sin6_port;
  unsigned int sin6_flowinfo; unsigned char sin6_addr[16];
  unsigned int sin6_scope_id; } __ab_sockaddr_in6;
typedef struct { unsigned char sun_len; unsigned char sun_family;
  char sun_path[104]; } __ab_sockaddr_un;
typedef struct { unsigned char ss_len; unsigned char ss_family; unsigned char __ss_pad1[6];
  long __ss_align; unsigned char __ss_pad2[112]; } __ab_sockaddr_storage;
typedef struct { void *msg_name; unsigned int msg_namelen; void *msg_iov; int msg_iovlen;
  void *msg_control; unsigned int msg_controllen; int msg_flags; } __ab_msghdr;
typedef struct { __ab_msghdr msg_hdr; long msg_len; } __ab_mmsghdr;
typedef struct { unsigned int cmsg_len; int cmsg_level; int cmsg_type; } __ab_cmsghdr;
typedef struct { int ai_flags; int ai_family; int ai_socktype; int ai_protocol;
  unsigned int ai_addrlen; void *ai_canonname; void *ai_addr; void *ai_next; } __ab_addrinfo;
typedef struct { int tm_sec; int tm_min; int tm_hour; int tm_mday; int tm_mon; int tm_year;
  int tm_wday; int tm_yday; int tm_isdst; long tm_gmtoff; void *tm_zone; } __ab_tm;
typedef struct { int fd; short events; short revents; } __ab_pollfd;
typedef struct { unsigned long rlim_cur; unsigned long rlim_max; } __ab_rlimit;
typedef struct { __ab_timeval ru_utime; __ab_timeval ru_stime;
  long ru_maxrss, ru_ixrss, ru_idrss, ru_isrss, ru_minflt, ru_majflt, ru_nswap, ru_inblock,
  ru_oublock, ru_msgsnd, ru_msgrcv, ru_nsignals, ru_nvcsw, ru_nivcsw;
  long __reserved[16]; } __ab_rusage;
typedef struct { char sysname[256]; char nodename[256]; char release[256]; char version[256];
  char machine[256]; } __ab_utsname;
typedef union { unsigned long __u; unsigned char __b[128]; } __ab_sigset_t;
typedef struct { void *sa_handler; __ab_sigset_t sa_mask; int sa_flags; void *sa_restorer; } __ab_sigaction;
typedef struct { void *ss_sp; int ss_flags; unsigned long ss_size; } __ab_stack_t;
typedef struct { int si_signo; int si_errno; int si_code; int __pad; unsigned long __si_fields[14]; } __ab_siginfo_t;
typedef struct { unsigned int c_iflag; unsigned int c_oflag; unsigned int c_cflag;
  unsigned int c_lflag; unsigned char c_cc[20];
  unsigned int c_ispeed; unsigned int c_ospeed; } __ab_termios;
typedef struct { unsigned long f_bavail, f_bfree, f_blocks, f_favail, f_ffree, f_files,
  f_bsize, f_flag, f_frsize, f_fsid, f_namemax; } __ab_statvfs;
typedef struct { void *pw_name; void *pw_passwd; unsigned int pw_uid; unsigned int pw_gid;
  long pw_change; void *pw_class; void *pw_gecos; void *pw_dir; void *pw_shell;
  long pw_expire; int pw_fields; } __ab_passwd;
typedef struct { void *gr_name; void *gr_passwd; unsigned int gr_gid; void *gr_mem; } __ab_group;
typedef struct { short l_type; short l_whence; long l_start; long l_len; int l_pid; } __ab_flock;

#define REC(name) \
  const int sz_##name = sizeof(__ab_##name); \
  const int al_##name = _Alignof(__ab_##name);
REC(timespec) REC(timeval) REC(itimerspec) REC(iovec) REC(stat) REC(dirent)
REC(sockaddr) REC(sockaddr_in) REC(sockaddr_in6) REC(sockaddr_un) REC(sockaddr_storage)
REC(msghdr) REC(mmsghdr) REC(cmsghdr) REC(addrinfo) REC(tm) REC(pollfd) REC(rlimit) REC(rusage)
REC(utsname) REC(sigaction) REC(stack_t) REC(siginfo_t) REC(termios)
REC(statvfs) REC(passwd) REC(group) REC(flock)

#define OFF(rec, field) const int off_##rec##_##field = offsetof(__ab_##rec, field);
OFF(stat, st_dev) OFF(stat, st_ino) OFF(stat, st_nlink) OFF(stat, st_mode)
OFF(stat, st_bsdflags) OFF(stat, st_uid) OFF(stat, st_gid) OFF(stat, st_padding1)
OFF(stat, st_rdev) OFF(stat, st_atim) OFF(stat, st_mtim) OFF(stat, st_ctim)
OFF(stat, st_birthtim) OFF(stat, st_size) OFF(stat, st_blocks) OFF(stat, st_blksize)
OFF(stat, st_flags) OFF(stat, st_gen) OFF(stat, st_filerev) OFF(stat, st_spare)
OFF(dirent, d_fileno) OFF(dirent, d_off) OFF(dirent, d_reclen) OFF(dirent, d_type)
OFF(dirent, d_pad0) OFF(dirent, d_namlen) OFF(dirent, d_pad1) OFF(dirent, d_name)
OFF(statvfs, f_bavail) OFF(statvfs, f_bfree) OFF(statvfs, f_blocks) OFF(statvfs, f_favail)
OFF(statvfs, f_ffree) OFF(statvfs, f_files) OFF(statvfs, f_bsize) OFF(statvfs, f_flag)
OFF(statvfs, f_frsize) OFF(statvfs, f_fsid) OFF(statvfs, f_namemax)
OFF(sockaddr, sa_len) OFF(sockaddr, sa_family) OFF(sockaddr, sa_data)
OFF(sockaddr_in, sin_len) OFF(sockaddr_in, sin_family)
OFF(sockaddr_un, sun_len) OFF(sockaddr_un, sun_family) OFF(sockaddr_un, sun_path)
OFF(sockaddr_storage, ss_len) OFF(sockaddr_storage, ss_family)
OFF(sockaddr_storage, __ss_align) OFF(sockaddr_storage, __ss_pad2)
OFF(msghdr, msg_name) OFF(msghdr, msg_namelen) OFF(msghdr, msg_iov) OFF(msghdr, msg_iovlen)
OFF(msghdr, msg_control) OFF(msghdr, msg_controllen) OFF(msghdr, msg_flags)
OFF(mmsghdr, msg_hdr) OFF(mmsghdr, msg_len)
OFF(cmsghdr, cmsg_len) OFF(cmsghdr, cmsg_level) OFF(cmsghdr, cmsg_type)
OFF(addrinfo, ai_addrlen) OFF(addrinfo, ai_canonname) OFF(addrinfo, ai_addr) OFF(addrinfo, ai_next)
OFF(sigaction, sa_handler) OFF(sigaction, sa_mask) OFF(sigaction, sa_flags) OFF(sigaction, sa_restorer)
OFF(siginfo_t, si_signo) OFF(siginfo_t, si_errno) OFF(siginfo_t, si_code) OFF(siginfo_t, __si_fields)
OFF(sockaddr_in6, sin6_addr) OFF(sockaddr_in6, sin6_scope_id)
OFF(tm, tm_gmtoff) OFF(tm, tm_zone)
OFF(rusage, __reserved)
OFF(termios, c_cc) OFF(termios, c_ispeed) OFF(termios, c_ospeed)
"#;

fn clang_available() -> bool {
    Command::new("clang")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn required() -> bool {
    std::env::var("RL_ABI_REQUIRED").is_ok_and(|value| value == "1")
}

fn clang_measurement() -> Option<BTreeMap<String, i64>> {
    if !clang_available() {
        if required() {
            panic!("clang is required (RL_ABI_REQUIRED=1)");
        }
        eprintln!("SKIP: clang not found");
        return None;
    }
    let directory = std::env::temp_dir().join(format!(
        "raven-libc-abi-clang-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos())
    ));
    std::fs::create_dir_all(&directory).expect("temp dir");
    let source = directory.join("layout.c");
    std::fs::write(&source, C_FIXTURE).expect("write probe");
    let resource = Command::new("clang")
        .arg("-print-resource-dir")
        .output()
        .expect("clang -print-resource-dir");
    let resource = String::from_utf8_lossy(&resource.stdout).trim().to_string();
    let output = Command::new("clang")
        .args([
            "--target=x86_64-unknown-linux-gnu",
            "-nostdinc",
            "-isystem",
            &format!("{resource}/include"),
            "-S",
            "-o",
            "-",
        ])
        .arg(&source)
        .output()
        .expect("clang");
    let _ = std::fs::remove_dir_all(&directory);
    assert!(
        output.status.success(),
        "clang failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    let mut values = BTreeMap::new();
    let mut wanted: Option<String> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(label) = trimmed.strip_suffix(':')
            && (label.starts_with("sz_") || label.starts_with("al_") || label.starts_with("off_"))
        {
            wanted = Some(label.to_string());
            continue;
        }
        if let Some(label) = &wanted {
            let mut fields = trimmed.split_whitespace();
            if fields
                .next()
                .is_some_and(|directive| directive.starts_with('.'))
                && let Some(token) = fields.next()
                && let Ok(value) = token.parse::<i64>()
            {
                values.insert(label.clone(), value);
                wanted = None;
            }
        }
    }
    Some(values)
}

#[test]
fn record_layouts_match_clang_directly() {
    let Some(measured) = clang_measurement() else {
        return;
    };
    for record in raven_libc_abi::layout::STRUCTS {
        let size = measured
            .get(&format!("sz_{}", record.name))
            .copied()
            .unwrap_or_else(|| panic!("clang did not measure {}", record.name));
        let align = measured
            .get(&format!("al_{}", record.name))
            .copied()
            .unwrap_or_else(|| panic!("clang did not measure align {}", record.name));
        assert_eq!(
            size as usize, record.size,
            "size of {} differs from clang",
            record.name
        );
        assert_eq!(
            align as usize, record.align,
            "align of {} differs from clang",
            record.name
        );
        for field in record.fields {
            let label = format!("off_{}_{}", record.name, field.name);
            if let Some(offset) = measured.get(&label) {
                assert_eq!(
                    *offset as usize, field.offset,
                    "offset of {}.{} differs from clang",
                    record.name, field.name
                );
            }
        }
    }
}
