// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Production-front-end selection and identity contract.
//!
//! The allocator core cannot observe the `raven-libc` feature set from its own crate, so the
//! selection seam is the production front end source itself: this test pins the exact cfg gate
//! and backend type the shipped `heap.rs` must contain. The QEMU case
//! `tests/qtest/cases/s882-malloc-select.toml` is the behavioural integration proof through the
//! public C ABI.

const PRODUCTION_HEAP: &str = include_str!("../../raven-libc/src/malloc/heap.rs");

/// One `static HEAP` declaration with the attributes that precede it.
fn heap_statics(source: &str) -> Vec<(&str, &str)> {
    source
        .match_indices("static HEAP")
        .filter_map(|(index, _)| {
            let attrs = source.get(index.saturating_sub(256)..index)?;
            let end = index + source.get(index..)?.find(';')? + 1;
            Some((attrs, source.get(index..end)?))
        })
        .collect()
}

/// The body of a method by its exact signature.
fn function_body<'a>(source: &'a str, signature: &str) -> &'a str {
    let start = source.find(signature).expect("signature present");
    let open = start
        + source
            .get(start..)
            .expect("signature tail")
            .find('{')
            .expect("body");
    let mut depth = 0usize;
    for (offset, byte) in source.get(open..).expect("body tail").bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return source.get(open..=open + offset).expect("balanced body");
                }
            }
            _ => {}
        }
    }
    panic!("unbalanced function body for {signature}");
}

#[test]
fn exported_malloc_reaches_selected_backend() {
    let statics = heap_statics(PRODUCTION_HEAP);

    // Base/default: `hardened-malloc` without the explicit `tiny` profile selects Hardened.
    assert!(
        statics.iter().any(|(attrs, item)| {
            attrs.contains("hardened-malloc")
                && attrs.contains("not(feature = \"tiny\")")
                && item.contains("Api<Hardened<")
        }),
        "the default hardened profile must instantiate one Hardened backend"
    );

    // The explicit `tiny` profile is the only path that selects Tiny.
    assert!(
        statics.iter().any(|(attrs, item)| {
            attrs.contains("feature = \"tiny\"")
                && !attrs.contains("not(feature = \"tiny\")")
                && item.contains("Api<Tiny<")
        }),
        "only the explicit tiny profile may select Tiny"
    );

    // A build with neither backend selected is a compile-time error, never a silent choice.
    assert!(
        PRODUCTION_HEAP.contains("compile_error!"),
        "an unselected allocator profile must fail the build"
    );
}

#[test]
fn allocator_identity_hooks_are_real() {
    let thread = function_body(PRODUCTION_HEAP, "fn thread_id(&self) -> usize");
    assert!(
        thread.contains("raven_libc_sys::sys::thread_self()"),
        "the thread hook must read the kernel THREAD_SELF id"
    );
    assert!(
        !thread.contains("return 1") && !thread.trim_end().ends_with("1 }"),
        "the thread hook must not return the old constant 1"
    );

    let process = function_body(PRODUCTION_HEAP, "fn process_id(&self) -> u32");
    assert!(
        process.contains("getpid"),
        "the process hook must read the real process id"
    );
    assert!(
        !process.contains("return 1") && !process.trim_end().ends_with("1 }"),
        "the process hook must not return the old constant 1"
    );
}
