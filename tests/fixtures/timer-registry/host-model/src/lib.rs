// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! Host model harness for S938. It includes the production timer registry source unchanged so
//! `cargo nextest run` drives the same code the shell links, with a recording backend.

#![allow(dead_code)] // the included module is exercised only by its unit tests here

extern crate alloc;

#[path = "../../../../../libc/ravenlibc/crates/raven-libc/src/time/timer_registry.rs"]
mod timer_registry;
