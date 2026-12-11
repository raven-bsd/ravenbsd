// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pinned provider walk for simple absolute `file:` paths.
//!
//! The broker resolves one mount, opens/caches that provider root and its kernel mount control,
//! then walks the suffix with `FsNode::ROOT`/`CHILD` and one `OPEN_FINAL`. The final `SEND`
//! attachment is the exact provider OFD; vfsd keeps it as the proxy target so ordinary I/O and
//! the mount lease stay with the broker. Paths with `.`/`..`, an empty component, a symlink or a
//! restricted root are left to the legacy walker until the corresponding pinned expansion is
//! implemented.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use raven_abi::types::Handle;
use raven_proto_fs::fsnode::{EXPECT_MISSING, FsNode, FsNodeReply};
use raven_proto_fs::{DT_DIR, DT_LNK, Errno, OpenFlags};
use raven_scheme::Client;
use raven_vfs_core::MountTable;

use crate::route::mount_suffix;

const READ: u32 = 1;

/// Cached provider root and its owner-only mount control.
pub(crate) struct ProviderRoot {
    root: Handle,
    control: Handle,
}

/// A successful pinned final open.
pub(crate) struct PinnedOpen {
    /// Provider OFD installed in this process's table by the `OPEN_FINAL` attachment.
    pub target: Handle,
    /// Mount row the path resolved to.
    pub mount: u32,
    /// Final `DT_*` type reported by the provider.
    pub kind: u16,
    /// Number of intermediate `CHILD` legs (the final probe is not counted).
    pub children: usize,
}

/// Open `path` through the pinned provider operations, or return `None` for the legacy walker.
///
/// `parent` is the live server-side OPEN request; every `FORWARD` is bound to it.
pub(crate) fn open(
    table: &MountTable,
    roots: &mut BTreeMap<u32, ProviderRoot>,
    parent: Handle,
    path: &[u8],
    flags: OpenFlags,
    mode: u32,
    requires_dir: bool,
) -> Result<Option<PinnedOpen>, Errno> {
    let (mount, suffix) = mount_suffix(table, path)?;
    if suffix.is_empty() {
        return Ok(None);
    }
    let components = match components(&suffix, flags.create()) {
        Some(components) => components,
        None => return Ok(None),
    };
    let scheme = table.get(mount).ok_or(Errno::ENOENT)?.scheme.clone();
    let client = Client::new();
    let (root, control) = match roots.get(&mount) {
        Some(entry) => (entry.root, entry.control),
        None => {
            let root = match client.open(&scheme, READ) {
                Ok(root) => root,
                Err(error) => return Err(error),
            };
            let (control, _) = match client.mount_ctl_create(root) {
                Ok(control) => control,
                Err(error) => {
                    let _ = client.close(root);
                    return Err(error);
                }
            };
            roots.insert(
                mount,
                ProviderRoot {
                    root,
                    control,
                },
            );
            (root, control)
        }
    };
    client.bind_ofd(parent, control, root, 0)?;
    let root_reply = match reply(&client, parent, root, &FsNode::Root { flags: 0 }) {
        Ok(reply) => reply,
        Err(Errno::ENOSYS) => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut dir = root_reply.reference;
    let mut children = 0usize;
    for (index, name) in components.iter().enumerate() {
        let child = match reply(
            &client,
            parent,
            root,
            &FsNode::Child {
                dir_ref: dir,
                need_link: false,
                name,
            },
        ) {
            Ok(reply) => reply,
            Err(Errno::ENOSYS) => return Ok(None),
            Err(Errno::ENOENT) if flags.create() && index + 1 == components.len() => {
                return open_final(
                    &client,
                    parent,
                    root,
                    control,
                    mount,
                    dir,
                    EXPECT_MISSING,
                    0,
                    name,
                    flags,
                    mode,
                    requires_dir,
                    children + 1,
                );
            }
            Err(error) => return Err(error),
        };
        if child.kind == u16::from(DT_LNK) {
            // Symlink expansion belongs to the full pinned walker; keep the legacy resolver for
            // this path instead of resolving the link a second time here.
            return Ok(None);
        }
        if index + 1 == components.len() {
            return open_final(
                &client,
                parent,
                root,
                control,
                mount,
                dir,
                child.reference,
                child.kind,
                name,
                flags,
                mode,
                requires_dir,
                children + 1,
            );
        }
        if child.kind != u16::from(DT_DIR) {
            return Err(Errno::ENOTDIR);
        }
        dir = child.reference;
        children += 1;
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)] // the final leg carries the resolved parent and flags
fn open_final(
    client: &Client,
    parent: Handle,
    root: Handle,
    control: Handle,
    mount: u32,
    dir: u64,
    expected: u64,
    kind: u16,
    name: &[u8],
    flags: OpenFlags,
    mode: u32,
    requires_dir: bool,
    children: usize,
) -> Result<Option<PinnedOpen>, Errno> {
    let request = FsNode::OpenFinal {
        parent: dir,
        expected,
        wire_flags: flags.to_wire(),
        mode,
        requires_dir,
        name,
    };
    let mut encoded = [0u8; 128];
    let length = request.encode(&mut encoded).map_err(|_| Errno::EINVAL)?;
    let mut response = [0u8; 64];
    let (_, attach) = match client.fsnode_out(parent, root, &encoded[..length], &mut response) {
        Ok(result) => result,
        Err(Errno::ENOSYS) => return Ok(None),
        Err(error) => return Err(error),
    };
    let attach = attach.ok_or(Errno::EPROTO)?;
    if kind == 0 {
        // The final probe was missing (a create); type the attachment from the provider reply.
        let reply = FsNodeReply::decode(&response[..36]).map_err(|_| Errno::EPROTO)?;
        client.bind_ofd(parent, control, attach, u32::from(reply.kind))?;
        return Ok(Some(PinnedOpen {
            target: attach,
            mount,
            kind: reply.kind,
            children,
        }));
    }
    client.bind_ofd(parent, control, attach, u32::from(kind))?;
    Ok(Some(PinnedOpen {
        target: attach,
        mount,
        kind,
        children,
    }))
}

fn reply(
    client: &Client,
    parent: Handle,
    target: Handle,
    node: &FsNode<'_>,
) -> Result<FsNodeReply, Errno> {
    let mut request = [0u8; 128];
    let length = node.encode(&mut request).map_err(|_| Errno::EINVAL)?;
    let mut response = [0u8; 64];
    let (_, _) = client.fsnode_out(parent, target, &request[..length], &mut response)?;
    FsNodeReply::decode(&response[..36]).map_err(|_| Errno::EPROTO)
}

/// Split a mount-relative suffix into one valid component per element.
///
/// `None` means the path needs the legacy walker: an empty component, a trailing slash, or a
/// `.`/`..` component.
fn components(suffix: &[u8], create: bool) -> Option<Vec<&[u8]>> {
    if suffix.is_empty() || suffix.ends_with(b"/") {
        return None;
    }
    let mut out = Vec::new();
    for component in suffix.split(|byte| *byte == b'/') {
        if component.is_empty() || component == b"." || component == b".." {
            return None;
        }
        out.push(component);
    }
    if out.is_empty() {
        return None;
    }
    let _ = create;
    Some(out)
}
