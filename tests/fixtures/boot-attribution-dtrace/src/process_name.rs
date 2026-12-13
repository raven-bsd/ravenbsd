// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Exact command basename matching for the process registry fixture.

pub(crate) fn matches(command: &[u8], wanted: &[u8]) -> bool {
    command.rsplit(|byte| *byte == b'/').next() == Some(wanted)
}
