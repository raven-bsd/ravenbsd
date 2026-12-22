// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

#[path = "../../../../kernel/src/syscall/log_policy.rs"]
mod policy;

#[test]
fn fresh_uart_snapshot_is_shared_by_both_authorized_readers() {
    // Login sessions do not inherit ADMIN on the root device. They read
    // through SYSTEM_LOG op 2, which has its own effective-uid check.
    let source = include_str!("../../../../kernel/src/syscall/klog.rs");
    let (device, rest) = source.split_once("fn read_authorized(").unwrap();
    let (shared, system) = rest.split_once("pub fn system_log(").unwrap();
    assert!(device.contains("read_authorized(frame)"));
    assert!(system.contains("2 => read_authorized("));
    assert_eq!(source.matches("snapshot_uart()").count(), 1);
    let (before, _) = shared
        .split_once("snapshot_uart()")
        .expect("shared snapshot");
    assert!(before.contains("if cursor == 0"));
    assert!(before.contains("UserSlice::new(frame.rsi"));
    assert!(!before.contains("RING.lock()"));
}
