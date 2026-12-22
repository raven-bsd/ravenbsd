// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Switch roots between two CHILD requests. The second FORWARD must encounter
//! the detached control, without relying on scheduling or elapsed time.
use core::sync::atomic::{AtomicU32, Ordering};
use raven_abi::{errno::Errno, types::Handle};
use raven_proto_fs::{Call, CallRequest, CallResponse, DT_DIR, FsNode, FsNodeReply, OpenFlags};
use raven_scheme::{Client, Ctx, Handler, HandlerResult, Opened, Server};

static ROOT: AtomicU32 = AtomicU32::new(0);

struct OldRoot;

impl Handler for OldRoot {
    fn open(&mut self, _: &str, _: u32, _: u32, _: &Ctx) -> HandlerResult<Opened> {
        Ok(Opened::File(1))
    }

    fn close(&mut self, _: u64) -> HandlerResult<()> {
        Ok(())
    }

    fn fsnode(&mut self, input: &[u8], output: &mut [u8], _: &Ctx) -> HandlerResult<usize> {
        let reference = match FsNode::decode(input).map_err(|_| Errno::EPROTO)? {
            FsNode::Root { .. } => 1,
            FsNode::Child {
                name: b"denied", ..
            } => return Err(Errno::EPERM.into()),
            FsNode::Child {
                name: b"etc",
                dir_ref: 1,
                ..
            } => {
                let root = Handle(ROOT.load(Ordering::Acquire));
                let mount = CallRequest::new(Call::Mount {
                    path: b"/",
                    scheme: b"initfs:",
                    policy: 0,
                });
                let mut reply = [0; 64];
                let n = Client::new().call_typed(root, &mount, &mut reply)?;
                if !matches!(
                    CallResponse::decode(mount.op(), &reply[..n]),
                    Ok(CallResponse::Status(0))
                ) {
                    return Err(Errno::EPROTO.into());
                }
                raven_rt::println!("vfs-pivot: retired during CHILD");
                2
            }
            _ => return Err(Errno::EPROTO.into()),
        };
        let mut header = [0; 64];
        let n = FsNodeReply {
            kind: DT_DIR.into(),
            flags: 0,
            reference,
            cookie: 0,
            length: 0,
        }
        .encode(&mut header)
        .map_err(|_| Errno::EPROTO)?;
        output
            .get_mut(..n)
            .ok_or(Errno::EINVAL)?
            .copy_from_slice(&header[..n]);
        Ok(n)
    }
}

pub fn serve(_: usize) {
    Server::register("pivot").unwrap().run(&mut OldRoot);
}

pub fn check(client: &Client) -> Result<(), Errno> {
    let root = client.open("file:/", 1)?;
    ROOT.store(root.0, Ordering::Release);
    raven_rt::fs::mount("/", "pivot:")?;
    let flags = OpenFlags::from_linux(
        raven_proto_fs::O_RDONLY | raven_proto_fs::O_NOFOLLOW | raven_proto_fs::flags::O_NONBLOCK,
    )
    .map_err(|_| Errno::EINVAL)?;
    assert_eq!(client.open_flags("file:/denied", flags), Err(Errno::EPERM));
    let result = client.open_flags("file:/etc/mounts", flags);
    raven_rt::println!("vfs-pivot: interrupted read open {result:?}");
    assert_eq!(result, Err(Errno::EAGAIN));
    let fresh = client.open_flags("file:/etc/mounts", flags)?;
    let mut bytes = [0; 9];
    assert_eq!(client.read(fresh, 0, &mut bytes)?, bytes.len());
    assert_eq!(&bytes, b"/ initfs:");
    client.close(fresh)?;
    client.close(root)?;
    raven_rt::println!("vfs-pivot: live denial preserved and fresh lookup passed");
    Ok(())
}
