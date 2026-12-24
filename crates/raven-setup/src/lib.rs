// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Frontend-neutral engine and protocol home for Raven setup and system configuration.
//!
//! This crate is the new architectural core for `raven` setup: classes, pages, views, actions,
//! sessions, transactions and module contracts. It deliberately contains no terminal or desktop
//! UI, no module implementations and no direct configuration-file writer. The wire contract lives
//! in the independent `raven-setup-protocol` crate and is re-exported here as [`protocol`] so
//! executable modules never link control-plane internals.
//!
//! The normative design is `architecture/raven-setup/` in `ravenbsd-prjmgmt`. Frontends (`raven <mode>`, `raven agent`,
//! the TUI and the future `raven-center` desktop application) and executable module packages are
//! clients/providers of this model. Nothing in this crate may depend on the old `raven-cli`,
//! `raven-tui`, `raven-config` or `userland/bin/raven` command dispatch.

#![forbid(unsafe_code)]

pub use raven_setup_protocol as protocol;

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;
