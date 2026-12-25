// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Rendering with ratatui-glamour widgets and rtop-style title furniture.

mod markdown;
mod paint;
mod title;

pub use paint::{draw, render_buffer};
pub use title::{render_help_keymap, render_title};
