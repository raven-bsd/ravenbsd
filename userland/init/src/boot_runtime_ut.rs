// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

#[test]
fn console_is_quiet_after_the_getty_prompt() {
    CONSOLE_QUIET.store(false, Ordering::Release);
    assert!(!console_quiet());
    CONSOLE_QUIET.store(true, Ordering::Release);
    assert!(console_quiet());
    CONSOLE_QUIET.store(false, Ordering::Release);
}
