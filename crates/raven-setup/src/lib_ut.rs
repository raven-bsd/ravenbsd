// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use crate::protocol::{Message, Method, PROTOCOL_NAME};

#[test]
fn protocol_contract_is_reexported_for_setup_core() {
    assert_eq!(PROTOCOL_NAME, "raven-setup");
    let message = Message::from_json(
        r#"{"protocol":"raven-setup","version":{"major":1,"minor":0},"id":"req-1","method":"catalog","params":{}}"#,
    )
    .expect("parse");
    let Message::Request(request) = message else {
        panic!("expected request");
    };
    assert_eq!(request.id, "req-1");
    assert_eq!(request.method, Method::Catalog);
    assert_eq!(
        Message::Request(request).to_json().expect("serialize"),
        r#"{"protocol":"raven-setup","version":{"major":1,"minor":0},"id":"req-1","method":"catalog","params":{}}"#
    );
}
