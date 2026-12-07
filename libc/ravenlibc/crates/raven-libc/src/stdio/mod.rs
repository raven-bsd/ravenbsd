// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `<stdio.h>` exports (`02-api-surface` I16 I25 P31 X20 X21 X23 X24 X26 L12 L16 Z15).
//!
//! The variadic entry symbols are C59 trampolines; the `v*` bodies are the FILE glue of C56 and
//! the engine of C43. `stdin`/`stdout`/`stderr` are pointers to the `.bss` objects of the C56
//! stdio state (R-19), not objects of this crate.

pub(crate) mod asprintf;
pub(crate) mod ext_support;
pub(crate) mod file;
pub(crate) mod fmtcheck;
pub(crate) mod getpass;
pub(crate) mod getpassphrase;
pub(crate) mod gets;
pub(crate) mod mkstemps;
pub(crate) mod open_wmemstream;
pub(crate) mod popen;
pub(crate) mod stderr;
pub(crate) mod stdin;
pub(crate) mod stdout;
#[path = "freadable.rs"]
pub(crate) mod stream_capability_and_buffer;
#[path = "fpurge.rs"]
pub(crate) mod stream_purge_and_readahead;
#[path = "freadptr.rs"]
pub(crate) mod stream_read_pointer;
#[path = "flushlbf.rs"]
pub(crate) mod stream_state_and_locking;
pub(crate) mod streams;
pub(crate) mod tmpfile;
pub(crate) mod tmpnam_r;
pub(crate) mod trampolines;
pub(crate) mod trampolines_scanf;
pub(crate) mod trampolines_wide;
pub(crate) mod trampolines_wide_scan;
pub(crate) mod va;
pub(crate) mod vdprintf;
pub(crate) mod vfprintf;
pub(crate) mod vfwprintf;
pub(crate) mod vprintf;
pub(crate) mod vsnprintf;
pub(crate) mod vsprintf;
pub(crate) mod vsscanf;
pub(crate) mod vswscanf;
pub(crate) mod vwprintf;
#[path = "fgetwc.rs"]
pub(crate) mod wide;
pub(crate) mod wide_ops;
