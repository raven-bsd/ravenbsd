// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! DTrace userland consumer and USDT helpers.
//!
//! This crate is the userspace half of the S57 kernel provider: it owns the `DTRACE_*` syscall
//! numbers and wire records, a consumer wrapper that drives a [`consumer::TraceKernel`] backend,
//! record formatting for the `dtrace` utility and the USDT nop-site marker/note parser. The
//! kernel provider is not edited here; the marker path that would fire a user probe needs a
//! follow-up kernel enabler.

#![cfg_attr(target_os = "none", no_std)]

extern crate alloc;

pub mod abi;
pub mod args;
pub mod capture_args;
pub mod capture_live;
pub mod capture_report;
#[cfg(any(target_os = "none", target_os = "ravenbsd"))]
pub mod capture_sys;
pub mod consumer;
pub mod usdt;

#[cfg(target_os = "none")]
pub mod sys;

pub use abi::{
    CpuStats, PATH_BYTES, PATH_FAULT, PATH_TRUNCATED, PROBE_LIST, PathSource, ProbeInfo, Record,
    SYSCALL_ENTRY_ID, SYSCALL_RETURN_ID, TARGET, Target, path_source, syscall_name,
};
pub use args::{ArgError, Options, parse_args};
pub use consumer::{Consumer, TraceKernel, TraceTally, format_record, format_strace};
pub use usdt::{
    NoteError, USDT_PROBES, UsdtNote, UsdtProbe, parse_note, site_address, site_opcode,
};

pub use raven_abi::errno::Errno;
