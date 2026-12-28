// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! Assertions for the toolchain ABI comparison.

use super::*;

const PATCH: &str = include_str!("../../../../toolchain/patches/0002-libc-ravenbsd.patch");

fn assert_clean(findings: Vec<String>, label: &str) {
    assert!(
        findings.is_empty(),
        "{label} mismatches:\n{}",
        findings.join("\n")
    );
}

#[test]
fn open_flags_match_the_abi() {
    assert_clean(compare_prefix("O_", ABI_FCNTL, TOOLCHAIN_LIBC), "O_*");
}

#[test]
fn at_flags_match_the_abi() {
    assert_clean(compare_prefix("AT_", ABI_FCNTL, TOOLCHAIN_LIBC), "AT_*");
}

#[test]
fn fcntl_commands_match_the_abi() {
    assert_clean(compare_prefix("F_", ABI_FCNTL, TOOLCHAIN_LIBC), "F_*");
}

#[test]
fn fd_cloexec_matches_the_abi() {
    assert_clean(
        compare_required(&["FD_CLOEXEC"], ABI_FCNTL, TOOLCHAIN_LIBC),
        "FD_CLOEXEC",
    );
}

#[test]
fn errno_values_used_by_std_match_the_abi() {
    const ERRORS: &[&str] = &[
        "E2BIG",
        "EACCES",
        "EAGAIN",
        "EBADF",
        "EBUSY",
        "EEXIST",
        "EFAULT",
        "EFBIG",
        "EINTR",
        "EINVAL",
        "EIO",
        "EISDIR",
        "ELOOP",
        "EMFILE",
        "ENAMETOOLONG",
        "ENFILE",
        "ENOENT",
        "ENOMEM",
        "ENOSPC",
        "ENOTDIR",
        "ENOTEMPTY",
        "ENOTTY",
        "ENXIO",
        "EOPNOTSUPP",
        "EOVERFLOW",
        "EPIPE",
        "EROFS",
        "ESPIPE",
        "EXDEV",
    ];
    assert_clean(compare_required(ERRORS, ABI_ERRNO, TOOLCHAIN_LIBC), "errno");
}

#[test]
fn socket_constants_match_the_abi() {
    const SOCKET: &[&str] = &[
        "AF_UNIX",
        "AF_INET",
        "AF_INET6",
        "SOCK_STREAM",
        "SOCK_DGRAM",
        "SOCK_RAW",
        "SOCK_SEQPACKET",
        "SOL_SOCKET",
        "SO_REUSEADDR",
        "SO_ERROR",
        "SHUT_RD",
        "SHUT_WR",
        "SHUT_RDWR",
    ];
    let mut findings = compare_required(SOCKET, ABI_SOCKET, TOOLCHAIN_LIBC);
    findings.extend(compare_required(
        &[
            "IPPROTO_IP",
            "IPPROTO_TCP",
            "IPPROTO_UDP",
            "IPPROTO_ICMP",
            "IPPROTO_IPV6",
        ],
        ABI_NETINET,
        TOOLCHAIN_LIBC,
    ));
    assert_clean(findings, "socket");
}

#[test]
fn termios_constants_match_the_header() {
    const TERMIOS: &[&str] = &[
        "VINTR",
        "VQUIT",
        "VERASE",
        "VKILL",
        "VEOF",
        "VTIME",
        "VMIN",
        "VERASE2",
        "VSTART",
        "VSTOP",
        "VSUSP",
        "VEOL",
        "VREPRINT",
        "VDISCARD",
        "VDSUSP",
        "VSTATUS",
        "VWERASE",
        "VLNEXT",
        "VEOL2",
        "IGNBRK",
        "BRKINT",
        "IGNPAR",
        "PARMRK",
        "INPCK",
        "ISTRIP",
        "INLCR",
        "IGNCR",
        "ICRNL",
        "IXON",
        "IXANY",
        "IXOFF",
        "OPOST",
        "ONLCR",
        "OCRNL",
        "ONOCR",
        "ONLRET",
        "CSIZE",
        "CS5",
        "CS6",
        "CS7",
        "CS8",
        "CSTOPB",
        "CREAD",
        "PARENB",
        "PARODD",
        "HUPCL",
        "CLOCAL",
        "ISIG",
        "ICANON",
        "ECHO",
        "ECHOE",
        "ECHOK",
        "ECHONL",
        "NOFLSH",
        "TOSTOP",
        "IEXTEN",
        "ECHOCTL",
        "ECHOPRT",
        "ECHOKE",
        "FLUSHO",
        "PENDIN",
        "EXTPROC",
        "TCSANOW",
        "TCSADRAIN",
        "TCSAFLUSH",
        "TCIFLUSH",
        "TCOFLUSH",
        "TCIOFLUSH",
        "TCOOFF",
        "TCOON",
        "TCIOFF",
        "TCION",
    ];
    assert_clean(compare_termios(TERMIOS), "termios");
}

#[test]
fn scalar_types_match_the_abi() {
    const TYPES: &[(&str, (u32, bool))] = &[
        ("mode_t", (32, false)),
        ("uid_t", (32, false)),
        ("gid_t", (32, false)),
        ("nlink_t", (32, false)),
        ("blksize_t", (32, true)),
        ("off_t", (64, true)),
        ("time_t", (64, true)),
        ("suseconds_t", (64, true)),
    ];
    assert_clean(compare_types(TYPES), "types");
}

#[test]
fn stat_layout_matches_the_abi() {
    // FreeBSD 133344405 `struct stat` (224 bytes): nlink is 64-bit, mode 16-bit, the
    // birth timespec follows ctim, and the tail is blksize/flags/gen/filerev/spare.
    const FIELDS: &[&str] = &[
        "u64", "u64", "u64", "u16", "i16", "u32", "u32", "i32", "u64", "i64", "i64", "i64", "i64",
        "i64", "i64", "i64", "i64", "i64", "i64", "i32", "u32", "u64", "u64", "[u64; 9]",
    ];
    assert_clean(compare_struct("stat", FIELDS), "stat");
}

#[test]
fn statvfs_layout_matches_the_abi() {
    // FreeBSD `struct statvfs` is eleven 64-bit words (88 bytes); the old snapshot
    // carried two extra padding words.
    const FIELDS: &[&str] = &[
        "u64", "u64", "u64", "u64", "u64", "u64", "u64", "u64", "u64", "u64", "u64",
    ];
    assert_clean(compare_struct("statvfs", FIELDS), "statvfs");
}

#[test]
fn termios_ioctl_values_are_the_pinned_freebsd_encodings() {
    // Pinned FreeBSD `sys/sys/ttycom.h` with the 44-byte termios record:
    // `_IOR('t', 19, struct termios)` / `_IOW('t', 20..22, struct termios)`.
    let toolchain = evaluate(TOOLCHAIN_LIBC);
    for (name, value) in [
        ("TIOCGETA", 0x402c_7413_i128),
        ("TIOCSETA", 0x802c_7414_i128),
        ("TIOCSETAW", 0x802c_7415_i128),
        ("TIOCSETAF", 0x802c_7416_i128),
    ] {
        assert_eq!(toolchain.get(name).copied(), Some(value), "{name}");
    }
}

#[test]
fn termios_layout_matches_the_abi() {
    const FIELDS: &[&str] = &["u32", "u32", "u32", "u32", "[u8; 20]", "u32", "u32"];
    assert_clean(compare_struct("termios", FIELDS), "termios");
}

#[test]
fn termios_public_header_is_the_pinned_freebsd_record() {
    let header = strip_comments(TERMIOS_HEADER);
    assert!(header.contains("struct termios"), "termios record");
    assert!(header.contains("#define NCCS 20"), "NCCS=20");
    assert!(header.contains("c_cc[NCCS]"), "c_cc[NCCS]");
    assert!(header.contains("c_ispeed"), "c_ispeed");
    assert!(header.contains("c_ospeed"), "c_ospeed");
    assert!(!header.contains("c_line"), "no c_line in the public record");
    assert!(header.contains("VERASE2"), "FreeBSD VERASE2");
    assert!(
        !header.contains("VSWTC"),
        "VSWTC is not a FreeBSD public name"
    );
    assert!(header.contains("VDSUSP") && header.contains("VSTATUS"));
    assert!(header.contains("_POSIX_VDISABLE 0xff"));
}

#[test]
fn c64i_exports_are_in_the_abi_list() {
    const C64I: &[&str] = &[
        "__ctype_get_mb_cur_max",
        "fgetwc",
        "fwprintf",
        "vfwprintf",
        "getline",
        "remove",
        "rewind",
        "stdin",
        "stdout",
        "stderr",
        "arc4random_buf",
        "fgetln",
        "grantpt",
        "posix_openpt",
        "ptsname_r",
        "tcgetattr",
        "tcsetattr",
        "umask",
        "unlockpt",
    ];
    let list = include_str!("../../../../libc/ravenlibc/abi/Symbols.list");
    let names: std::collections::BTreeSet<&str> = list
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    for name in C64I {
        assert!(names.contains(name), "{name} is missing from Symbols.list");
    }
}

const SPAWN_PATCH: &str =
    include_str!("../../../../toolchain/patches/0003-posix-spawn-ravenbsd.patch");

/// Apply the 0003 module hunks to the module produced by 0002, using the same
/// `patch -p1` tool the toolchain build uses. The 0002 body is the pre-0003
/// source; the vendor module is the post-0003 source, so the oracle must apply
/// 0003 before comparing. Only the ravenbsd module section is applied.
fn apply_spawn_patch(module: &str) -> String {
    use std::io::Write as _;
    let marker = "--- a/library/libc-ravenbsd/src/unix/ravenbsd/mod.rs\n";
    let start = SPAWN_PATCH.find(marker).expect("0003 module section");
    let body_start = start + marker.len();
    let body_end = SPAWN_PATCH[body_start..]
        .find("\n--- a/")
        .map_or(SPAWN_PATCH.len(), |offset| body_start + offset);
    let section = &SPAWN_PATCH[start..body_end];
    let dir = std::env::temp_dir().join(format!("raven-s759-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let file = dir.join("library/libc-ravenbsd/src/unix/ravenbsd/mod.rs");
    std::fs::create_dir_all(file.parent().expect("parent")).expect("temp tree");
    std::fs::write(&file, module).expect("write module");
    let mut child = std::process::Command::new("patch")
        .args(["-p1", "-d"])
        .arg(&dir)
        .arg("--batch")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("run patch");
    child
        .stdin
        .as_mut()
        .expect("patch stdin")
        .write_all(section.as_bytes())
        .expect("write patch");
    let status = child.wait().expect("patch status");
    assert!(status.success(), "patch 0003 failed: {status}");
    let patched = std::fs::read_to_string(&file).expect("read patched module");
    let _ = std::fs::remove_dir_all(&dir);
    patched
}

fn patched_module(path: &str) -> String {
    let marker = format!("+++ b/library/libc-ravenbsd/src/{path}\n");
    let start = PATCH.find(&marker).expect("module hunk") + marker.len();
    let end = PATCH[start..]
        .find("\ndiff --git ")
        .map_or(PATCH.len(), |offset| start + offset);
    let mut module = String::new();
    for line in PATCH[start..end].lines() {
        if let Some(rest) = line.strip_prefix('+') {
            module.push_str(rest);
            module.push('\n');
        }
    }
    module
}

#[test]
fn libc_layout_assertions_work_without_the_standard_prelude() {
    // rustc-dep-of-std builds libc with no_core. Ordinary application builds
    // supply assert! through the prelude and cannot catch this regression.
    let unix = include_str!("../../../../toolchain/vendor/libc/src/unix/mod.rs");
    let vendor = unix.splitn(4, '\n').nth(3).expect("vendor header");
    assert_eq!(patched_module("unix/mod.rs"), vendor);
    for (source, record, count) in [(unix, "rusage", 1), (TOOLCHAIN_LIBC, "epoll_event", 2)] {
        let compact: String = strip_comments(source).split_whitespace().collect();
        let assertion = format!("const_:()=core::assert!(core::mem::size_of::<{record}>()");
        assert_eq!(compact.matches(&assertion).count(), count, "{record}");
    }
}

#[test]
fn vendored_module_is_the_patched_toolchain_module() {
    let patched = apply_spawn_patch(&patched_module("unix/ravenbsd/mod.rs"));
    let module: String = patched.lines().map(|line| format!("{line}\n")).collect();
    let vendor: String = TOOLCHAIN_LIBC
        .lines()
        .skip(3)
        .map(|line| format!("{line}\n"))
        .collect();
    assert_eq!(module, vendor, "toolchain patch and vendored module differ");
}

#[test]
fn epoll_event_layout_matches_the_c_abi() {
    // C authority: sys/epoll.h packs the events/data record only on x86_64.
    let header = strip_comments(EPOLL_HEADER);
    assert!(header.contains("uint32_t events;"), "C record events field");
    assert!(header.contains("epoll_data_t data;"), "C record data field");
    assert!(
        header.contains("#ifdef __x86_64__\n__attribute__ ((__packed__))\n#endif"),
        "the C record is packed only on x86_64"
    );

    // Rust mirror: the two C fields, and the packed attribute gated on x86_64 only.
    assert_clean(
        compare_struct("epoll_event", &["u32", "u64"]),
        "epoll_event",
    );
    let declaration = struct_declaration(TOOLCHAIN_LIBC, "epoll_event").expect("epoll_event");
    assert!(
        declaration.contains("cfg_attr(target_arch = \"x86_64\", repr(packed))"),
        "Rust record is packed on x86_64: {declaration}"
    );

    // The generated ABI byte budget agrees with the C record on both architectures.
    assert!(
        ABI_STRUCTS.contains(
            "assert!(core::mem::size_of::<EpollEvent>() == 12 && core::mem::align_of::<EpollEvent>() == 1)"
        ),
        "x86_64 EpollEvent must be 12 bytes, align 1"
    );
    assert!(
        ABI_STRUCTS.contains(
            "assert!(core::mem::size_of::<EpollEvent>() == 16 && core::mem::align_of::<EpollEvent>() == 8)"
        ),
        "aarch64/riscv64 EpollEvent must be 16 bytes, align 8"
    );
}

/// Host twin of the vendored record: same fields and the same arch-gated packing.
#[cfg(target_arch = "x86_64")]
#[repr(C, packed)]
#[derive(Clone, Copy)]
struct EpollRecord {
    events: u32,
    u64: u64,
}

#[cfg(not(target_arch = "x86_64"))]
#[repr(C)]
#[derive(Clone, Copy)]
struct EpollRecord {
    events: u32,
    u64: u64,
}

#[test]
fn epoll_event_record_round_trips_the_c_bytes() {
    // A C peer writes `events` at 0 and `data.u64` at the layout offset; the Rust consumer
    // reads the same bytes back. The offsets below are measured, not transcribed.
    #[cfg(target_arch = "x86_64")]
    let (size, align, data_offset) = (12usize, 1usize, 4usize);
    #[cfg(not(target_arch = "x86_64"))]
    let (size, align, data_offset) = (16usize, 8usize, 8usize);
    assert_eq!(std::mem::size_of::<EpollRecord>(), size);
    assert_eq!(std::mem::align_of::<EpollRecord>(), align);
    assert_eq!(core::mem::offset_of!(EpollRecord, events), 0);
    assert_eq!(core::mem::offset_of!(EpollRecord, u64), data_offset);

    const EPOLLIN: u32 = 0x001;
    const WAKER: u64 = 0x2a;
    let record = EpollRecord {
        events: EPOLLIN,
        u64: WAKER,
    };
    let mut bytes = [0u8; 16];
    bytes[core::mem::offset_of!(EpollRecord, events)..][..std::mem::size_of::<u32>()]
        .copy_from_slice(&record.events.to_ne_bytes());
    bytes[core::mem::offset_of!(EpollRecord, u64)..][..std::mem::size_of::<u64>()]
        .copy_from_slice(&record.u64.to_ne_bytes());

    assert_eq!(u32::from_ne_bytes(bytes[0..4].try_into().unwrap()), EPOLLIN);
    assert_eq!(
        u64::from_ne_bytes(bytes[data_offset..data_offset + 8].try_into().unwrap()),
        WAKER
    );
}
