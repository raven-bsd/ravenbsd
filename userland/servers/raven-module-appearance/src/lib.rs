// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Raven Setup Appearance class module backed by semantic `raven-theme` files.

pub mod manifest;
pub mod module;

pub use manifest::manifest;
pub use module::AppearanceModule;
