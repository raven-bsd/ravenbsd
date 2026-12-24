// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Preset Appearance > Themes reference module backed by `raven-theme`.

pub mod manifest;
pub mod module;

pub use manifest::manifest;
pub use module::{AppearanceModule, factory};
