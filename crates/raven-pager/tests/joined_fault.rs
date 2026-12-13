// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Exercise the actual kernel joined-fault result decision.

#[path = "../../../kernel/src/memory/pager_wait.rs"]
mod production;

use production::{JoinedResult, joined_result};

#[test]
fn joined_mapping_denial_is_not_a_provider_io_failure_or_retry() {
    for absent in [false, true] {
        assert_eq!(
            joined_result(true, false, absent),
            JoinedResult::MappingFailure,
            "successful provider completion was relabelled after mapping denial",
        );
    }
}

#[test]
fn successful_mapping_and_actual_provider_failures_keep_their_own_results() {
    assert_eq!(joined_result(true, true, false), JoinedResult::Resolved);
    assert_eq!(joined_result(false, false, true), JoinedResult::Retry);
    assert_eq!(
        joined_result(false, false, false),
        JoinedResult::ProviderFailure
    );
}
