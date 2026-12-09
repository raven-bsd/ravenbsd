// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S920 host count tests.
//!
//! The kernel binary has no host test target (`#![no_std] #![no_main]`), so these tests read the
//! exact production source and assert the shape the ticket measures: the native syscall path
//! resolves the current thread from the per-CPU published pointer, never through the CPU slot
//! lock, and never clones an owning `Arc` on a cheap native call. The guest qtest
//! `s920-cheap-syscalls` proves the runtime counters and the FP/SIMD context.

#![cfg(test)]

use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../..")
}

fn read(relative: &str) -> String {
    let path = root().join(relative);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The source text of one `fn`/`pub fn`, from its signature to the matching brace.
fn function_body<'a>(source: &'a str, signature: &str) -> &'a str {
    let start = source
        .find(signature)
        .unwrap_or_else(|| panic!("missing {signature}"));
    let mut depth = 0i32;
    let mut opened = false;
    for (offset, ch) in source[start..].char_indices() {
        match ch {
            '{' => {
                depth += 1;
                opened = true;
            }
            '}' => {
                depth -= 1;
                if opened && depth == 0 {
                    return &source[start..start + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("unbalanced {signature}");
}

#[test]
fn current_thread_uses_the_published_per_cpu_pointer() {
    let source = read("kernel/src/sched/mod.rs");
    let with_current = function_body(&source, "pub fn with_current_thread<R>(");
    assert!(
        with_current.contains("published_current_thread("),
        "the fast path must read the pointer the scheduler publishes on every switch"
    );
    assert!(
        !with_current.contains("lock_cpu("),
        "the fast path must not take the CPU slot lock"
    );
    let current = function_body(&source, "pub fn current_thread(");
    assert!(
        current.contains("with_current_thread("),
        "an owning reference must come from the per-CPU shortcut"
    );
    assert!(
        !current.contains("lock_cpu("),
        "an owning reference must not take the CPU slot lock"
    );
    let published = function_body(&source, "fn published_current_thread(");
    assert!(
        published.contains("current_thread") && published.contains(".load("),
        "the published pointer is the architecture block's current-thread field"
    );
    let exiting = function_body(&source, "pub fn current_process_exiting(");
    assert!(
        exiting.contains("with_current_thread("),
        "the return-boundary check must use the borrow-only shortcut"
    );
}

#[test]
fn syscall_boundary_borrows_without_an_owned_reference() {
    let source = read("kernel/src/sched/context.rs");
    let enter = function_body(&source, "pub extern \"C\" fn sched_syscall_enter(");
    assert!(
        enter.contains("with_current_thread("),
        "syscall entry must borrow the current thread without a slot lock"
    );
    assert!(
        !enter.contains("crate::sched::current_thread()"),
        "syscall entry must not resolve an owning Arc"
    );
    assert!(
        enter.contains("fpu::save("),
        "the FP/SIMD state must still be saved on entry"
    );
    let exit = function_body(&source, "pub extern \"C\" fn sched_syscall_exit(");
    assert!(
        exit.contains("with_current_thread("),
        "syscall exit must borrow the current thread without a slot lock"
    );
    assert!(
        !exit.contains("crate::sched::current_thread()"),
        "syscall exit must not resolve an owning Arc"
    );
    assert!(
        exit.contains("fpu::restore("),
        "the FP/SIMD state must still be restored on exit"
    );
}

#[test]
fn native_dispatch_reads_the_personality_without_an_owned_reference() {
    let source = read("kernel/src/syscall/mod.rs");
    let dispatch = function_body(&source, "fn dispatch(frame: &SyscallFrame)");
    assert!(
        dispatch.contains("s920_note_syscall()"),
        "dispatch must count the syscall for the S920 microbenchmark"
    );
    assert!(
        dispatch.contains("with_current_thread("),
        "dispatch accounting must not clone the process"
    );
    assert!(
        !dispatch.contains("process::current()"),
        "the cheap accounting path must not resolve and clone a process"
    );
    let inner = function_body(&source, "fn dispatch_inner(frame: &SyscallFrame)");
    assert!(
        inner.contains("with_current_thread("),
        "the personality bit must come from the borrow-only shortcut"
    );
    assert!(
        !inner.contains("&& caller.personality"),
        "the personality check must not resolve the process before reading the bit"
    );
    let entry = function_body(
        &source,
        "pub extern \"C\" fn syscall_dispatch(",
    );
    assert!(
        entry.contains("with_current_thread("),
        "the x86 native entry must read the personality bit from the shortcut"
    );
    assert!(
        !entry.contains("&& caller.personality"),
        "the x86 entry must not resolve the process before reading the personality bit"
    );
}

#[test]
fn the_fast_path_counters_expose_the_lock_and_arc_bound() {
    let source = read("kernel/src/sched/mod.rs");
    let report = function_body(&source, "pub(crate) fn s920_trace_report(");
    assert!(
        report.contains("slow_lookups="),
        "the trace must print the slot-lock lookup count"
    );
    assert!(
        report.contains("arcs="),
        "the trace must print the owning-clone count"
    );
    assert!(
        report.contains("bound="),
        "the trace must print a pass/fail bound the qtest can assert"
    );
    assert!(
        function_body(&source, "pub fn with_current_thread<R>(").contains("s920_note_fast()"),
        "the fast path must be counted"
    );
    assert!(
        function_body(&source, "fn lookup_current_thread_slow(").contains("s920_note_slow()"),
        "the lock fallback must be counted"
    );
}
