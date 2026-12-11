// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the client wrappers.

use super::*;
use crate::testing::FakeKernel;
use alloc::vec;
use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_proto_fs::{Call, CallRequest, FSNODE_FLAG_OFD, FsNodeReply, Stat};

#[test]
fn open_records_path_and_flags() {
    let kernel = FakeKernel::new();
    let client = Client::with_kernel(kernel.clone());
    let handle = client.open("file:/tmp/a", 3).unwrap();
    assert_eq!(handle, Handle(1));
    assert_eq!(kernel.open_calls(), vec![("file:/tmp/a".to_string(), 3)]);
}

#[test]
fn open_flags_records_the_wire_encoding() {
    let kernel = FakeKernel::new();
    let client = Client::with_kernel(kernel.clone());
    let flags = raven_proto_fs::OpenFlags::from_linux(
        raven_proto_fs::O_RDWR
            | raven_proto_fs::O_CREAT
            | raven_proto_fs::O_EXCL
            | raven_proto_fs::O_TRUNC,
    )
    .unwrap();
    let handle = client.open_flags("file:/tmp/a", flags).unwrap();
    assert_eq!(handle, Handle(1));
    assert_eq!(
        kernel.open_calls(),
        vec![("file:/tmp/a".to_string(), u32::from(flags.to_wire()))]
    );
}

#[test]
fn read_returns_scripted_bytes() {
    let kernel = FakeKernel::new();
    kernel.set_read_data(b"hello");
    let client = Client::with_kernel(kernel);
    let mut buffer = [0u8; 3];
    assert_eq!(client.read(Handle(1), 0, &mut buffer).unwrap(), 3);
    assert_eq!(&buffer, b"hel");
}

#[test]
fn write_records_bytes() {
    let kernel = FakeKernel::new();
    let client = Client::with_kernel(kernel.clone());
    assert_eq!(client.write(Handle(1), 0, b"abc").unwrap(), 3);
    assert_eq!(kernel.written(), b"abc");
}

#[test]
fn close_records_the_handle() {
    let kernel = FakeKernel::new();
    let client = Client::with_kernel(kernel.clone());
    client.close(Handle(7)).unwrap();
    assert_eq!(kernel.closed(), vec![Handle(7)]);
}

#[test]
fn dup_returns_a_new_handle() {
    let kernel = FakeKernel::new();
    let client = Client::with_kernel(kernel);
    assert_eq!(client.dup(Handle(1), 0xff).unwrap(), Handle(1));
}

#[test]
fn fstat_decodes_the_record() {
    let kernel = FakeKernel::new();
    let stat = Stat {
        ino: 9,
        size: 10,
        blocks: 1,
        mtime: 1,
        ctime: 2,
        atime: 3,
        mode: 0o100644,
        nlink: 1,
        uid: 0,
        gid: 0,
    };
    let mut bytes = [0u8; 64];
    stat.encode(&mut bytes).unwrap();
    kernel.set_fstat(bytes);
    let client = Client::with_kernel(kernel);
    assert_eq!(client.fstat(Handle(1)).unwrap(), stat);
}

#[test]
fn call_returns_scripted_bytes() {
    let kernel = FakeKernel::new();
    kernel.set_call_response(b"reply");
    let client = Client::with_kernel(kernel);
    let mut response = [0u8; 8];
    assert_eq!(
        client.call(Handle(1), b"request", &mut response).unwrap(),
        5
    );
    assert_eq!(&response[..5], b"reply");
}

#[test]
fn fsnode_forwards_the_parent_target_and_request_bytes() {
    let kernel = FakeKernel::new();
    kernel.set_fsnode_response(b"node-reply");
    let client = Client::with_kernel(kernel.clone());
    let mut response = [0u8; 16];
    assert_eq!(
        client
            .fsnode(Handle(7), Handle(9), b"node-request", &mut response)
            .unwrap(),
        10
    );
    assert_eq!(&response[..10], b"node-reply");
    assert_eq!(
        kernel.fsnode_calls(),
        vec![(Handle(7), Handle(9), b"node-request".to_vec())]
    );
}

#[test]
fn open_bytes_passes_the_provider_target_and_exact_path() {
    let kernel = FakeKernel::new();
    let client = Client::with_kernel(kernel.clone());
    let path = b"/\xff";
    assert_eq!(
        client.open_bytes(Handle(9), path, 6, 0o644).unwrap(),
        Handle(402)
    );
    assert_eq!(
        kernel.open_bytes_calls(),
        vec![(Handle(9), path.to_vec(), 6, 0o644)]
    );
}

#[test]
fn open_node_records_the_exact_cookie_and_flags() {
    let kernel = FakeKernel::new();
    let client = Client::with_kernel(kernel.clone());
    assert_eq!(client.open_node(42, 1).unwrap(), Handle(342));
    assert_eq!(kernel.open_node_calls(), vec![(42, 1)]);
}

#[test]
fn fsnode_out_reads_the_installed_attachment_pair() {
    let kernel = FakeKernel::new();
    let reply = FsNodeReply {
        kind: 8,
        flags: FSNODE_FLAG_OFD,
        reference: 5,
        cookie: 0,
        length: 0,
    };
    let mut packet = [0u8; 64];
    let length = reply.encode(&mut packet).unwrap();
    packet[length..length + 4].copy_from_slice(&Handle(0x55).0.to_le_bytes());
    kernel.set_fsnode_response(&packet[..length + 8]);
    let client = Client::with_kernel(kernel);
    let mut response = [0u8; 64];
    let (written, attach) = client
        .fsnode_out(Handle(7), Handle(9), b"node", &mut response)
        .unwrap();
    assert_eq!(written, length);
    assert_eq!(attach, Some(Handle(0x55)));
}

#[test]
fn forward_call_carries_the_parent_and_request() {
    let kernel = FakeKernel::new();
    kernel.set_call_response(b"fchown-ok");
    let client = Client::with_kernel(kernel.clone());
    let mut response = [0u8; 16];
    assert_eq!(
        client
            .forward_call(Handle(7), Handle(9), b"fchown", &mut response)
            .unwrap(),
        9
    );
    assert_eq!(&response[..9], b"fchown-ok");
    assert_eq!(
        kernel.forward_calls(),
        vec![(Handle(7), Handle(9), b"fchown".to_vec())]
    );
}

#[test]
fn get_cwd_returns_the_scripted_path_and_reports_erange() {
    let kernel = FakeKernel::new();
    kernel.set_cwd_path(b"/tmp/fs");
    let client = Client::with_kernel(kernel);
    let mut buffer = [0u8; 16];
    assert_eq!(client.get_cwd(&mut buffer).unwrap(), 7);
    assert_eq!(&buffer[..7], b"/tmp/fs");
    assert_eq!(client.get_cwd(&mut [0u8; 4]), Err(Errno::ERANGE));
}

#[test]
fn open_at_passes_the_exact_bytes_and_flags() {
    let kernel = FakeKernel::new();
    let client = Client::with_kernel(kernel.clone());
    let path = b"file:/tmp/non-utf8-\xff";
    assert_eq!(
        client.open_at(Handle::NONE, 1, 0, path).unwrap(),
        Handle(200)
    );
    assert_eq!(
        kernel.open_at_calls(),
        vec![(Handle::NONE, 1, 0, path.to_vec())]
    );
}

#[test]
fn mount_control_and_bind_round_trip_the_exact_handles() {
    let kernel = FakeKernel::new();
    let client = Client::with_kernel(kernel.clone());
    let (mount, id) = client.mount_ctl_create(Handle(5)).unwrap();
    assert_eq!(mount, Handle(100));
    assert_eq!(id, 1);
    client
        .bind_ofd(Handle(7), mount, Handle(5), 4)
        .unwrap();
    client.mount_ctl_detach(mount).unwrap();
    assert_eq!(kernel.bind_calls(), vec![(Handle(7), mount, Handle(5), 4)]);
    assert_eq!(kernel.mount_detached(), vec![mount]);
}

#[test]
fn set_cwd_pins_the_exact_handle() {
    let kernel = FakeKernel::new();
    let client = Client::with_kernel(kernel.clone());
    client.set_cwd(Handle(23)).unwrap();
    assert_eq!(kernel.set_cwd_calls(), vec![Handle(23)]);
}

#[test]
fn call_typed_encodes_a_k60_request() {
    let kernel = FakeKernel::new();
    kernel.set_call_response(b"ok");
    let client = Client::with_kernel(kernel);
    let request = CallRequest::new(Call::Sync);
    let mut response = [0u8; 2];
    assert_eq!(
        client
            .call_typed(Handle(1), &request, &mut response)
            .unwrap(),
        2
    );
    assert_eq!(&response, b"ok");
}

#[test]
fn transfer_to_server_records_the_file_source_and_rights() {
    let kernel = FakeKernel::new();
    let client = Client::with_kernel(kernel.clone());
    let handle = client
        .transfer_to_server(Handle(1), Handle(2), 0x07)
        .unwrap();
    assert_eq!(handle, Handle(1));
    assert_eq!(kernel.transfers(), vec![(Handle(1), Handle(2), 0x07)]);
}
