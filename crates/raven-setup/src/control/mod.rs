// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Control plane engine: registry facade, policy, sessions, plans, journal, transactions and operations.

pub mod clock;
pub mod confirmed;
pub mod operations;
pub mod plane;
pub mod recovery;
pub mod transaction;

#[cfg(test)]
pub(crate) mod test_appearance;
#[cfg(test)]
pub(crate) mod test_support;

pub use clock::{Clock, ManualClock, SystemClock, format_timestamp};
pub use plane::{ControlConfig, ControlPlane};
