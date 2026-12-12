// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Native V1 capture selector and operations, shared without changing the legacy ABI.

/// Native raw selector; separate from the legacy `0x90..=0x96` records.
pub const CAPTURE: usize = 0x97;
/// Reserve a capture.
pub const BEGIN: usize = 0;
/// Drain V1 records.
pub const READ: usize = 1;
/// Read versioned capture information.
pub const INFO: usize = 2;
/// Close producer admission and quiesce.
pub const SEAL: usize = 3;
/// Release a reservation.
pub const END: usize = 4;
/// Adopt a caller-owned server request on the actual worker.
pub const BIND: usize = 5;
/// Drop that worker's exact binding.
pub const UNBIND: usize = 6;
/// Annotate a bound block service device operation.
pub const BLOCK_MARK: usize = 7;
