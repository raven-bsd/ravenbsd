// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::typed_payload;
use raven_abi::errno::Errno;
use raven_proto_net::{Call, Endpoint, Response, SocketRequest};

fn request(value: SocketRequest<'_>) -> ([u8; 128], usize) {
    let mut bytes = [0; 128];
    let len = value.encode(&mut bytes).unwrap();
    (bytes, len)
}

#[test]
fn counts_a_short_accepted_write_and_rejects_control_or_failed_replies() {
    let (write, size) = request(SocketRequest::Write {
        data: b"0123456789",
        to: None,
    });
    let mut reply = [0; 32];
    let len = (Response::Write { len: 4 }).encode(&mut reply).unwrap();
    assert_eq!(typed_payload(&write[..size], &reply[..len]), Some((0, 4)));
    let oversized = (Response::Write { len: 11 }).encode(&mut reply).unwrap();
    assert_eq!(typed_payload(&write[..size], &reply[..oversized]), None);
    let failed = Response::Err(Errno::EAGAIN).encode(&mut reply).unwrap();
    assert_eq!(typed_payload(&write[..size], &reply[..failed]), None);
    let (control, size) = request(SocketRequest::Call(Call::Poll));
    assert_eq!(typed_payload(&control[..size], &reply[..failed]), None);
}

#[test]
fn read_payload_excludes_endpoint_header_and_requires_every_reported_byte() {
    let (read, size) = request(SocketRequest::Read { len: 12 });
    for from in [
        None,
        Some(Endpoint {
            ip: [127, 0, 0, 1],
            port: 4321,
        }),
    ] {
        let mut reply = [0; 40];
        let len = (Response::Read { len: 9, from })
            .encode(&mut reply)
            .unwrap();
        assert_eq!(
            typed_payload(&read[..size], &reply[..len + 9]),
            Some((9, 0))
        );
        assert_eq!(typed_payload(&read[..size], &reply[..len + 8]), None);
    }
}
