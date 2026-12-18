// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::scan_content;

#[test]
fn nightly_flag_is_detected_as_a_token() {
    let script = include_str!("../tests/guard/zflag_token_boundaries.sh");
    let violations = scan_content("scripts/build.sh", script);
    let lines: Vec<_> = violations.iter().map(|violation| violation.line).collect();
    assert_eq!(lines, [4, 5, 6, 7]);
}
