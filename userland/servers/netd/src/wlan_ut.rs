// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::wlan::WlanControl;

#[test]
fn hung_provider_keeps_one_request_pending_without_blocking_the_consumer() {
    let mut control = WlanControl::<_, u32>::new();
    assert!(control.submit("attach"));
    assert_eq!(control.take_request(), Some("attach"));
    // The worker has taken the request but is still waiting for the provider.
    assert_eq!(control.take_result(), None);
    assert!(!control.submit("another attach"));
    assert_eq!(control.take_request(), None);
    control.finish(42);
    assert_eq!(control.take_result(), Some((true, 42)));
    assert!(control.submit("carrier"));
}

#[test]
fn provider_exit_invalidates_both_queued_and_in_flight_work() {
    let mut control = WlanControl::<_, u32>::new();
    assert!(control.submit("queued"));
    control.invalidate();
    assert_eq!(control.take_request(), None);
    assert!(control.submit("old"));
    assert_eq!(control.take_request(), Some("old"));
    control.invalidate();
    assert!(!control.submit("new"));
    control.finish(10);
    assert_eq!(control.take_result(), Some((false, 10)));
    assert!(control.submit("new"));
    assert_eq!(control.take_request(), Some("new"));
    control.finish(20);
    control.invalidate();
    assert_eq!(control.take_result(), Some((false, 20)));
}
