// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Frontend-neutral model and protocol for Raven setup and system configuration.
//!
//! This crate is the new architectural core for `raven` setup: classes, pages, views, actions,
//! sessions, transactions and module contracts. It deliberately contains no terminal or desktop
//! UI, no module implementations and no direct configuration-file writer.
//!
//! The normative design is `architecture/raven-setup/` in `ravenbsd-prjmgmt`. Frontends (`raven <mode>`, `raven agent`,
//! the TUI and the future `raven-center` desktop application) and executable module packages are
//! clients/providers of this model. Nothing in this crate may depend on the old `raven-cli`,
//! `raven-tui`, `raven-config` or `userland/bin/raven` command dispatch.

#![forbid(unsafe_code)]

pub mod model;
pub mod protocol;
pub mod session;
