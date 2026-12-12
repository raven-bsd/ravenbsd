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

use core::sync::atomic::Ordering;

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use raven_abi::types::Handle;
use raven_proto_fs::fsnode::{EXPECT_MISSING, FsNode, FsNodeReply};
use raven_proto_fs::{CallResponse, DT_DIR, DT_LNK, Errno, OpenFlags};
use raven_rt::println;
use raven_scheme::Client;
use raven_vfs_core::MountTable;

use crate::route::mount_suffix;

const READ: u32 = 1;

/// Cached provider root and its owner-only mount control.
pub(crate) struct ProviderRoot {
    root: Handle,
    control: Handle,
    /// Provider reference of the mount root (zero when the provider has no FsNode surface).
    pub(crate) root_ref: u64,
}

/// A successful pinned final open.
pub(crate) struct PinnedOpen {
    /// Provider OFD installed in this process's table by the `OPEN_FINAL` attachment.
    pub target: Handle,
    /// Mount row the path resolved to.
    pub mount: u32,
    /// Final `DT_*` type reported by the provider.
    #[allow(dead_code)] // Kept with the pinned reply identity for later file-kind checks.
    pub kind: u16,
    /// Number of intermediate `CHILD` legs (the final probe is not counted).
    pub children: usize,
    /// Provider reference of the final node (for the cwd reverse walk).
    pub reference: u64,
}

/// Deterministic test barrier for the final-binding race.
///
/// `path` is the vfsd-visible path whose `PATH_FINAL` pauses after the final `CHILD`. `ready` and
/// `go` are provider scheme paths (`ramfs:/...`) that both sides open directly, so the handshake
/// never goes back through vfsd while it is paused.
pub(crate) struct Barrier {
    /// vfsd path that triggers the barrier.
    pub path: Vec<u8>,
    /// Provider path of the ready flag written by vfsd.
    pub ready: String,
    /// Provider path of the release flag written by the peer.
    pub go: String,
    /// Number of times the barrier arms; each trigger decrements it.
    pub remaining: core::sync::atomic::AtomicUsize,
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
    open_inner(table, roots, parent, path, flags, mode, requires_dir, 0)
}

#[allow(clippy::too_many_arguments)] // recursion carries the same open context
fn open_inner(
    table: &MountTable,
    roots: &mut BTreeMap<u32, ProviderRoot>,
    parent: Handle,
    path: &[u8],
    flags: OpenFlags,
    mode: u32,
    requires_dir: bool,
    depth: usize,
) -> Result<Option<PinnedOpen>, Errno> {
    if depth > 32 {
        return Err(Errno::ELOOP);
    }
    let (mount, suffix) = mount_suffix(table, path)?;
    if suffix.is_empty() {
        return Ok(None);
    }
    let components = match components(&suffix, flags.create()) {
        Some(components) => components,
        None => return Ok(None),
    };
    let mut queue: Vec<Vec<u8>> = components.iter().map(|name| name.to_vec()).collect();
    // Leading `..` at a mount root is pure mount-routing work; it must run before the provider
    // root is opened because the covered provider may not implement FsNode (ramfs/UFS today).
    loop {
        match queue.first() {
            Some(component) if component == b"." => {
                queue.remove(0);
            }
            Some(component) if component == b".." => {
                let mount_path = table.get(mount).ok_or(Errno::ENOENT)?.path.clone();
                if mount_path == "/" {
                    // `..` at `/` stays at `/`.
                    queue.remove(0);
                    continue;
                }
                let Some(parent_path) = parent_path(&mount_path) else {
                    return Ok(None);
                };
                println!("vfsd: pinned-dotdot path={parent_path}");
                let mut next_path = parent_path.as_bytes().to_vec();
                for component in queue.iter().skip(1) {
                    if !next_path.ends_with(b"/") {
                        next_path.push(b'/');
                    }
                    next_path.extend_from_slice(component);
                }
                let next_path = trim_trailing_slashes(&next_path);
                if next_path.is_empty() || next_path.len() > 4095 {
                    return Ok(None);
                }
                return open_inner(
                    table,
                    roots,
                    parent,
                    next_path,
                    flags,
                    mode,
                    requires_dir,
                    depth + 1,
                );
            }
            _ => break,
        }
    }
    if queue.is_empty() {
        return Ok(None);
    }
    let scheme = table.get(mount).ok_or(Errno::ENOENT)?.scheme.clone();
    let client = Client::new();
    let (root, control) = match roots.get(&mount) {
        Some(entry) => (entry.root, entry.control),
        None => {
            let root = match client.open(&scheme, READ) {
                Ok(root) => root,
                Err(error) => {
                    return Err(error);
                }
            };
            let (control, _) = match client.mount_ctl_create(root) {
                Ok(control) => control,
                Err(error) => {
                    let _ = client.close(root);
                    return Err(error);
                }
            };
            let _ = client.bind_ofd(parent, control, root, 0);
            let root_ref = match reply(&client, parent, root, &FsNode::Root { flags: 0 }) {
                Ok((reply, _)) => reply.reference,
                Err(_) => 0,
            };
            roots.insert(
                mount,
                ProviderRoot {
                    root,
                    control,
                    root_ref,
                },
            );
            (root, control)
        }
    };
    client.bind_ofd(parent, control, root, 0)?;
    let root_reply = match reply(&client, parent, root, &FsNode::Root { flags: 0 }) {
        Ok(reply) => reply,
        Err(Errno::ENOSYS) => {
            return Ok(None);
        }
        Err(error) => {
            return Err(error);
        }
    };
    let mut dir = root_reply.0.reference;
    let mut children = 0usize;
    let mut resolved: Vec<Vec<u8>> = Vec::new();
    let mut expansions = 0usize;
    loop {
        let Some(name) = queue.first().cloned() else {
            return Ok(None);
        };
        if name == b"." {
            queue.remove(0);
            continue;
        }
        if name == b".." {
            if let Some(parent_name) = resolved.pop() {
                let _ = parent_name;
                let (parent_reply, _) =
                    match reply(&client, parent, root, &FsNode::Parent { dir_ref: dir }) {
                        Ok(reply) => reply,
                        Err(Errno::ENOSYS) => return Ok(None),
                        Err(error) => return Err(error),
                    };
                children += 1;
                if parent_reply.kind != u16::from(DT_DIR) {
                    return Err(Errno::ENOTDIR);
                }
                dir = parent_reply.reference;
                queue.remove(0);
                continue;
            }
            let mount_path = table.get(mount).ok_or(Errno::ENOENT)?.path.clone();
            let Some(parent_path) = parent_path(&mount_path) else {
                return Ok(None);
            };
            println!("vfsd: pinned-dotdot path={parent_path}");
            let mut next_path = parent_path.as_bytes().to_vec();
            for component in queue.iter().skip(1) {
                if !next_path.ends_with(b"/") {
                    next_path.push(b'/');
                }
                next_path.extend_from_slice(component);
            }
            let next_path = trim_trailing_slashes(&next_path);
            if next_path.is_empty() || next_path.len() > 4095 {
                return Ok(None);
            }
            return open_inner(
                table,
                roots,
                parent,
                next_path,
                flags,
                mode,
                requires_dir,
                depth + 1,
            );
        }
        let final_leg = queue.len() == 1;
        let (child, link) = match reply(
            &client,
            parent,
            root,
            &FsNode::Child {
                dir_ref: dir,
                need_link: true,
                name: &name,
            },
        ) {
            Ok(reply) => reply,
            Err(Errno::ENOSYS) => {
                return Ok(None);
            }
            Err(Errno::ENOENT) if final_leg && flags.create() => {
                return open_final(
                    &client,
                    parent,
                    root,
                    control,
                    mount,
                    dir,
                    EXPECT_MISSING,
                    0,
                    &name,
                    flags,
                    mode,
                    requires_dir,
                    children + 1,
                );
            }
            Err(error) => {
                return Err(error);
            }
        };
        children += 1;
        // `O_CREAT|O_EXCL` on any existing final entry is EEXIST before following a link or
        // admitting a create; a dangling link counts as existing.
        if final_leg && flags.create() && flags.exclusive() {
            return Err(Errno::EEXIST);
        }
        if child.kind == u16::from(DT_LNK) {
            if flags.nofollow() && final_leg {
                return Err(Errno::ELOOP);
            }
            expansions += 1;
            if expansions > 32 || link.is_empty() {
                return Err(Errno::ELOOP);
            }
            if link.starts_with(b"/") {
                println!(
                    "vfsd: pinned-link-abs target={}",
                    core::str::from_utf8(&link).unwrap_or("?")
                );
                let mut next_path = trim_trailing_slashes(&link).to_vec();
                for component in queue.iter().skip(1) {
                    if !next_path.is_empty() && !next_path.ends_with(b"/") {
                        next_path.push(b'/');
                    }
                    next_path.extend_from_slice(component);
                }
                if next_path.is_empty() || next_path.len() > 4095 {
                    return Ok(None);
                }
                return open_inner(
                    table,
                    roots,
                    parent,
                    &next_path,
                    flags,
                    mode,
                    requires_dir,
                    depth + 1,
                );
            }
            println!(
                "vfsd: pinned-link-rel target={}",
                core::str::from_utf8(&link).unwrap_or("?")
            );
            let mut target = Vec::new();
            for component in link.split(|byte| *byte == b'/') {
                if component.is_empty() || component == b"." {
                    continue;
                }
                if component == b".." {
                    if resolved.pop().is_none() {
                        return Ok(None);
                    }
                    continue;
                }
                target.push(component.to_vec());
            }
            let mut next = resolved.clone();
            next.extend(target);
            next.extend(queue.into_iter().skip(1));
            queue = next;
            resolved.clear();
            dir = root_reply.0.reference;
            continue;
        }
        if final_leg {
            return open_final(
                &client,
                parent,
                root,
                control,
                mount,
                dir,
                child.reference,
                child.kind,
                &name,
                flags,
                mode,
                requires_dir,
                children,
            );
        }
        if child.kind != u16::from(DT_DIR) {
            return Err(Errno::ENOTDIR);
        }
        resolved.push(name);
        dir = child.reference;
        queue.remove(0);
    }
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
    let mut encoded = [0u8; 512];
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
            reference: reply.reference,
        }));
    }
    client.bind_ofd(parent, control, attach, u32::from(kind))?;
    // The final reply carries the live-node reference. A regular file's reference is the
    // provider incarnation; a directory keeps its inode reference.
    let reply = FsNodeReply::decode(&response[..36]).map_err(|_| Errno::EPROTO)?;
    Ok(Some(PinnedOpen {
        target: attach,
        mount,
        kind,
        children,
        reference: reply.reference,
    }))
}

/// Open a restricted-root path from a pinned directory reference.
///
/// The walk starts at `base_ref` (the chroot root or a dirfd below it), resolves byte components
/// with `CHILD`/`PARENT`, clamps `..` at `root_ref`, restarts absolute symlink targets at the
/// root, and ends with one `OPEN_FINAL`. `None` means the provider has no FsNode surface or the
/// request is the chroot root itself, which this cut cannot open as a new OFD.
#[allow(clippy::too_many_arguments)]
pub(crate) fn open_under(
    table: &MountTable,
    roots: &mut BTreeMap<u32, ProviderRoot>,
    parent: Handle,
    mount: u32,
    root_ref: u64,
    base_ref: u64,
    path: &[u8],
    flags: OpenFlags,
    mode: u32,
    requires_dir: bool,
    clamp_root: bool,
) -> Result<Option<PinnedOpen>, Errno> {
    let suffix = path.strip_prefix(b"/").unwrap_or(path);
    let Some(components) = components(suffix, flags.create()) else {
        return Ok(None);
    };
    if components.is_empty() {
        return Ok(None);
    }
    let scheme = table.get(mount).ok_or(Errno::ENOENT)?.scheme.clone();
    let client = Client::new();
    let (root, control) = match roots.get(&mount) {
        Some(entry) => (entry.root, entry.control),
        None => {
            let root = client.open(&scheme, READ)?;
            let (control, _) = match client.mount_ctl_create(root) {
                Ok(control) => control,
                Err(error) => {
                    let _ = client.close(root);
                    return Err(error);
                }
            };
            let _ = client.bind_ofd(parent, control, root, 0);
            let root_ref = match reply(&client, parent, root, &FsNode::Root { flags: 0 }) {
                Ok((reply, _)) => reply.reference,
                Err(_) => 0,
            };
            roots.insert(
                mount,
                ProviderRoot {
                    root,
                    control,
                    root_ref,
                },
            );
            (root, control)
        }
    };
    client.bind_ofd(parent, control, root, 0)?;
    match reply(&client, parent, root, &FsNode::Root { flags: 0 }) {
        Ok(_) => {}
        Err(Errno::ENOSYS) => return Ok(None),
        Err(error) => return Err(error),
    }
    let mut dir = base_ref;
    let mut children = 0usize;
    let mut expansions = 0usize;
    let mut queue: Vec<Vec<u8>> = components.iter().map(|name| name.to_vec()).collect();
    loop {
        let Some(name) = queue.first().cloned() else {
            return Ok(None);
        };
        let final_leg = queue.len() == 1;
        if name == b"." {
            queue.remove(0);
            continue;
        }
        if name == b".." {
            if dir == root_ref && !clamp_root {
                // A `..` above the mount root crosses into the covered mount; the legacy
                // resolver handles that case.
                return Ok(None);
            }
            if dir != root_ref {
                let (parent_reply, _) =
                    match reply(&client, parent, root, &FsNode::Parent { dir_ref: dir }) {
                        Ok(reply) => reply,
                        Err(Errno::ENOSYS) => return Ok(None),
                        Err(error) => return Err(error),
                    };
                children += 1;
                if parent_reply.kind != u16::from(DT_DIR) {
                    return Err(Errno::ENOTDIR);
                }
                dir = parent_reply.reference;
            }
            queue.remove(0);
            continue;
        }
        let (child, link) = match reply(
            &client,
            parent,
            root,
            &FsNode::Child {
                dir_ref: dir,
                need_link: true,
                name: &name,
            },
        ) {
            Ok(reply) => reply,
            Err(Errno::ENOSYS) => return Ok(None),
            Err(Errno::ENOENT) if final_leg && flags.create() => {
                return open_final(
                    &client,
                    parent,
                    root,
                    control,
                    mount,
                    dir,
                    EXPECT_MISSING,
                    0,
                    &name,
                    flags,
                    mode,
                    requires_dir,
                    children + 1,
                );
            }
            Err(error) => return Err(error),
        };
        children += 1;
        if child.kind == u16::from(DT_LNK) {
            if final_leg && flags.nofollow() {
                return Err(Errno::ELOOP);
            }
            expansions += 1;
            if expansions > 32 || link.is_empty() {
                return Err(Errno::ELOOP);
            }
            let mut next: Vec<Vec<u8>> = Vec::new();
            for component in link.split(|byte| *byte == b'/') {
                if component.is_empty() || component == b"." {
                    continue;
                }
                next.push(component.to_vec());
            }
            next.extend(queue.into_iter().skip(1));
            if link.starts_with(b"/") {
                dir = root_ref;
            }
            queue = next;
            continue;
        }
        if final_leg {
            return open_final(
                &client,
                parent,
                root,
                control,
                mount,
                dir,
                child.reference,
                child.kind,
                &name,
                flags,
                mode,
                requires_dir,
                children,
            );
        }
        if child.kind != u16::from(DT_DIR) {
            return Err(Errno::ENOTDIR);
        }
        dir = child.reference;
        queue.remove(0);
    }
}

/// Resolve a relative path from a pinned directory reference and send one `PATH_FINAL`.
///
/// This is the path-CALL counterpart of [`open_under`]: the walk starts at the opened
/// directory's provider reference, so renaming that directory after it was opened does not make
/// the call path stale. `root_ref` is the restricted root reference (zero when unrooted); an
/// unrooted `..` that reaches the mount root returns `None` and the caller uses the legacy
/// resolver for cross-mount traversal.
#[allow(clippy::too_many_arguments)]
pub(crate) fn path_final_from_base(
    table: &MountTable,
    roots: &mut BTreeMap<u32, ProviderRoot>,
    parent: Handle,
    mount: u32,
    base_ref: u64,
    path: &[u8],
    request: &[u8],
    response: &mut [u8],
    root_ref: u64,
    allow_missing: bool,
    follow: bool,
) -> Result<Option<usize>, Errno> {
    let client = Client::new();
    let Some((root, mount_root)) = base_root(table, roots, parent, mount)? else {
        return Ok(None);
    };
    let clamp = if root_ref != 0 { root_ref } else { mount_root };
    let mut retried = false;
    loop {
        let Some(target) = resolve_base_target(
            &client,
            parent,
            root,
            clamp,
            base_ref,
            path,
            allow_missing,
            follow,
            root_ref,
        )?
        else {
            return Ok(None);
        };
        let record = FsNode::PathFinal {
            parent: target.parent,
            expected: target.reference,
            second: EXPECT_MISSING,
            second_parent: 0,
            root: root_ref,
            name: &target.name,
            second_name: b"",
            request,
        };
        match send_path_final(&client, parent, root, &record, response) {
            Ok(result) => return Ok(result),
            Err(Errno::ESTALE) if !retried => {
                retried = true;
                continue;
            }
            Err(Errno::ESTALE) => return Err(Errno::EAGAIN),
            Err(error) => return Err(error),
        }
    }
}

/// Resolve both operands of a rename/link from the opened directory's provider reference.
///
/// `second_is_target` is true for `link`: the first operand is the new name (missing allowed),
/// the second is the existing target inode. For `rename`, both operands are parent/name pairs
/// and the destination may be missing.
#[allow(clippy::too_many_arguments)]
pub(crate) fn path_final_pair_from_base(
    table: &MountTable,
    roots: &mut BTreeMap<u32, ProviderRoot>,
    parent: Handle,
    mount: u32,
    base_ref: u64,
    first_path: &[u8],
    second_path: &[u8],
    request: &[u8],
    response: &mut [u8],
    root_ref: u64,
    second_is_target: bool,
) -> Result<Option<usize>, Errno> {
    let client = Client::new();
    let Some((root, mount_root)) = base_root(table, roots, parent, mount)? else {
        return Ok(None);
    };
    let clamp = if root_ref != 0 { root_ref } else { mount_root };
    let mut retried = false;
    loop {
        let first_missing = second_is_target;
        let Some(first) = resolve_base_target(
            &client,
            parent,
            root,
            clamp,
            base_ref,
            first_path,
            first_missing,
            false,
            root_ref,
        )?
        else {
            return Ok(None);
        };
        let second_missing = !second_is_target;
        let second_follow = second_is_target;
        let Some(second) = resolve_base_target(
            &client,
            parent,
            root,
            clamp,
            base_ref,
            second_path,
            second_missing,
            second_follow,
            root_ref,
        )?
        else {
            return Ok(None);
        };
        let record = if second_is_target {
            FsNode::PathFinal {
                parent: first.parent,
                expected: first.reference,
                second: second.reference,
                second_parent: 0,
                root: root_ref,
                name: &first.name,
                second_name: b"",
                request,
            }
        } else {
            FsNode::PathFinal {
                parent: first.parent,
                expected: first.reference,
                second: second.reference,
                second_parent: second.parent,
                root: root_ref,
                name: &first.name,
                second_name: &second.name,
                request,
            }
        };
        match send_path_final(&client, parent, root, &record, response) {
            Ok(result) => return Ok(result),
            Err(Errno::ESTALE) if !retried => {
                retried = true;
                continue;
            }
            Err(Errno::ESTALE) => return Err(Errno::EAGAIN),
            Err(error) => return Err(error),
        }
    }
}

/// One resolved base-relative operand.
struct BaseTarget {
    parent: u64,
    name: Vec<u8>,
    reference: u64,
}

/// Ensure the mount root is cached and bound for `parent`; returns the provider root and the
/// mount root reference.
fn base_root(
    table: &MountTable,
    roots: &mut BTreeMap<u32, ProviderRoot>,
    parent: Handle,
    mount: u32,
) -> Result<Option<(Handle, u64)>, Errno> {
    let _ = table;
    let Some(entry) = roots.get(&mount) else {
        return Ok(None);
    };
    if entry.root_ref == 0 {
        return Ok(None);
    }
    let root = entry.root;
    let control = entry.control;
    let mount_root = entry.root_ref;
    let client = Client::new();
    client.bind_ofd(parent, control, root, 0)?;
    match reply(&client, parent, root, &FsNode::Root { flags: 0 }) {
        Ok(_) => {}
        Err(Errno::ENOSYS) => return Ok(None),
        Err(error) => return Err(error),
    }
    Ok(Some((root, mount_root)))
}

#[allow(clippy::too_many_arguments)]
#[allow(clippy::needless_borrow)] // Callers own Client; the resolver receives a shared client.
fn resolve_base_target(
    client: &Client,
    parent: Handle,
    root: Handle,
    clamp: u64,
    base_ref: u64,
    path: &[u8],
    allow_missing: bool,
    follow: bool,
    root_ref: u64,
) -> Result<Option<BaseTarget>, Errno> {
    let suffix = path.strip_prefix(b"/").unwrap_or(path);
    let Some(components) = components(suffix, false) else {
        return Ok(None);
    };
    if components.is_empty() {
        return Ok(None);
    }
    let mut dir = base_ref;
    let mut expansions = 0usize;
    let mut queue: Vec<Vec<u8>> = components.iter().map(|name| name.to_vec()).collect();
    loop {
        let Some(name) = queue.first().cloned() else {
            return Ok(None);
        };
        let final_leg = queue.len() == 1;
        if name == b"." {
            queue.remove(0);
            continue;
        }
        if name == b".." {
            if dir == clamp {
                if root_ref != 0 {
                    queue.remove(0);
                    continue;
                }
                return Ok(None);
            }
            let (parent_reply, _) =
                match reply(&client, parent, root, &FsNode::Parent { dir_ref: dir }) {
                    Ok(reply) => reply,
                    Err(Errno::ENOSYS) => return Ok(None),
                    Err(error) => return Err(error),
                };
            dir = parent_reply.reference;
            queue.remove(0);
            continue;
        }
        let (child, link) = match reply(
            client,
            parent,
            root,
            &FsNode::Child {
                dir_ref: dir,
                need_link: true,
                name: &name,
            },
        ) {
            Ok(reply) => reply,
            Err(Errno::ENOSYS) => return Ok(None),
            Err(Errno::ENOENT) if final_leg && allow_missing => {
                return Ok(Some(BaseTarget {
                    parent: dir,
                    name,
                    reference: EXPECT_MISSING,
                }));
            }
            Err(error) => return Err(error),
        };
        if child.kind == u16::from(DT_LNK) {
            let terminal = final_leg && !follow;
            if terminal {
                return Ok(Some(BaseTarget {
                    parent: dir,
                    name,
                    reference: child.reference,
                }));
            }
            expansions += 1;
            if expansions > 32 || link.is_empty() {
                return Err(Errno::ELOOP);
            }
            let mut next: Vec<Vec<u8>> = Vec::new();
            for component in link.split(|byte| *byte == b'/') {
                if component.is_empty() || component == b"." {
                    continue;
                }
                next.push(component.to_vec());
            }
            next.extend(queue.into_iter().skip(1));
            if link.starts_with(b"/") {
                if root_ref == 0 {
                    return Ok(None);
                }
                dir = root_ref;
            }
            queue = next;
            continue;
        }
        if final_leg {
            return Ok(Some(BaseTarget {
                parent: dir,
                name,
                reference: child.reference,
            }));
        }
        if child.kind != u16::from(DT_DIR) {
            return Err(Errno::ENOTDIR);
        }
        dir = child.reference;
        queue.remove(0);
    }
}

/// Reverse-walk a directory reference to a path relative to `root_ref`./// Reverse-walk a directory reference to a path relative to `root_ref`.
///
/// `None` means the provider cannot expose parent links; a walk that reaches the provider root
/// before `root_ref` is `EACCES` (the cwd escaped the restricted root).
pub(crate) fn reverse_path_under(
    table: &MountTable,
    roots: &mut BTreeMap<u32, ProviderRoot>,
    parent: Handle,
    mount: u32,
    root_ref: u64,
    dir_ref: u64,
) -> Result<Option<Vec<u8>>, Errno> {
    if dir_ref == root_ref {
        return Ok(Some(Vec::from(b"/".as_slice())));
    }
    let scheme = table.get(mount).ok_or(Errno::ENOENT)?.scheme.clone();
    let client = Client::new();
    let (root, control) = match roots.get(&mount) {
        Some(entry) => (entry.root, entry.control),
        None => {
            let root = client.open(&scheme, READ)?;
            let (control, _) = match client.mount_ctl_create(root) {
                Ok(control) => control,
                Err(error) => {
                    let _ = client.close(root);
                    return Err(error);
                }
            };
            let _ = client.bind_ofd(parent, control, root, 0);
            let root_ref = match reply(&client, parent, root, &FsNode::Root { flags: 0 }) {
                Ok((reply, _)) => reply.reference,
                Err(_) => 0,
            };
            roots.insert(
                mount,
                ProviderRoot {
                    root,
                    control,
                    root_ref,
                },
            );
            (root, control)
        }
    };
    client.bind_ofd(parent, control, root, 0)?;
    match reply(&client, parent, root, &FsNode::Root { flags: 0 }) {
        Ok(_) => {}
        Err(Errno::ENOSYS) => return Ok(None),
        Err(error) => return Err(error),
    }
    let mut names: Vec<Vec<u8>> = Vec::new();
    let mut current = dir_ref;
    let mut guard = 0usize;
    while current != root_ref {
        guard += 1;
        if guard > 4096 {
            return Err(Errno::ELOOP);
        }
        let (parent_reply, _) =
            match reply(&client, parent, root, &FsNode::Parent { dir_ref: current }) {
                Ok(reply) => reply,
                Err(Errno::ENOSYS) => return Ok(None),
                Err(error) => return Err(error),
            };
        if parent_reply.reference == current {
            // Reached the provider root without the restricted root: the cwd is outside it.
            return Err(Errno::EACCES);
        }
        let Some(name) = child_name(&client, parent, root, parent_reply.reference, current)? else {
            return Err(Errno::ENOENT);
        };
        names.push(name);
        current = parent_reply.reference;
    }
    let mut path = Vec::from(b"/".as_slice());
    for (index, name) in names.iter().rev().enumerate() {
        if index > 0 {
            path.push(b'/');
        }
        path.extend_from_slice(name);
    }
    if path.len() > 4095 {
        return Err(Errno::ENAMETOOLONG);
    }
    Ok(Some(path))
}

/// Resolve a simple absolute path to its pinned parent and send one typed `PATH_FINAL`.
///
/// The nested request is the original `CallRequest` bytes; the provider must execute it against
/// the resolved parent/name, never by resolving the nested path again. Returns the nested
/// response bytes in `response`; `None` means the provider has no `PATH_FINAL`/the path needs the
/// legacy resolver.
#[allow(clippy::too_many_arguments)] // The pinned walk carries the mount, parent and path fields.
pub(crate) fn path_final(
    table: &MountTable,
    roots: &mut BTreeMap<u32, ProviderRoot>,
    parent: Handle,
    path: &[u8],
    request: &[u8],
    response: &mut [u8],
    root_ref: u64,
    allow_missing: bool,
    follow: bool,
    barrier: Option<&Barrier>,
) -> Result<Option<usize>, Errno> {
    let client = Client::new();
    let mut retried = false;
    loop {
        let Some(first) = resolve_target(
            &client,
            parent,
            table,
            roots,
            path,
            allow_missing,
            true,
            follow,
            root_ref,
        )?
        else {
            return Ok(None);
        };
        if let Some(barrier) = barrier
            && barrier.path == path
            && barrier.remaining.load(Ordering::Acquire) > 0
        {
            barrier.remaining.fetch_sub(1, Ordering::AcqRel);
            barrier_wait(barrier)?;
        }
        let record = FsNode::PathFinal {
            parent: first.parent,
            expected: first.reference,
            second: EXPECT_MISSING,
            second_parent: 0,
            root: root_ref,
            name: &first.name,
            second_name: b"",
            request,
        };
        match send_path_final(&client, parent, first.root, &record, response) {
            Ok(result) => return Ok(result),
            Err(Errno::ESTALE) if !retried => {
                retried = true;
                continue;
            }
            Err(Errno::ESTALE) => return Err(Errno::EAGAIN),
            Err(error) => return Err(error),
        }
    }
}

/// Send one `PATH_FINAL` for a two-operand operation (rename/link).
///
/// `second_is_target` is true for `link`, where the second path is the existing target inode and
/// the first path is the new link name that must be absent. For `rename`, both operands are
/// resolved parent/name pairs and the destination may be missing. Both operands must resolve to
/// the same mount; a cross-mount operation returns `EXDEV` before any provider mutation.
#[allow(clippy::too_many_arguments)]
pub(crate) fn path_final_pair(
    table: &MountTable,
    roots: &mut BTreeMap<u32, ProviderRoot>,
    parent: Handle,
    first_path: &[u8],
    second_path: &[u8],
    request: &[u8],
    response: &mut [u8],
    second_is_target: bool,
    root_ref: u64,
    first_follow: bool,
    second_follow: bool,
) -> Result<Option<usize>, Errno> {
    let client = Client::new();
    let mut retried = false;
    loop {
        let Some(first) = resolve_target(
            &client,
            parent,
            table,
            roots,
            first_path,
            second_is_target,
            true,
            first_follow,
            root_ref,
        )?
        else {
            return Ok(None);
        };
        let Some(second) = resolve_target(
            &client,
            parent,
            table,
            roots,
            second_path,
            !second_is_target,
            true,
            second_follow,
            root_ref,
        )?
        else {
            return Ok(None);
        };
        if first.mount != second.mount {
            return Err(Errno::EXDEV);
        }
        let record = if second_is_target {
            FsNode::PathFinal {
                parent: first.parent,
                expected: first.reference,
                second: second.reference,
                second_parent: 0,
                root: root_ref,
                name: &first.name,
                second_name: b"",
                request,
            }
        } else {
            FsNode::PathFinal {
                parent: first.parent,
                expected: first.reference,
                second: second.reference,
                second_parent: second.parent,
                root: root_ref,
                name: &first.name,
                second_name: &second.name,
                request,
            }
        };
        match send_path_final(&client, parent, first.root, &record, response) {
            Ok(result) => return Ok(result),
            Err(Errno::ESTALE) if !retried => {
                retried = true;
                continue;
            }
            Err(Errno::ESTALE) => return Err(Errno::EAGAIN),
            Err(error) => return Err(error),
        }
    }
}

/// One resolved `PATH_FINAL` operand.
struct PinnedTarget {
    mount: u32,
    root: Handle,
    parent: u64,
    name: Vec<u8>,
    reference: u64,
}

/// Resolve one absolute path to its pinned parent/name/final reference.
///
/// `None` means the legacy resolver must handle the path: a symlink component, `.`/`..`, an
/// empty component or a provider without `FsNode`. A missing final component is only accepted
/// when `allow_missing` is set, and is reported as [`EXPECT_MISSING`].
#[allow(clippy::too_many_arguments)] // The resolver carries the mount, parent, path and lookup flags.
#[allow(clippy::needless_borrow)] // Callers own Client; the resolver receives a shared client.
fn resolve_target(
    client: &Client,
    parent: Handle,
    table: &MountTable,
    roots: &mut BTreeMap<u32, ProviderRoot>,
    path: &[u8],
    allow_missing: bool,
    allow_final_link: bool,
    follow_final: bool,
    root_ref: u64,
) -> Result<Option<PinnedTarget>, Errno> {
    let (mount, suffix) = mount_suffix(table, path)?;
    if suffix.is_empty() {
        return Ok(None);
    }
    let Some(components) = components(&suffix, false) else {
        return Ok(None);
    };
    let scheme = table.get(mount).ok_or(Errno::ENOENT)?.scheme.clone();
    let (root, control) = match roots.get(&mount) {
        Some(entry) => (entry.root, entry.control),
        None => {
            let root = client.open(&scheme, READ)?;
            let (control, _) = match client.mount_ctl_create(root) {
                Ok(control) => control,
                Err(error) => {
                    let _ = client.close(root);
                    return Err(error);
                }
            };
            let _ = client.bind_ofd(parent, control, root, 0);
            let root_ref = match reply(&client, parent, root, &FsNode::Root { flags: 0 }) {
                Ok((reply, _)) => reply.reference,
                Err(_) => 0,
            };
            roots.insert(
                mount,
                ProviderRoot {
                    root,
                    control,
                    root_ref,
                },
            );
            (root, control)
        }
    };
    client.bind_ofd(parent, control, root, 0)?;
    let (root_reply, _) = match reply(&client, parent, root, &FsNode::Root { flags: 0 }) {
        Ok(reply) => reply,
        Err(Errno::ENOSYS) => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut dir = root_reply.reference;
    let mut expansions = 0usize;
    let mut queue: Vec<Vec<u8>> = components.iter().map(|name| name.to_vec()).collect();
    loop {
        let Some(name) = queue.first().cloned() else {
            return Ok(None);
        };
        let last = queue.len() == 1;
        queue.remove(0);
        let (child, link) = match reply(
            client,
            parent,
            root,
            &FsNode::Child {
                dir_ref: dir,
                need_link: true,
                name: &name,
            },
        ) {
            Ok(reply) => reply,
            Err(Errno::ENOSYS) => return Ok(None),
            Err(Errno::ENOENT) if last && allow_missing => {
                return Ok(Some(PinnedTarget {
                    mount,
                    root,
                    parent: dir,
                    name: name.to_vec(),
                    reference: EXPECT_MISSING,
                }));
            }
            Err(error) => return Err(error),
        };
        if child.kind == u16::from(DT_LNK) {
            if last && allow_final_link && !follow_final {
                return Ok(Some(PinnedTarget {
                    mount,
                    root,
                    parent: dir,
                    name: name.to_vec(),
                    reference: child.reference,
                }));
            }
            if last && follow_final {
                // Expand a final symlink for operations with follow semantics. An absolute
                // target restarts at the restricted root; an unrooted absolute link may cross a
                // mount, which the legacy walker owns.
                expansions += 1;
                if expansions > 32 || link.is_empty() {
                    return Err(Errno::ELOOP);
                }
                let mut next: Vec<Vec<u8>> = Vec::new();
                for component in link.split(|byte| *byte == b'/') {
                    if component.is_empty() || component == b"." {
                        continue;
                    }
                    next.push(component.to_vec());
                }
                if link.starts_with(b"/") {
                    if root_ref == 0 {
                        return Ok(None);
                    }
                    dir = root_ref;
                }
                queue = next;
                continue;
            }
            // Intermediate symlinks belong to the full pinned walker.
            return Ok(None);
        }
        if last {
            return Ok(Some(PinnedTarget {
                mount,
                root,
                parent: dir,
                name: name.to_vec(),
                reference: child.reference,
            }));
        }
        if child.kind != u16::from(DT_DIR) {
            return Err(Errno::ENOTDIR);
        }
        dir = child.reference;
    }
}

pub(crate) fn barrier_wait(barrier: &Barrier) -> Result<(), Errno> {
    let client = Client::new();
    println!("vfsd: barrier ready path_len={}", barrier.path.len());
    let ready = client.open(&barrier.ready, 2 | 4 | 16)?;
    client.write(ready, 0, b"1")?;
    client.close(ready)?;
    let mut released = false;
    for _ in 0..4000 {
        if let Ok(go) = client.open(&barrier.go, 1) {
            let mut flag = [0u8; 1];
            let read = client.pread(go, 0, &mut flag).unwrap_or(0);
            let _ = client.close(go);
            if read == 1 && flag[0] == b'1' {
                released = true;
                break;
            }
        }
        let _ = raven_rt::nanosleep(1_000_000);
    }
    if !released {
        println!("vfsd: barrier go timeout");
        return Err(Errno::EIO);
    }
    // The peer clears ready after writing go; wait for that reset so the next round cannot
    // lose vfsd's new ready write.
    let mut reset = false;
    for _ in 0..4000 {
        if let Ok(handle) = client.open(&barrier.ready, 1) {
            let mut flag = [0u8; 1];
            let read = client.pread(handle, 0, &mut flag).unwrap_or(0);
            let _ = client.close(handle);
            if read == 0 || (read == 1 && flag[0] == b'0') {
                reset = true;
                break;
            }
        }
        let _ = raven_rt::nanosleep(1_000_000);
    }
    if !reset {
        println!("vfsd: barrier reset timeout");
        return Err(Errno::EIO);
    }
    let go = client.open(&barrier.go, 2 | 4 | 16)?;
    client.pwrite(go, 0, b"0")?;
    client.close(go)?;
    println!("vfsd: barrier released");
    Ok(())
}

fn send_path_final(
    client: &Client,
    parent: Handle,
    root: Handle,
    record: &FsNode<'_>,
    response: &mut [u8],
) -> Result<Option<usize>, Errno> {
    let mut encoded = [0u8; 4096];
    let length = record.encode(&mut encoded).map_err(|_| Errno::EINVAL)?;
    let mut node_response = [0u8; 512];
    let total = match client.fsnode(parent, root, &encoded[..length], &mut node_response) {
        Ok(total) => total,
        // A provider denial is a typed result of the final operation, not a transport
        // failure. Encode it as the nested CallResponse so the broker can distinguish it from
        // a dead channel for retry/accounting.
        Err(error @ (Errno::EPERM | Errno::EACCES)) => {
            let status = CallResponse::Status(-i32::from(error.0));
            let nested = status.encode(response).map_err(|_| Errno::EPROTO)?;
            return Ok(Some(nested));
        }
        Err(Errno::ENOSYS) => return Ok(None),
        Err(error) => return Err(error),
    };
    if total < 36 {
        return Err(Errno::EPROTO);
    }
    let header = FsNodeReply::decode(&node_response[..36]).map_err(|_| Errno::EPROTO)?;
    let nested = usize::try_from(header.length).map_err(|_| Errno::EPROTO)?;
    if 36 + nested > total || nested > response.len() {
        return Err(Errno::E2BIG);
    }
    response[..nested].copy_from_slice(&node_response[36..36 + nested]);
    Ok(Some(nested))
}

fn reply(
    client: &Client,
    parent: Handle,
    target: Handle,
    node: &FsNode<'_>,
) -> Result<(FsNodeReply, Vec<u8>), Errno> {
    let mut request = [0u8; 512];
    let length = node.encode(&mut request).map_err(|_| Errno::EINVAL)?;
    let mut response = [0u8; 256];
    let (_, _) = client.fsnode_out(parent, target, &request[..length], &mut response)?;
    let reply = FsNodeReply::decode(&response[..36]).map_err(|_| Errno::EPROTO)?;
    let length = usize::try_from(reply.length).unwrap_or(0);
    let link = response
        .get(36..36usize.saturating_add(length))
        .unwrap_or(&[])
        .to_vec();
    Ok((reply, link))
}

/// Reverse-walk a pinned directory reference to its absolute byte path.
///
/// `Ok(None)` means the provider cannot expose parent links (the caller should keep the stored
/// path). An entry that is no longer reachable from the mount root is `ENOENT`, which is what
/// POSIX `getcwd` reports for an unlinked directory.
pub(crate) fn reverse_path(
    table: &MountTable,
    roots: &mut BTreeMap<u32, ProviderRoot>,
    parent: Handle,
    mount: u32,
    dir_ref: u64,
) -> Result<Option<Vec<u8>>, Errno> {
    let scheme = table.get(mount).ok_or(Errno::ENOENT)?.scheme.clone();
    let client = Client::new();
    let (root, control) = match roots.get(&mount) {
        Some(entry) => (entry.root, entry.control),
        None => {
            let root = client.open(&scheme, READ)?;
            let (control, _) = match client.mount_ctl_create(root) {
                Ok(control) => control,
                Err(error) => {
                    let _ = client.close(root);
                    return Err(error);
                }
            };
            let _ = client.bind_ofd(parent, control, root, 0);
            let root_ref = match reply(&client, parent, root, &FsNode::Root { flags: 0 }) {
                Ok((reply, _)) => reply.reference,
                Err(_) => 0,
            };
            roots.insert(
                mount,
                ProviderRoot {
                    root,
                    control,
                    root_ref,
                },
            );
            (root, control)
        }
    };
    client.bind_ofd(parent, control, root, 0)?;
    let (root_reply, _) = match reply(&client, parent, root, &FsNode::Root { flags: 0 }) {
        Ok(reply) => reply,
        Err(Errno::ENOSYS) => return Ok(None),
        Err(error) => return Err(error),
    };
    let root_ref = root_reply.reference;
    let mut names: Vec<Vec<u8>> = Vec::new();
    let mut current = dir_ref;
    let mut guard = 0usize;
    while current != root_ref {
        guard += 1;
        if guard > 4096 {
            return Err(Errno::ELOOP);
        }
        let (parent_reply, _) =
            match reply(&client, parent, root, &FsNode::Parent { dir_ref: current }) {
                Ok(reply) => reply,
                Err(Errno::ENOSYS) => return Ok(None),
                Err(error) => return Err(error),
            };
        if parent_reply.reference == current {
            // A provider-reported root that is not the mount root: do not invent a path.
            return Ok(None);
        }
        let Some(name) = child_name(&client, parent, root, parent_reply.reference, current)? else {
            return Err(Errno::ENOENT);
        };
        names.push(name);
        current = parent_reply.reference;
    }
    let mount_path = table.get(mount).ok_or(Errno::ENOENT)?.path.clone();
    let mut path = mount_path.into_bytes();
    for name in names.iter().rev() {
        if !path.ends_with(b"/") {
            path.push(b'/');
        }
        path.extend_from_slice(name);
    }
    if path.len() > 4095 {
        return Err(Errno::ENAMETOOLONG);
    }
    Ok(Some(path))
}

/// Find the entry name in `dir_ref` whose resolved provider reference is `target_ref`.
fn child_name(
    client: &Client,
    parent: Handle,
    root: Handle,
    dir_ref: u64,
    target_ref: u64,
) -> Result<Option<Vec<u8>>, Errno> {
    let mut cookie = 0u64;
    let mut pages = 0usize;
    loop {
        pages += 1;
        if pages > 64 {
            return Err(Errno::ELOOP);
        }
        let record = FsNode::DirRead {
            dir_ref,
            cookie,
            cap: 2048,
        };
        let mut encoded = [0u8; 64];
        let length = record.encode(&mut encoded).map_err(|_| Errno::EINVAL)?;
        let mut response = [0u8; 36 + 2048];
        let written = match client.fsnode(parent, root, &encoded[..length], &mut response) {
            Ok(written) => written,
            Err(Errno::ENOSYS) => return Ok(None),
            Err(error) => return Err(error),
        };
        if written < 36 {
            return Err(Errno::EPROTO);
        }
        let header = FsNodeReply::decode(&response[..36]).map_err(|_| Errno::EPROTO)?;
        let bytes = usize::try_from(header.length).map_err(|_| Errno::EPROTO)?;
        if 36 + bytes > written {
            return Err(Errno::EPROTO);
        }
        if bytes == 0 {
            return Ok(None);
        }
        let mut offset = 0usize;
        while offset < bytes {
            let (entry, consumed) =
                raven_proto_fs::DirEntry::decode(&response[36 + offset..36 + bytes])
                    .map_err(|_| Errno::EPROTO)?;
            if entry.name != b"." && entry.name != b".." {
                let child = FsNode::Child {
                    dir_ref,
                    need_link: false,
                    name: entry.name,
                };
                let mut child_request = [0u8; 512];
                let child_length = child
                    .encode(&mut child_request)
                    .map_err(|_| Errno::EINVAL)?;
                let mut child_response = [0u8; 64];
                let written = client.fsnode(
                    parent,
                    root,
                    &child_request[..child_length],
                    &mut child_response,
                )?;
                if written < 36 {
                    return Err(Errno::EPROTO);
                }
                let child_reply =
                    FsNodeReply::decode(&child_response[..36]).map_err(|_| Errno::EPROTO)?;
                if child_reply.reference == target_ref {
                    return Ok(Some(entry.name.to_vec()));
                }
            }
            offset = offset.checked_add(consumed).ok_or(Errno::EPROTO)?;
        }
        if header.cookie <= cookie {
            return Ok(None);
        }
        cookie = header.cookie;
    }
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
        if component.is_empty() {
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

/// Parent path of an absolute mount path, or `None` for the root.
fn parent_path(path: &str) -> Option<&str> {
    if path == "/" {
        return None;
    }
    let index = path.rfind('/')?;
    Some(if index == 0 { "/" } else { &path[..index] })
}

fn trim_trailing_slashes(path: &[u8]) -> &[u8] {
    let mut end = path.len();
    while end > 1 && path.get(end - 1) == Some(&b'/') {
        end -= 1;
    }
    &path[..end]
}
