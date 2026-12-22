// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Byte-path routing helpers shared by the target handler and the host tests.
//!
//! Mount points are configuration strings, so a mount can only match the UTF-8 prefix it was
//! configured with. Everything below a mount point is a filesystem name and stays as raw bytes:
//! no component is decoded, re-encoded or length-limited here.

use alloc::vec::Vec;

use raven_abi::errno::Errno;
use raven_proto_fs::{Call, CallRequest, FileMapRequest, S_IFIFO, S_IFMT, Stat};
use raven_vfs_core::{MountId, MountSnapshot};

/// OPEN_FINAL has already transferred a provider handle. Release it if the
/// reply cannot be decoded or the kernel rejects the final binding.
pub(crate) fn finish_attachment<T>(
    bind: impl FnOnce() -> Result<T, Errno>,
    close: impl FnOnce(),
) -> Result<T, Errno> {
    let result = bind();
    if result.is_err() {
        close();
    }
    result
}

/// Bind each live request. Only an unsupported ROOT operation denotes
/// a legacy provider; other errors must reach the caller.
pub(crate) fn probe_root(
    unsupported: bool,
    bind: impl FnOnce() -> Result<(), Errno>,
    probe: impl FnOnce() -> Result<u64, Errno>,
) -> Result<Option<u64>, Errno> {
    bind()?;
    if unsupported {
        return Ok(None);
    }
    match probe() {
        Err(Errno::ENOSYS) => Ok(None),
        result => result.map(Some),
    }
}

/// Stage a nested CALL outside the incoming capture. Common controls and
/// short names fit here; two maximum paths must still be representable.
pub(crate) fn forward_typed_call<T>(
    request: &CallRequest<'_>,
    send: impl FnOnce(&[u8]) -> Result<T, Errno>,
) -> Result<T, Errno> {
    const MAX: usize = raven_proto_fs::CALL_HEADER_LEN + 4 + 2 * raven_proto_fs::MAX_PATH;
    let mut small = [0; 128];
    if let Ok(len) = request.encode(&mut small) {
        return send(&small[..len]);
    }
    let mut full = alloc::vec![0; MAX];
    let len = request.encode(&mut full).map_err(|_| Errno::EINVAL)?;
    send(&full[..len])
}

/// Whether a CALL belongs to the serialized namespace control lane.
pub(crate) fn is_control_call(bytes: &[u8]) -> Result<bool, Errno> {
    if FileMapRequest::decode(bytes).is_ok() || raw_append_op(bytes).is_some() {
        return Ok(false);
    }
    let decoded = CallRequest::decode(bytes).map_err(|_| Errno::EPROTO)?;
    Ok(matches!(
        decoded.call,
        Call::Mount { .. } | Call::Umount { .. } | Call::Sync
    ))
}

/// Exact V1 fd-status extension header, shared by admission and handler dispatch.
pub(crate) fn raw_append_op(request: &[u8]) -> Option<u16> {
    if request.len() != raven_proto_fs::CALL_HEADER_LEN {
        return None;
    }
    let version = u16::from_le_bytes([request[0], request[1]]);
    if version != raven_proto_fs::VERSION {
        return None;
    }
    let op = u16::from_le_bytes([request[2], request[3]]);
    matches!(op, 26 | 27).then_some(op)
}

/// Forward an admitted OFD-status request through broker-owned buffers.
///
/// Incoming server captures have no client VMA and cannot be captured again by a nested CALL.
/// Stage both sides, as the proxy read/write and typed control paths do.
pub(crate) fn forward_raw_call(
    request: &[u8],
    response: &mut [u8],
    call: impl FnOnce(&[u8], &mut [u8]) -> Result<usize, Errno>,
) -> Result<usize, Errno> {
    let input: [u8; raven_proto_fs::CALL_HEADER_LEN] =
        request.try_into().map_err(|_| Errno::EPROTO)?;
    let mut scratch = [0u8; 16];
    let count = call(&input, &mut scratch)?;
    if count > scratch.len() {
        return Err(Errno::EPROTO);
    }
    if count > response.len() {
        return Err(Errno::E2BIG);
    }
    response[..count].copy_from_slice(&scratch[..count]);
    Ok(count)
}

/// A FIFO open is a kernel pipe end, not a vfsd proxy: the caller gets the attached handle.
pub(crate) fn is_fifo(stat: Stat) -> bool {
    stat.mode & S_IFMT == S_IFIFO
}

/// The mount that owns an absolute byte path and the path inside it.
///
/// The longest whole-component mount prefix wins; other mounts for a path are ignored. The
/// returned suffix has no leading slash and is empty for a mount root.
pub(crate) fn mount_suffix(
    table: &MountSnapshot,
    path: &[u8],
) -> Result<(MountId, Vec<u8>), Errno> {
    let (id, suffix) = match_mount(table, path)?;
    Ok((id, suffix.to_vec()))
}

/// Lane selection only needs the ID; keep the suffix borrowed.
pub(crate) fn match_mount<'a>(
    table: &MountSnapshot,
    path: &'a [u8],
) -> Result<(MountId, &'a [u8]), Errno> {
    let mut best: Option<(MountId, usize)> = None;
    for mount in table.mounts() {
        let base = mount.path.as_bytes();
        let matches = path == base
            || (path.len() > base.len()
                && path.starts_with(base)
                && (base == b"/" || path[base.len()] == b'/'));
        if matches && best.is_none_or(|(_, length)| base.len() > length) {
            best = Some((mount.id, base.len()));
        }
    }
    let (id, length) = best.ok_or(Errno::ENOENT)?;
    let suffix = if path.len() == length {
        &[][..]
    } else if length == 1 {
        &path[1..]
    } else {
        &path[length + 1..]
    };
    Ok((id, suffix))
}

/// The parent prefix of a mount-relative path; empty for a top-level name.
pub(crate) fn parent_bytes(suffix: &[u8]) -> &[u8] {
    let trimmed = suffix.strip_suffix(b"/").unwrap_or(suffix);
    match trimmed.iter().rposition(|byte| *byte == b'/') {
        Some(index) => &trimmed[..index],
        None => b"",
    }
}

/// Every non-empty directory prefix of a mount-relative path, deepest last.
pub(crate) fn component_prefixes(suffix: &[u8]) -> Vec<&[u8]> {
    let trimmed = suffix.strip_suffix(b"/").unwrap_or(suffix);
    let mut prefixes = Vec::new();
    for (index, byte) in trimmed.iter().enumerate() {
        if *byte == b'/' && index > 0 {
            prefixes.push(&trimmed[..index]);
        }
    }
    if !trimmed.is_empty() {
        prefixes.push(trimmed);
    }
    prefixes
}

/// The path below `root` for an OPEN path that already carries the root prefix.
///
/// The kernel passes the per-process root as a prefix of the open path and its byte length in
/// `Ctx::root_len`. The walker resolves absolute payloads from the root, so the prefix is removed
/// first; a path outside the root cannot be opened.
pub(crate) fn relative_to_root<'a>(root: &str, path: &'a str) -> Result<&'a str, Errno> {
    if root == "/" {
        return Ok(path);
    }
    if path == root {
        return Ok("");
    }
    match path.strip_prefix(root) {
        Some(rest) if rest.starts_with('/') => Ok(rest),
        _ => Err(Errno::ENOENT),
    }
}

#[cfg(test)]
#[path = "route_ut.rs"]
mod tests;
