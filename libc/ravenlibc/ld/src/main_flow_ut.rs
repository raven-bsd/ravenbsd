// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

// The start-stack reader is exercised here through raw pointers by design.
#![allow(unsafe_code)]

use super::*;

#[test]
fn main_bias_comes_from_the_pt_phdr_record() {
    let base = 0x0000_1000_0000_0000u64;
    let mut bytes = [0u8; 0x100];
    // One PT_PHDR at absolute base + 0x40 with link-time vaddr 0x40.
    bytes[0x40..0x44].copy_from_slice(&6u32.to_le_bytes());
    bytes[0x50..0x58].copy_from_slice(&0x40u64.to_le_bytes());
    let mem = raven_libc_elf::SliceMem::new(base, &bytes);
    assert_eq!(main_bias(&mem, base + 0x40, 1), Some(base));

    // No PT_PHDR: the layout is not derivable.
    bytes[0x40..0x44].copy_from_slice(&1u32.to_le_bytes());
    let mem = raven_libc_elf::SliceMem::new(base, &bytes);
    assert_eq!(main_bias(&mem, base + 0x40, 1), None);
}

#[test]
fn split_paths_keeps_the_order() {
    let mut out = [Name::empty(); 8];
    let count = split_paths(b"/lib:/usr/lib::/x", &mut out);
    assert_eq!(count, 4);
    assert_eq!(out[0].as_bytes(), b"/lib");
    assert_eq!(out[1].as_bytes(), b"/usr/lib");
    assert_eq!(out[2].as_bytes(), b"");
    assert_eq!(out[3].as_bytes(), b"/x");
}

#[test]
fn split_paths_respects_the_array_bound() {
    let mut out = [Name::empty(); 1];
    assert_eq!(split_paths(b"a:b:c", &mut out), 1);
}

#[test]
fn env_value_finds_the_named_entry() {
    let path = b"PATH=/usr/bin\0";
    let library = b"LD_LIBRARY_PATH=/bin:/opt/k600/jq/usr/lib\0";
    let empty = b"\0";
    let env = [
        path.as_ptr(),
        library.as_ptr(),
        empty.as_ptr(),
        core::ptr::null(),
    ];
    // SAFETY: the array and every string stay alive for the call.
    let value = unsafe { env_value(env.as_ptr(), b"LD_LIBRARY_PATH") };
    assert_eq!(value, Some(&b"/bin:/opt/k600/jq/usr/lib"[..]));
}

#[test]
fn env_value_requires_the_exact_name_and_equals() {
    let similar = b"LD_LIBRARY_PATH_EXTRA=/bin\0";
    let without_equals = b"LD_LIBRARY_PATH\0";
    let env = [similar.as_ptr(), without_equals.as_ptr(), core::ptr::null()];
    // SAFETY: the array and every string stay alive for the call.
    let missing = unsafe { env_value(env.as_ptr(), b"LD_LIBRARY_PATH") };
    assert_eq!(missing, None);
    // SAFETY: a null pointer array is rejected before it is read.
    let null = unsafe { env_value(core::ptr::null(), b"LD_LIBRARY_PATH") };
    assert_eq!(null, None);
}

#[test]
fn env_value_returns_an_empty_value() {
    let empty = b"LD_LIBRARY_PATH=\0";
    let env = [empty.as_ptr(), core::ptr::null()];
    // SAFETY: the array and the string stay alive for the call.
    let value = unsafe { env_value(env.as_ptr(), b"LD_LIBRARY_PATH") };
    assert_eq!(value, Some(&b""[..]));
}

#[test]
fn the_main_id_is_zero() {
    assert_eq!(main_id(), ObjId(0));
}

#[test]
fn a_supplied_bootstrap_libc_is_authoritative() {
    assert!(bootstrap_libc(0, |_| panic!("no bootstrap")));
    assert!(bootstrap_libc(4096, |offset| offset == 4096));
    assert!(!bootstrap_libc(4096, |_| false));
}

#[test]
fn ld_debug_words_parse_and_are_ignored_when_untrusted() {
    let words = parse_ld_debug(
        b"files,reloc,bind,symbols,versions,tls,init,libs,statistics,all",
        true,
    );
    for bit in [
        raven_libc_elf::debug::DebugWords::FILES,
        raven_libc_elf::debug::DebugWords::RELOC,
        raven_libc_elf::debug::DebugWords::BIND,
        raven_libc_elf::debug::DebugWords::SYMBOLS,
        raven_libc_elf::debug::DebugWords::VERSIONS,
        raven_libc_elf::debug::DebugWords::TLS,
        raven_libc_elf::debug::DebugWords::INIT,
        raven_libc_elf::debug::DebugWords::LIBS,
        raven_libc_elf::debug::DebugWords::STATISTICS,
        raven_libc_elf::debug::DebugWords::ALL,
    ] {
        assert!(words.contains(bit));
    }
    assert!(parse_ld_debug(b"files", false).is_empty());
}

#[test]
fn direct_exec_parses_the_supported_flags() {
    let args: [&[u8]; 7] = [
        b"--list",
        b"--library-path",
        b"/lib:/usr/lib",
        b"--preload",
        b"libx.so",
        b"--",
        b"/usr/bin/prog",
    ];
    let parsed = parse_direct_exec(&args, true).expect("parse");
    assert!(parsed.list);
    assert_eq!(parsed.library_path, Some(b"/lib:/usr/lib".as_slice()));
    assert_eq!(parsed.preload, Some(b"libx.so".as_slice()));
    assert_eq!(parsed.program, Some(b"/usr/bin/prog".as_slice()));
    assert_eq!(parsed.program_index, 6);
}

#[test]
fn direct_exec_is_refused_when_untrusted() {
    let args: [&[u8]; 1] = [b"/usr/bin/prog"];
    assert_eq!(parse_direct_exec(&args, false), Err(LoadError::Tainted));
}

#[test]
fn direct_exec_rejects_a_missing_program_or_option_value() {
    assert_eq!(parse_direct_exec(&[], true), Err(LoadError::BadDirectArgs));
    let args: [&[u8]; 1] = [b"--library-path"];
    assert_eq!(
        parse_direct_exec(&args, true),
        Err(LoadError::BadDirectArgs)
    );
}

#[test]
fn the_ldd_trace_line_is_golden() {
    let mut out = [0u8; 128];
    let len = write_trace_line(
        b"libdeep.so",
        b"/tmp/libdeep.so",
        0x7f00_0000_1000,
        &mut out,
    )
    .expect("line");
    assert_eq!(
        out.get(..len).expect("bytes"),
        b"\tlibdeep.so => /tmp/libdeep.so (0x7f0000001000)\n"
    );
    let len = write_trace_not_found(b"libmissing.so", &mut out).expect("line");
    assert_eq!(
        out.get(..len).expect("bytes"),
        b"\tlibmissing.so => not found\n"
    );
}

#[test]
fn the_seventeen_step_markers_appear_in_order() {
    const SOURCE: &str = include_str!("main_flow.rs");
    let mut previous = 0usize;
    for step in 1..=17 {
        let marker = format!("// STEP {step}");
        let Some(position) = SOURCE.find(&marker) else {
            panic!("missing {marker}");
        };
        assert!(position > previous, "{marker} is out of order");
        previous = position;
    }
}

#[test]
fn modules_reachable_before_selfreloc_have_no_pointer_statics() {
    for (name, source) in [
        ("main_flow.rs", include_str!("main_flow.rs")),
        ("loadobj.rs", include_str!("loadobj.rs")),
        ("mapper.rs", include_str!("mapper.rs")),
        ("relocate.rs", include_str!("relocate.rs")),
        ("initfini.rs", include_str!("initfini.rs")),
        ("dlfcn.rs", include_str!("dlfcn.rs")),
        ("rdebug.rs", include_str!("rdebug.rs")),
        ("unload.rs", include_str!("unload.rs")),
        ("lock.rs", include_str!("lock.rs")),
        ("tls.rs", include_str!("tls.rs")),
        ("arch/mod.rs", include_str!("arch/mod.rs")),
        ("errbuf.rs", include_str!("raw/errbuf.rs")),
        ("table.rs", include_str!("table.rs")),
        ("xalloc.rs", include_str!("xalloc.rs")),
    ] {
        assert!(
            !source
                .lines()
                .any(|line| line.trim_start().starts_with("static ")),
            "{name} declares a static before selfreloc returns"
        );
    }
}
