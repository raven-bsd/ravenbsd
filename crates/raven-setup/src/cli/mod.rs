// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Generic non-interactive CLI frontend over the control plane.

pub mod run;

pub use run::{CliOutput, run};
