// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use super::{AuditLog, AuditRecord};

#[test]
fn audit_records_keep_attribution_and_append_order() {
    let mut log = AuditLog::new();
    let mut first = AuditRecord::new("bo", false, "invoke");
    first.class = Some("appearance".to_owned());
    first.capability = Some("themes.set".to_owned());
    first.outcome = "denied".to_owned();
    log.record(first);
    let mut second = AuditRecord::new("agent", true, "plan");
    second.transaction_id = Some("t-1".to_owned());
    second.details = Some(json!({"safe": true}));
    log.record(second);
    assert_eq!(log.records().len(), 2);
    assert_eq!(log.records()[0].principal, "bo");
    assert!(!log.records()[0].agent);
    assert_eq!(log.records()[1].principal, "agent");
    assert!(log.records()[1].agent);
    assert_eq!(log.records()[1].details, Some(json!({"safe": true})));
}
