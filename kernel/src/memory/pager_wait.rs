// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Keep joined provider completion separate from the mapping continuation.

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum JoinedResult {
    Resolved,
    MappingFailure,
    Retry,
    ProviderFailure,
}

pub(crate) fn joined_result(waited: bool, mapped: bool, absent: bool) -> JoinedResult {
    if mapped {
        JoinedResult::Resolved
    } else if waited {
        JoinedResult::MappingFailure
    } else if absent {
        JoinedResult::Retry
    } else {
        JoinedResult::ProviderFailure
    }
}
