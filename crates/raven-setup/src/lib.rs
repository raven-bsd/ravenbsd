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
//!
//! Every protocol message is a UTF-8 JSON envelope carrying the protocol family name, selected
//! version, correlation id and either a request, a success result or a typed error. Unknown
//! optional fields are ignored for minor-version compatibility; messages with an incompatible
//! protocol or version are rejected with [`ErrorCode::Proto`] before their body fields are
//! interpreted.
//!
//! The protocol is organised by domain under [`wire`], [`catalog`], [`session`],
//! [`transaction`], [`operation`] and [`events`]. Method parameters and results live beside their
//! domain types; no flat `model`/`messages` layer buckets are used.

#![forbid(unsafe_code)]

pub mod auth;
pub mod catalog;
pub mod cli;
pub mod control;
pub mod events;
pub mod journal;
pub mod modules;
pub mod operation;
pub mod registry;
pub mod sdk;
pub mod session;
pub mod transaction;
pub mod wire;

pub use catalog::*;
pub use control::{ControlConfig, ControlPlane};
pub use events::*;
pub use operation::*;
pub use session::*;
pub use transaction::*;
pub use wire::*;

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;
