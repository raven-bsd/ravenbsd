// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Open validation must precede any destructive operation on an existing file.

use super::*;
use alloc::vec;
use raven_scheme::HandlerError;

const PAYLOAD: &[u8] = b"must survive denied open";

struct Disk(Vec<u8>);

impl ufs_core::BlockIo for Disk {
    fn size_bytes(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), ufs_core::IoError> {
        let start = usize::try_from(offset).map_err(|_| ufs_core::IoError)?;
        let end = start.checked_add(buf.len()).ok_or(ufs_core::IoError)?;
        buf.copy_from_slice(self.0.get(start..end).ok_or(ufs_core::IoError)?);
        Ok(())
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), ufs_core::IoError> {
        let start = usize::try_from(offset).map_err(|_| ufs_core::IoError)?;
        let end = start.checked_add(buf.len()).ok_or(ufs_core::IoError)?;
        self.0
            .get_mut(start..end)
            .ok_or(ufs_core::IoError)?
            .copy_from_slice(buf);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), ufs_core::IoError> {
        Ok(())
    }
}

fn caller(uid: u32) -> Ctx {
    Ctx {
        request: Handle(1),
        token: 1,
        buffer_len: 0,
        response_len: 0,
        credentials: Credentials {
            uid,
            euid: uid,
            gid: if uid == 1000 { 100 } else { uid },
            egid: if uid == 1000 { 100 } else { uid },
            ..Credentials::ROOT
        },
        root_len: 0,
        base_proxy: 0,
        root_proxy: 0,
        trace_id: 0,
    }
}

fn protected_ufs(version: u8, journaled: bool) -> FsHandler<crate::UfsView<Disk>> {
    let size = 17 * 1024 * 1024;
    let opts = ufs_core::mkfs::MkfsOptions {
        size,
        version,
        block_size: 4096,
        fragment_size: 512,
        bytes_per_inode: 4096,
        minfree: 5,
        label: "open-permission",
        timestamp: 1_767_225_600,
    };
    let disk = Disk(vec![0; size as usize]);
    let mut ufs = if journaled {
        ufs_core::mkfs::format_journaled(disk, &opts, 1024 * 1024).unwrap()
    } else {
        ufs_core::mkfs::format(disk, &opts).unwrap()
    };
    let root = ufs.root();
    let ino = ufs.create(root, b"protected", 0o600, 1000, 100).unwrap();
    ufs.write(ino, 0, PAYLOAD).unwrap();
    let disk = ufs.unmount().unwrap();
    FsHandler::new(crate::UfsView::mount(disk, false).unwrap())
}

fn preserved(handler: &mut FsHandler<crate::UfsView<Disk>>) {
    handler.expect_open(2, b"/protected");
    handler
        .open_with("/protected", OpenFlags::READ, 0, &caller(0))
        .unwrap();
    assert_eq!(
        handler.fstat(2).unwrap().size,
        PAYLOAD.len() as u64,
        "denied/invalid open changed the existing file size"
    );
    let mut data = vec![0; PAYLOAD.len()];
    assert_eq!(handler.read(2, 0, &mut data).unwrap(), data.len());
    assert_eq!(&data, PAYLOAD);
    handler.close(2).unwrap();
}

#[test]
fn denied_truncating_open_preserves_existing_ufs_file() {
    for version in [1, 2] {
        for journaled in [false, true] {
            for access in [raven_proto_fs::O_WRONLY, raven_proto_fs::O_RDWR] {
                let mut handler = protected_ufs(version, journaled);
                let flags = OpenFlags::from_linux(access | raven_proto_fs::O_TRUNC).unwrap();
                handler.expect_open(1, b"/protected");
                assert!(matches!(
                    handler.open_with("/protected", flags, 0, &caller(2000)),
                    Err(HandlerError::Errno(Errno::EACCES))
                ));
                assert!(handler.opens.is_empty());
                preserved(&mut handler);
            }
        }
    }
}

#[test]
fn an_owner_without_write_permission_cannot_truncate_an_existing_file() {
    // Keep the wire layer's existing flag restrictions intact; neither
    // read-only/truncate nor directory/truncate is a valid request.
    for invalid in [
        raven_proto_fs::O_RDONLY,
        raven_proto_fs::O_RDWR | raven_proto_fs::O_DIRECTORY,
    ] {
        assert!(OpenFlags::from_linux(invalid | raven_proto_fs::O_TRUNC).is_err());
    }
    for version in [1, 2] {
        for journaled in [false, true] {
            let mut handler = protected_ufs(version, journaled);
            let parent = handler.fs.root();
            let ino = handler.fs.lookup_child(parent, b"protected").unwrap();
            handler.fs.chmod_ino(ino, 0o400).unwrap();
            let flags =
                OpenFlags::from_linux(raven_proto_fs::O_WRONLY | raven_proto_fs::O_TRUNC).unwrap();
            handler.expect_open(1, b"/protected");
            assert!(matches!(
                handler.open_with("/protected", flags, 0, &caller(1000)),
                Err(HandlerError::Errno(Errno::EACCES))
            ));
            preserved(&mut handler);
        }
    }
}

#[test]
fn authorized_truncate_append_opens_keep_zero_cursor_and_writable_contents() {
    for version in [1, 2] {
        for journaled in [false, true] {
            for uid in [0, 1000] {
                let mut handler = protected_ufs(version, journaled);
                let flags = OpenFlags::from_linux(
                    raven_proto_fs::O_RDWR | raven_proto_fs::O_TRUNC | raven_proto_fs::O_APPEND,
                )
                .unwrap();
                handler.expect_open(1, b"/protected");
                handler
                    .open_with("/protected", flags, 0, &caller(uid))
                    .unwrap();
                assert_eq!(handler.fstat(1).unwrap().size, 0);
                assert_eq!(handler.seek(1, 0, 1).unwrap(), 0, "truncate/append cursor");
                assert_eq!(handler.write(1, 0, b"x").unwrap(), 1);
                assert_eq!(handler.fstat(1).unwrap().size, 1);
                assert_eq!(handler.seek(1, 0, 0).unwrap(), 0);
                let mut data = [0];
                assert_eq!(handler.read(1, 0, &mut data).unwrap(), 1);
                assert_eq!(data, [b'x']);
                handler.close(1).unwrap();
            }
        }
    }
}

#[test]
fn pinned_open_final_already_denies_before_truncating_the_same_ufs_file() {
    for version in [1, 2] {
        for journaled in [false, true] {
            let mut handler = protected_ufs(version, journaled);
            let parent = handler.fs.root();
            let ino = handler.fs.lookup_child(parent, b"protected").unwrap();
            let flags =
                OpenFlags::from_linux(raven_proto_fs::O_RDWR | raven_proto_fs::O_TRUNC).unwrap();
            assert_eq!(
                handler.open_final_node(
                    parent,
                    u64::from(ino),
                    flags,
                    0,
                    false,
                    b"protected",
                    &caller(2000).credentials,
                ),
                Err(Errno::EACCES)
            );
            preserved(&mut handler);
        }
    }
}
