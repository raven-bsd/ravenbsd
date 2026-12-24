// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Manifest discovery, module lifecycle, ownership checks and registry events.

pub mod module;
pub mod table;

pub use module::{ModuleApplied, ModuleFactory, ModulePlan, SetupModule};
pub use table::{DiscoveryIssue, Registry};
