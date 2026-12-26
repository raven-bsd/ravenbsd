// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Thin generic terminal frontend over `raven-setup` sessions, views and capabilities.

#![forbid(unsafe_code)]

pub mod app;
pub mod cli;
pub mod demo;
pub mod dispatch;
pub mod nav;
pub mod render;
pub mod runtime;
pub mod theme;
pub mod view;

#[cfg(test)]
mod test_support;
