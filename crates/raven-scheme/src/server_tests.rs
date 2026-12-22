// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the server loop, dispatch and deferred replies.

use crate::testing::FakeKernel;
use crate::{CallReply, Ctx, Handler, HandlerError, HandlerResult, Opened, Packet, Server};
use alloc::string::ToString;
use alloc::vec;
use alloc::vec::Vec;
use core::time::Duration;
use raven_abi::errno::Errno;
use raven_abi::types::Handle;
use raven_ipc::protocol::{
    self, Attachment, OFFSET_EXPLICIT, Opcode, PACKET_SIZE, REPLY_HANDLE, SchemePacket,
};
use raven_proto_fs::Stat;

#[test]
fn selected_request_scope_cleans_up_success_error_defer_and_failed_send() {
    use crate::{Kernel, SpinLock};
    use alloc::sync::Arc;
    #[derive(Clone)]
    struct TraceKernel {
        events: Arc<SpinLock<Vec<u8>>>,
        fail_send: bool,
        old_kernel: bool,
    }
    impl Kernel for TraceKernel {
        fn scheme_register(&self, _: &str) -> Result<(), Errno> {
            Ok(())
        }
        fn trace_bind(&self, handle: Handle) -> Result<u64, Errno> {
            assert_eq!(handle, Handle(9));
            self.events.lock().push(1);
            if self.old_kernel {
                Err(Errno::ENOSYS)
            } else {
                Ok(7)
            }
        }
        fn trace_unbind(&self, cookie: u64) -> Result<(), Errno> {
            assert_eq!(cookie, 7);
            self.events.lock().push(3);
            Ok(())
        }
        fn send(&self, _: Handle, _: &[u8]) -> Result<(), Errno> {
            self.events.lock().push(2);
            if self.fail_send {
                Err(Errno::EIO)
            } else {
                Ok(())
            }
        }
    }
    struct TraceHandler {
        events: Arc<SpinLock<Vec<u8>>>,
        outcome: u8,
    }
    impl Handler for TraceHandler {
        fn close_with(&mut self, _: u64, ctx: &Ctx) -> HandlerResult<()> {
            // Test, handler and kernel each own one reference. The dispatch
            // scope is synchronous, even when the handler defers its reply.
            assert_eq!(Arc::strong_count(&self.events), 3);
            self.events.lock().push(4);
            match self.outcome {
                1 => Err(Errno::EINVAL.into()),
                2 => Err(HandlerError::Defer(ctx.token)),
                _ => Ok(()),
            }
        }
    }
    for (outcome, fail_send, trace_id, old_kernel, expected) in [
        (0, false, 72, false, vec![1, 4, 2, 3]),
        (1, false, 72, false, vec![1, 4, 2, 3]),
        (2, false, 72, false, vec![1, 4, 3]),
        // Existing dispatch sends the handler error after a transport failure;
        // tracing must encompass both attempts without changing that policy.
        (0, true, 72, false, vec![1, 4, 2, 2, 3]),
        (0, false, 0, false, vec![4, 2]),
        (0, false, 72, true, vec![1, 4, 2]),
    ] {
        let events = Arc::new(SpinLock::new(Vec::new()));
        let kernel = TraceKernel {
            events: events.clone(),
            fail_send,
            old_kernel,
        };
        let mut server = Server::register_with(kernel, "fixture").unwrap();
        let mut packet = SchemePacket::request(Opcode::Close, 1, 2);
        packet.trace_id = trace_id;
        let mut handler = TraceHandler {
            events: events.clone(),
            outcome,
        };
        let result = server.dispatch(
            Packet {
                handle: Handle(9),
                packet,
            },
            &mut handler,
        );
        assert_eq!(result, if fail_send { Err(Errno::EIO) } else { Ok(()) });
        assert_eq!(*events.lock(), expected);
    }
}

#[derive(Default)]
struct TestHandler {
    calls: Vec<String>,
    stat: Stat,
    defer: bool,
    error: Option<Errno>,
    attach: Option<Handle>,
    fsnode_attach: Option<Handle>,
    token: Option<u64>,
    cancel_token: Option<u64>,
    cancel_result: Option<Result<usize, Errno>>,
}

impl Handler for TestHandler {
    fn fsnode_out(
        &mut self,
        request: &[u8],
        response: &mut [u8],
        ctx: &Ctx,
    ) -> HandlerResult<crate::FsNodeOut> {
        let written = self.fsnode(request, response, ctx)?;
        Ok(crate::FsNodeOut {
            written,
            attach: self.fsnode_attach,
        })
    }

    fn fsnode(&mut self, request: &[u8], response: &mut [u8], _ctx: &Ctx) -> HandlerResult<usize> {
        self.calls.push(format!("fsnode {}", request.len()));
        if response.len() < 4 {
            return Err(Errno::EINVAL.into());
        }
        response[..4].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        Ok(4)
    }

    fn open(&mut self, path: &str, flags: u32, _mode: u32, ctx: &Ctx) -> HandlerResult<Opened> {
        self.calls.push(format!("open {path} {flags}"));
        if self.defer {
            self.token = Some(ctx.token);
            return Err(HandlerError::Defer(ctx.token));
        }
        if let Some(error) = self.error {
            return Err(error.into());
        }
        match self.attach {
            Some(handle) => Ok(Opened::Attach(handle)),
            None => Ok(Opened::File(0x1234)),
        }
    }

    fn read(&mut self, file: u64, offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
        self.calls.push(format!("read {file} {offset}"));
        if self.defer {
            let token = self.token.unwrap_or(77);
            self.token = Some(token);
            return Err(HandlerError::Defer(token));
        }
        if let Some(error) = self.error {
            return Err(error.into());
        }
        let data = b"hello";
        let length = data.len().min(buffer.len());
        buffer[..length].copy_from_slice(&data[..length]);
        Ok(length)
    }

    fn write(&mut self, file: u64, offset: u64, buffer: &[u8]) -> HandlerResult<usize> {
        self.calls
            .push(format!("write {file} {offset} {}", buffer.len()));
        if let Some(error) = self.error {
            return Err(error.into());
        }
        Ok(buffer.len())
    }

    fn pread(&mut self, file: u64, offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
        self.calls.push(format!("pread {file} {offset}"));
        if let Some(error) = self.error {
            return Err(error.into());
        }
        let data = b"pos";
        let length = data.len().min(buffer.len());
        buffer[..length].copy_from_slice(&data[..length]);
        Ok(length)
    }

    fn pwrite(&mut self, file: u64, offset: u64, buffer: &[u8]) -> HandlerResult<usize> {
        self.calls
            .push(format!("pwrite {file} {offset} {}", buffer.len()));
        if let Some(error) = self.error {
            return Err(error.into());
        }
        Ok(buffer.len())
    }

    fn seek(&mut self, file: u64, offset: i64, whence: u32) -> HandlerResult<u64> {
        self.calls.push(format!("seek {file} {offset} {whence}"));
        self.error.map_or(Ok(0x9999), |error| Err(error.into()))
    }

    fn close(&mut self, file: u64) -> HandlerResult<()> {
        self.calls.push(format!("close {file}"));
        self.error.map_or(Ok(()), |error| Err(error.into()))
    }

    fn dup(&mut self, file: u64) -> HandlerResult<u64> {
        self.calls.push(format!("dup {file}"));
        self.error.map_or(Ok(0x5678), |error| Err(error.into()))
    }

    fn fstat(&mut self, file: u64) -> HandlerResult<Stat> {
        self.calls.push(format!("fstat {file}"));
        self.error.map_or(Ok(self.stat), |error| Err(error.into()))
    }

    fn call(&mut self, file: u64, request: &[u8], response: &mut [u8]) -> HandlerResult<usize> {
        self.calls.push(format!("call {file} {}", request.len()));
        if self.defer {
            let token = self.token.unwrap_or(88);
            self.token = Some(token);
            return Err(HandlerError::Defer(token));
        }
        if let Some(error) = self.error {
            return Err(error.into());
        }
        let data = b"reply";
        let length = data.len().min(response.len());
        response[..length].copy_from_slice(&data[..length]);
        Ok(length)
    }

    fn cancel(&mut self, token: u64, _ctx: &Ctx) -> HandlerResult<usize> {
        self.cancel_token = Some(token);
        match self.cancel_result.unwrap_or(Err(Errno::ENOSYS)) {
            Ok(count) => Ok(count),
            Err(error) => Err(error.into()),
        }
    }
}

fn open_packet(path: &str) -> SchemePacket {
    let mut packet = SchemePacket::request(Opcode::Open, 1, 7);
    packet.flags = raven_proto_fs::WIRE_OPEN_READ;
    packet.set_path(path.as_bytes()).unwrap();
    packet
}

fn request(opcode: Opcode) -> SchemePacket {
    SchemePacket::request(opcode, 2, 7)
}

fn decode_sent(kernel: &FakeKernel) -> Vec<SchemePacket> {
    kernel
        .sent()
        .iter()
        .map(|bytes| protocol::decode(bytes).unwrap())
        .collect()
}

#[test]
fn register_records_the_name() {
    let kernel = FakeKernel::new();
    let _server = Server::register_with(kernel.clone(), "echo").unwrap();
    assert_eq!(kernel.registered(), vec!["echo".to_string()]);
}

#[test]
fn fsnode_dispatch_returns_the_typed_inline_reply() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "node").unwrap();
    let mut handler = TestHandler::default();
    let mut reply = [0u8; 64];
    let mut packet = request(Opcode::FsNode);
    packet.data[0] = 1;
    packet.data[1] = 0;
    packet.data_len = 2;
    packet.response_addr = reply.as_mut_ptr() as u64;
    packet.response_len = u64::try_from(reply.len()).unwrap();
    server
        .dispatch(
            Packet {
                handle: Handle(11),
                packet,
            },
            &mut handler,
        )
        .unwrap();
    let sent = decode_sent(&kernel);
    assert_eq!(sent[0].status, 0);
    assert_eq!(sent[0].buffer_len, 4);
    assert_eq!(&reply[..4], &0x1234_5678u32.to_le_bytes());
    assert_eq!(handler.calls, vec!["fsnode 2"]);
}

#[test]
fn captured_open_path_is_used_instead_of_the_inline_field() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler::default();
    let path = b"/tmp/bytes";
    let mut packet = open_packet("inline");
    packet.buffer_addr = path.as_ptr() as u64;
    packet.buffer_len = path.len() as u64;
    server
        .dispatch(
            Packet {
                handle: Handle(10),
                packet,
            },
            &mut handler,
        )
        .unwrap();
    assert_eq!(decode_sent(&kernel)[0].status, 0);
    assert_eq!(handler.calls, vec!["open /tmp/bytes 1"]);
}

#[test]
fn fsnode_attachment_is_sent_with_the_typed_reply() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "node").unwrap();
    let mut handler = TestHandler {
        fsnode_attach: Some(Handle(0x77)),
        ..Default::default()
    };
    let mut reply = [0u8; 64];
    let mut packet = request(Opcode::FsNode);
    packet.data[0] = 1;
    packet.data_len = 1;
    packet.response_addr = reply.as_mut_ptr() as u64;
    packet.response_len = u64::try_from(reply.len()).unwrap();
    server
        .dispatch(
            Packet {
                handle: Handle(12),
                packet,
            },
            &mut handler,
        )
        .unwrap();
    let sent = kernel.sent_attachments();
    assert_eq!(sent.len(), 1);
    let packet = protocol::decode(&sent[0].1).unwrap();
    assert_eq!(packet.status, 0);
    assert_eq!(packet.buffer_len, 12);
    assert_eq!(packet.attach_count, 1);
    assert_eq!(packet.attach[0].handle, 0x77);
}

#[test]
fn open_file_returns_a_server_cookie() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler::default();
    let packet = Packet {
        handle: Handle(9),
        packet: open_packet("hello"),
    };
    server.dispatch(packet, &mut handler).unwrap();
    let sent = decode_sent(&kernel);
    assert_eq!(sent[0].status, 0);
    assert_eq!(sent[0].server_cookie, 0x1234);
    assert_eq!(handler.calls, vec!["open hello 1"]);
    assert!(kernel.sent_attachments().is_empty());
}

#[test]
fn restricted_open_sends_only_the_requested_rights() {
    use raven_abi::types::Rights;
    struct Frame;
    impl Handler for Frame {
        fn open(&mut self, _: &str, _: u32, _: u32, _: &Ctx) -> HandlerResult<Opened> {
            Ok(Opened::attach_with_rights(
                Handle(44),
                Rights::READ.union(Rights::MAP),
            )?)
        }
    }
    assert_eq!(
        Opened::attach_with_rights(Handle(44), Rights::NONE),
        Err(Errno::EINVAL)
    );
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "wlan").unwrap();
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet: open_packet("ring"),
            },
            &mut Frame,
        )
        .unwrap();
    assert_eq!(
        kernel.sent_attachments()[0].2,
        vec![Attachment {
            handle: 44,
            rights_mask: Rights::READ.union(Rights::MAP).0
        }]
    );
    assert_eq!(kernel.closed(), vec![Handle(44)]);
}

#[test]
fn open_attach_uses_send_attach() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "file").unwrap();
    let mut handler = TestHandler {
        attach: Some(Handle(0x44)),
        ..TestHandler::default()
    };
    let packet = Packet {
        handle: Handle(9),
        packet: open_packet("hello"),
    };
    server.dispatch(packet, &mut handler).unwrap();
    let sent = kernel.sent_attachments();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, Handle(9));
    assert_eq!(
        sent[0].2,
        vec![Attachment {
            handle: 0x44,
            rights_mask: 0,
        }]
    );
    let response = protocol::decode(&sent[0].1).unwrap();
    assert_eq!(response.flags & REPLY_HANDLE, REPLY_HANDLE);
    assert!(kernel.sent().is_empty());
}

#[test]
fn read_copies_into_the_capture() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler::default();
    let mut capture = [0u8; 16];
    let mut packet = request(Opcode::Read);
    packet.file_id = 0x33;
    packet.offset = 12;
    packet.buffer_addr = capture.as_mut_ptr() as u64;
    packet.buffer_len = capture.len() as u64;
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet,
            },
            &mut handler,
        )
        .unwrap();
    assert_eq!(&capture[..5], b"hello");
    assert_eq!(decode_sent(&kernel)[0].buffer_len, 5);
    assert_eq!(handler.calls, vec!["read 51 12"]);
}

#[test]
fn write_passes_the_capture() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler::default();
    let data = b"payload";
    let mut packet = request(Opcode::Write);
    packet.offset = 3;
    packet.buffer_addr = data.as_ptr() as u64;
    packet.buffer_len = data.len() as u64;
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet,
            },
            &mut handler,
        )
        .unwrap();
    assert_eq!(handler.calls, vec!["write 7 3 7"]);
    assert_eq!(decode_sent(&kernel)[0].buffer_len, 7);
}

#[test]
fn close_calls_the_handler() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler::default();
    let mut packet = request(Opcode::Close);
    packet.file_id = 0x21;
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet,
            },
            &mut handler,
        )
        .unwrap();
    assert_eq!(handler.calls, vec!["close 33"]);
    assert_eq!(decode_sent(&kernel)[0].status, 0);
}

#[test]
fn dup_returns_a_new_cookie() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler::default();
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet: request(Opcode::Dup),
            },
            &mut handler,
        )
        .unwrap();
    assert_eq!(decode_sent(&kernel)[0].server_cookie, 0x5678);
}

#[test]
fn fstat_encodes_the_64_byte_record() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let handler_stat = Stat {
        ino: 7,
        size: 42,
        blocks: 1,
        mtime: 1,
        ctime: 2,
        atime: 3,
        mode: 0o100644,
        nlink: 1,
        uid: 0,
        gid: 0,
    };
    let mut handler = TestHandler {
        stat: handler_stat,
        ..TestHandler::default()
    };
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet: request(Opcode::Fstat),
            },
            &mut handler,
        )
        .unwrap();
    let response = decode_sent(&kernel)[0];
    assert_eq!(response.data_len, 64);
    assert_eq!(Stat::decode(response.data_bytes()).unwrap(), handler_stat);
}

#[test]
fn call_uses_both_captures() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler::default();
    let request_bytes = b"request";
    let mut response_bytes = [0u8; 16];
    let mut packet = request(Opcode::Call);
    packet.buffer_addr = request_bytes.as_ptr() as u64;
    packet.buffer_len = request_bytes.len() as u64;
    packet.response_addr = response_bytes.as_mut_ptr() as u64;
    packet.response_len = response_bytes.len() as u64;
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet,
            },
            &mut handler,
        )
        .unwrap();
    assert_eq!(&response_bytes[..5], b"reply");
    assert_eq!(decode_sent(&kernel)[0].buffer_len, 5);
    assert_eq!(handler.calls, vec!["call 7 7"]);
}

#[test]
fn call_attach_carries_data_and_two_handles() {
    struct AttachCallHandler;

    impl Handler for AttachCallHandler {
        fn call_attach(
            &mut self,
            _file: u64,
            _request: &[u8],
            _response: &mut [u8],
        ) -> HandlerResult<CallReply> {
            let mut reply = CallReply::with_data(b"ok")?;
            reply.attach(Handle(0x51), 0)?;
            reply.attach(Handle(0x52), 0x11)?;
            Ok(reply)
        }
    }

    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = AttachCallHandler;
    let request_bytes = b"attach";
    let mut response_bytes = [0u8; 128];
    let mut packet = request(Opcode::Call);
    packet.buffer_addr = request_bytes.as_ptr() as u64;
    packet.buffer_len = request_bytes.len() as u64;
    packet.response_addr = response_bytes.as_mut_ptr() as u64;
    packet.response_len = response_bytes.len() as u64;
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet,
            },
            &mut handler,
        )
        .unwrap();
    let sent = kernel.sent_attachments();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].2,
        vec![
            Attachment {
                handle: 0x51,
                rights_mask: 0,
            },
            Attachment {
                handle: 0x52,
                rights_mask: 0x11,
            },
        ]
    );
    let response = protocol::decode(&sent[0].1).unwrap();
    assert_eq!(response.data_len, 2);
    assert_eq!(response.data_bytes(), b"ok");
    assert!(kernel.sent().is_empty());
}

#[test]
fn handler_default_is_enosys() {
    struct Empty;
    impl Handler for Empty {}
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet: open_packet("x"),
            },
            &mut Empty,
        )
        .unwrap();
    assert_eq!(decode_sent(&kernel)[0].status, i32::from(Errno::ENOSYS.0));
}

#[test]
fn handler_error_becomes_a_positive_status() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler {
        error: Some(Errno::EIO),
        ..TestHandler::default()
    };
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet: open_packet("hello"),
            },
            &mut handler,
        )
        .unwrap();
    assert_eq!(decode_sent(&kernel)[0].status, i32::from(Errno::EIO.0));
}

#[test]
fn unknown_opcode_is_a_protocol_error() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler::default();
    let mut packet = request(Opcode::Read);
    packet.opcode = 99;
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet,
            },
            &mut handler,
        )
        .unwrap();
    assert_eq!(decode_sent(&kernel)[0].status, i32::from(Errno::EPROTO.0));
}

#[test]
fn poll_returns_none_when_the_fake_is_empty() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel, "echo").unwrap();
    assert!(server.poll(Some(Duration::ZERO)).is_none());
}

#[test]
fn poll_returns_a_queued_request() {
    let kernel = FakeKernel::new();
    let mut bytes = [0u8; PACKET_SIZE];
    protocol::encode(&open_packet("x"), &mut bytes).unwrap();
    kernel.push_request(&bytes);
    let mut server = Server::register_with(kernel, "echo").unwrap();
    let packet = server.poll(Some(Duration::ZERO)).unwrap();
    assert_eq!(packet.packet.path_bytes(), b"x");
}

#[test]
fn deferred_reply_is_sent_by_the_completer() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler {
        defer: true,
        ..TestHandler::default()
    };
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet: request(Opcode::Read),
            },
            &mut handler,
        )
        .unwrap();
    assert!(kernel.sent().is_empty());
    let token = handler.token.unwrap();
    server.completer().complete(token, Ok(4)).unwrap();
    assert_eq!(decode_sent(&kernel)[0].status, 0);
    assert_eq!(decode_sent(&kernel)[0].buffer_len, 4);
}

#[test]
fn deferred_error_sets_the_status() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler {
        defer: true,
        ..TestHandler::default()
    };
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet: open_packet("x"),
            },
            &mut handler,
        )
        .unwrap();
    let token = handler.token.unwrap();
    server
        .completer()
        .complete(token, Err(Errno::EAGAIN))
        .unwrap();
    assert_eq!(decode_sent(&kernel)[0].status, i32::from(Errno::EAGAIN.0));
}

#[test]
fn deferred_completion_rejects_unknown_and_repeated_tokens() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    assert_eq!(server.completer().complete(99, Ok(1)), Err(Errno::EINVAL));
    let mut handler = TestHandler {
        defer: true,
        ..TestHandler::default()
    };
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet: open_packet("x"),
            },
            &mut handler,
        )
        .unwrap();
    let token = handler.token.unwrap();
    let completer = server.completer();
    completer.complete(token, Ok(1)).unwrap();
    assert_eq!(completer.complete(token, Ok(1)), Err(Errno::EINVAL));
}

#[test]
fn completer_is_cloneable() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler {
        defer: true,
        ..TestHandler::default()
    };
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet: open_packet("x"),
            },
            &mut handler,
        )
        .unwrap();
    let token = handler.token.unwrap();
    let first = server.completer();
    let second = first.clone();
    second.complete(token, Ok(2)).unwrap();
    assert_eq!(decode_sent(&kernel)[0].buffer_len, 2);
}

#[test]
fn deferred_open_attachment_closes_the_source_after_the_reply() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "file").unwrap();
    let mut handler = TestHandler {
        defer: true,
        ..TestHandler::default()
    };
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet: open_packet("fifo"),
            },
            &mut handler,
        )
        .unwrap();
    let token = handler.token.unwrap();
    server
        .completer()
        .complete_opened(token, Opened::Attach(Handle(0x44)), &[Handle(0x55)])
        .unwrap();
    let sent = kernel.sent_attachments();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].2,
        vec![Attachment {
            handle: 0x44,
            rights_mask: 0,
        }]
    );
    assert_eq!(kernel.closed(), vec![Handle(0x55)]);
}

#[test]
fn deferred_open_file_completion_returns_the_cookie() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "file").unwrap();
    let mut handler = TestHandler {
        defer: true,
        ..TestHandler::default()
    };
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet: open_packet("file"),
            },
            &mut handler,
        )
        .unwrap();
    let token = handler.token.unwrap();
    server
        .completer()
        .complete_opened(token, Opened::File(0x1234), &[])
        .unwrap();
    let sent = decode_sent(&kernel);
    assert_eq!(sent[0].status, 0);
    assert_eq!(sent[0].server_cookie, 0x1234);
}

#[test]
fn deferred_typed_call_reply_carries_attachments() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "file").unwrap();
    let mut handler = TestHandler {
        defer: true,
        ..TestHandler::default()
    };
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet: request(Opcode::Call),
            },
            &mut handler,
        )
        .unwrap();
    let token = handler.token.unwrap();
    let mut reply = CallReply::new(0);
    reply.attach(Handle(0x66), 0).unwrap();
    server.completer().complete_reply(token, &reply).unwrap();
    let sent = kernel.sent_attachments();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].2,
        vec![Attachment {
            handle: 0x66,
            rights_mask: 0,
        }]
    );
}

#[test]
fn cancelled_deferred_request_never_replies_and_releases_cleanup() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "file").unwrap();
    let mut handler = TestHandler {
        defer: true,
        ..TestHandler::default()
    };
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet: open_packet("fifo"),
            },
            &mut handler,
        )
        .unwrap();
    let token = handler.token.unwrap();
    server
        .completer()
        .cancel_with_cleanup(token, &[Handle(0x77)])
        .unwrap();
    assert!(kernel.sent().is_empty());
    assert!(kernel.sent_attachments().is_empty());
    assert_eq!(kernel.closed(), vec![Handle(0x77)]);
    assert_eq!(
        server.completer().complete(token, Ok(0)),
        Err(Errno::EINVAL)
    );
}

#[test]
fn cancel_packet_interrupts_deferred_request_and_retires_both_handles() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "pty").unwrap();
    let mut handler = TestHandler {
        defer: true,
        cancel_result: Some(Err(Errno::EINTR)),
        ..TestHandler::default()
    };
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet: request(Opcode::Read),
            },
            &mut handler,
        )
        .unwrap();
    let token = handler.token.unwrap();
    assert!(kernel.sent().is_empty());

    let mut cancel = SchemePacket::request(Opcode::Cancel, 3, 7);
    cancel.offset = 2;
    server
        .dispatch(
            Packet {
                handle: Handle(10),
                packet: cancel,
            },
            &mut handler,
        )
        .unwrap();

    assert_eq!(handler.cancel_token, Some(token));
    assert_eq!(kernel.sent_handles(), vec![Handle(9), Handle(10)]);
    let sent = decode_sent(&kernel);
    assert_eq!(sent[0].opcode, Opcode::Read.as_u16());
    assert_eq!(sent[0].request_id, 2);
    assert_eq!(sent[0].status, i32::from(Errno::EINTR.0));
    assert_eq!(sent[1].opcode, Opcode::Cancel.as_u16());
    assert_eq!(sent[1].request_id, 3);
    assert_eq!(sent[1].status, 0);
    assert_eq!(
        server.completer().complete(token, Ok(0)),
        Err(Errno::EINVAL)
    );
}

#[test]
fn read_with_zero_buffer_is_supported() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler::default();
    let mut packet = request(Opcode::Read);
    packet.buffer_len = 0;
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet,
            },
            &mut handler,
        )
        .unwrap();
    assert_eq!(decode_sent(&kernel)[0].buffer_len, 0);
}

#[test]
fn call_without_response_buffer_is_supported() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler::default();
    let request_bytes = b"req";
    let mut packet = request(Opcode::Call);
    packet.buffer_addr = request_bytes.as_ptr() as u64;
    packet.buffer_len = request_bytes.len() as u64;
    packet.response_len = 0;
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet,
            },
            &mut handler,
        )
        .unwrap();
    assert_eq!(decode_sent(&kernel)[0].buffer_len, 0);
}

#[test]
fn close_error_is_reported() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler {
        error: Some(Errno::EIO),
        ..TestHandler::default()
    };
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet: request(Opcode::Close),
            },
            &mut handler,
        )
        .unwrap();
    assert_eq!(decode_sent(&kernel)[0].status, i32::from(Errno::EIO.0));
}

#[test]
fn dup_error_is_reported() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler {
        error: Some(Errno::EBADF),
        ..TestHandler::default()
    };
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet: request(Opcode::Dup),
            },
            &mut handler,
        )
        .unwrap();
    assert_eq!(decode_sent(&kernel)[0].status, i32::from(Errno::EBADF.0));
}

#[test]
fn fstat_error_is_reported() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler {
        error: Some(Errno::EIO),
        ..TestHandler::default()
    };
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet: request(Opcode::Fstat),
            },
            &mut handler,
        )
        .unwrap();
    assert_eq!(decode_sent(&kernel)[0].status, i32::from(Errno::EIO.0));
}

#[test]
fn call_error_is_reported() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler {
        error: Some(Errno::ENOSYS),
        ..TestHandler::default()
    };
    let mut response = [0u8; 4];
    let mut packet = request(Opcode::Call);
    packet.response_addr = response.as_mut_ptr() as u64;
    packet.response_len = response.len() as u64;
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet,
            },
            &mut handler,
        )
        .unwrap();
    assert_eq!(decode_sent(&kernel)[0].status, i32::from(Errno::ENOSYS.0));
}

#[test]
fn malformed_open_path_is_einval() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler::default();
    let mut packet = open_packet("ok");
    packet.path[0] = 0xff;
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet,
            },
            &mut handler,
        )
        .unwrap();
    assert_eq!(decode_sent(&kernel)[0].status, i32::from(Errno::EINVAL.0));
}

#[test]
fn open_flags_are_forwarded() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler::default();
    let mut packet = open_packet("x");
    packet.flags = 3;
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet,
            },
            &mut handler,
        )
        .unwrap();
    assert_eq!(handler.calls, vec!["open x 3"]);
}

#[test]
fn open_validates_wire_flags_before_the_handler() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler::default();
    let mut packet = open_packet("x");
    packet.flags = 0x0100;
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet,
            },
            &mut handler,
        )
        .unwrap();
    assert!(handler.calls.is_empty());
    assert_eq!(decode_sent(&kernel)[0].status, i32::from(Errno::EINVAL.0));

    let mut packet = open_packet("x");
    packet.flags = 0;
    server
        .dispatch(
            Packet {
                handle: Handle(10),
                packet,
            },
            &mut handler,
        )
        .unwrap();
    assert!(handler.calls.is_empty());
    assert_eq!(decode_sent(&kernel)[1].status, i32::from(Errno::EINVAL.0));
}

#[test]
fn open_with_receives_typed_flags_and_create_mode() {
    struct TypedHandler {
        seen: Option<(u16, u32)>,
    }

    impl Handler for TypedHandler {
        fn open_with(
            &mut self,
            _path: &str,
            flags: raven_proto_fs::OpenFlags,
            mode: u32,
            _ctx: &Ctx,
        ) -> HandlerResult<Opened> {
            self.seen = Some((flags.to_wire(), mode));
            Ok(Opened::File(1))
        }
    }

    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel, "echo").unwrap();
    let mut handler = TypedHandler { seen: None };
    let mut packet = open_packet("created");
    packet.flags = raven_proto_fs::WIRE_OPEN_READ
        | raven_proto_fs::WIRE_OPEN_CREATE
        | raven_proto_fs::WIRE_OPEN_EXCL;
    packet.mode = 0o640;
    let expected = packet.flags;
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet,
            },
            &mut handler,
        )
        .unwrap();
    assert_eq!(handler.seen, Some((expected, 0o640)));
}

#[test]
fn handler_stat_default_is_zero() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler::default();
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet: request(Opcode::Fstat),
            },
            &mut handler,
        )
        .unwrap();
    assert_eq!(decode_sent(&kernel)[0].data_len, 64);
}

#[test]
fn packet_decoding_rejects_short_input_in_poll() {
    let kernel = FakeKernel::new();
    kernel.push_request(&[0u8; 3]);
    let mut server = Server::register_with(kernel, "echo").unwrap();
    assert!(server.poll(Some(Duration::ZERO)).is_none());
}

#[test]
fn server_completer_has_a_fresh_token_per_request() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut first = TestHandler {
        defer: true,
        ..TestHandler::default()
    };
    let mut second = TestHandler {
        defer: true,
        ..TestHandler::default()
    };
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet: open_packet("a"),
            },
            &mut first,
        )
        .unwrap();
    server
        .dispatch(
            Packet {
                handle: Handle(10),
                packet: open_packet("b"),
            },
            &mut second,
        )
        .unwrap();
    assert_ne!(first.token, second.token);
}

#[test]
fn deferred_replies_follow_their_own_requests() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut first = TestHandler {
        defer: true,
        ..TestHandler::default()
    };
    let mut second = TestHandler {
        defer: true,
        ..TestHandler::default()
    };
    let mut first_packet = open_packet("a");
    first_packet.request_id = 41;
    let mut second_packet = open_packet("b");
    second_packet.request_id = 42;
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet: first_packet,
            },
            &mut first,
        )
        .unwrap();
    server
        .dispatch(
            Packet {
                handle: Handle(10),
                packet: second_packet,
            },
            &mut second,
        )
        .unwrap();
    let completer = server.completer();
    // Complete out of order and with different results: the second request finishes first.
    completer
        .complete(second.token.unwrap(), Err(Errno::EIO))
        .unwrap();
    completer.complete(first.token.unwrap(), Ok(3)).unwrap();
    assert_eq!(kernel.sent_handles(), vec![Handle(10), Handle(9)]);
    let replies = decode_sent(&kernel);
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0].request_id, 42);
    assert_eq!(replies[0].status, i32::from(Errno::EIO.0));
    assert_eq!(replies[1].request_id, 41);
    assert_eq!(replies[1].status, 0);
    assert_eq!(replies[1].buffer_len, 3);
}

#[test]
fn positional_flag_dispatches_pread_and_pwrite() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler::default();

    let mut buffer = [0u8; 8];
    let mut packet = request(Opcode::Read);
    packet.flags = OFFSET_EXPLICIT;
    packet.offset = 3;
    packet.buffer_addr = buffer.as_mut_ptr() as u64;
    packet.buffer_len = buffer.len() as u64;
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet,
            },
            &mut handler,
        )
        .unwrap();
    assert_eq!(handler.calls.last().map(String::as_str), Some("pread 7 3"));

    let data = b"xy";
    let mut packet = request(Opcode::Write);
    packet.flags = OFFSET_EXPLICIT;
    packet.offset = 11;
    packet.buffer_addr = data.as_ptr() as u64;
    packet.buffer_len = data.len() as u64;
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet,
            },
            &mut handler,
        )
        .unwrap();
    assert_eq!(
        handler.calls.last().map(String::as_str),
        Some("pwrite 7 11 2")
    );
}

#[test]
fn plain_read_keeps_the_cursor_path() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler::default();
    let mut buffer = [0u8; 8];
    let mut packet = request(Opcode::Read);
    packet.buffer_addr = buffer.as_mut_ptr() as u64;
    packet.buffer_len = buffer.len() as u64;
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet,
            },
            &mut handler,
        )
        .unwrap();
    assert_eq!(handler.calls.last().map(String::as_str), Some("read 7 0"));
}

#[test]
fn seek_reply_carries_the_new_offset() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler::default();
    let mut packet = request(Opcode::Seek);
    packet.offset = (-4i64) as u64;
    packet.flags = 2;
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet,
            },
            &mut handler,
        )
        .unwrap();
    assert_eq!(
        handler.calls.last().map(String::as_str),
        Some("seek 7 -4 2")
    );
    let sent = decode_sent(&kernel);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].status, 0);
    assert_eq!(sent[0].offset, 0x9999);
}

#[test]
fn seek_error_is_reported_as_status() {
    let kernel = FakeKernel::new();
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler {
        error: Some(Errno::EINVAL),
        ..TestHandler::default()
    };
    let packet = request(Opcode::Seek);
    server
        .dispatch(
            Packet {
                handle: Handle(9),
                packet,
            },
            &mut handler,
        )
        .unwrap();
    let sent = decode_sent(&kernel);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].status, i32::from(Errno::EINVAL.0));
}

#[test]
fn cancelled_open_send_closes_the_provisional_description() {
    let kernel = FakeKernel::new();
    kernel.set_send_failure(true);
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler::default();
    let result = server.dispatch(
        Packet {
            handle: Handle(9),
            packet: open_packet("/cancelled"),
        },
        &mut handler,
    );
    assert!(result.is_err());
    assert!(
        handler.calls.iter().any(|call| call == "close 4660"),
        "provisional description was not closed: {:?}",
        handler.calls
    );
}

#[test]
fn cancelled_attached_open_consumes_the_source_handle() {
    let kernel = FakeKernel::new();
    kernel.set_send_failure(true);
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = TestHandler {
        attach: Some(Handle(0x55)),
        ..TestHandler::default()
    };
    let result = server.dispatch(
        Packet {
            handle: Handle(9),
            packet: open_packet("/cancelled"),
        },
        &mut handler,
    );
    assert!(result.is_err());
    assert_eq!(kernel.closed(), vec![Handle(0x55)]);
}

#[test]
fn cancelled_fsnode_attachment_is_consumed() {
    let kernel = FakeKernel::new();
    kernel.set_send_failure(true);
    let mut server = Server::register_with(kernel.clone(), "node").unwrap();
    let mut handler = TestHandler {
        fsnode_attach: Some(Handle(0x77)),
        ..TestHandler::default()
    };
    let mut reply = [0u8; 64];
    let mut packet = request(Opcode::FsNode);
    packet.data[0] = 1;
    packet.data_len = 1;
    packet.response_addr = reply.as_mut_ptr() as u64;
    packet.response_len = u64::try_from(reply.len()).unwrap();
    let result = server.dispatch(
        Packet {
            handle: Handle(11),
            packet,
        },
        &mut handler,
    );
    assert!(result.is_err());
    assert_eq!(kernel.closed(), vec![Handle(0x77)]);
}

#[test]
fn handler_owned_subscription_survives_send_and_cancellation() {
    struct Subscription;
    impl Handler for Subscription {
        fn call_attach(&mut self, _: u64, _: &[u8], _: &mut [u8]) -> HandlerResult<CallReply> {
            let mut reply = CallReply::with_data(b"ok")?;
            reply.attach(Handle(0x51), 0)?;
            reply.attach_retained(Handle(0x52), 0)?;
            reply.attach(Handle(0x53), 0)?;
            Ok(reply)
        }
    }
    for failed in [false, true] {
        let kernel = FakeKernel::new();
        kernel.set_send_failure(failed);
        let mut server = Server::register_with(kernel.clone(), "notify").unwrap();
        let mut response = [0u8; 128];
        let mut packet = request(Opcode::Call);
        packet.buffer_addr = b"event".as_ptr() as u64;
        packet.buffer_len = 5;
        packet.response_addr = response.as_mut_ptr() as u64;
        packet.response_len = response.len() as u64;
        let result = server.dispatch(
            Packet {
                handle: Handle(9),
                packet,
            },
            &mut Subscription,
        );
        assert_eq!(result.is_err(), failed);
        assert_eq!(kernel.closed(), vec![Handle(0x51), Handle(0x53)]);
    }
}

#[test]
fn cancelled_call_attachments_are_consumed() {
    struct AttachCallHandler;

    impl Handler for AttachCallHandler {
        fn call_attach(
            &mut self,
            _file: u64,
            _request: &[u8],
            _response: &mut [u8],
        ) -> HandlerResult<CallReply> {
            let mut reply = CallReply::with_data(b"ok")?;
            reply.attach(Handle(0x51), 0)?;
            reply.attach(Handle(0x52), 0)?;
            Ok(reply)
        }
    }

    let kernel = FakeKernel::new();
    kernel.set_send_failure(true);
    let mut server = Server::register_with(kernel.clone(), "echo").unwrap();
    let mut handler = AttachCallHandler;
    let request_bytes = b"attach";
    let mut response_bytes = [0u8; 128];
    let mut packet = request(Opcode::Call);
    packet.buffer_addr = request_bytes.as_ptr() as u64;
    packet.buffer_len = request_bytes.len() as u64;
    packet.response_addr = response_bytes.as_mut_ptr() as u64;
    packet.response_len = response_bytes.len() as u64;
    let result = server.dispatch(
        Packet {
            handle: Handle(9),
            packet,
        },
        &mut handler,
    );
    assert!(result.is_err());
    assert_eq!(kernel.closed(), vec![Handle(0x51), Handle(0x52)]);
}
