// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Path resolution of doc 11 section 3.4 (algorithm 5a-5f).
//!
//! [`resolve`] is the lexical helper used to canonicalise the inherited `PWD` value and to test
//! the working-directory cell. A filesystem request uses [`resolve_components`]: it assembles the
//! absolute name but leaves `..` in place, so the server walks the components in order, checks
//! intermediate names and follows symlinks before applying a parent step (FreeBSD `namei`).

use alloc::vec::Vec;

/// Fixed limits used by [`resolve`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// `PATH_MAX`: rejecting input longer than this before parsing.
    pub path_max: usize,
    /// `NAME_MAX`: one component.
    pub component_max: usize,
    /// The largest absolute path the filesystem control wire can carry, excluding the NUL.
    pub transport_max: usize,
}

/// Defaults: public `PATH_MAX` 4096 (including the NUL), `NAME_MAX` 255, and the filesystem
/// wire transport of 4095 path bytes. `open(2)` is still bounded by the smaller S11 `Open`
/// packet; a longer path returns `ENAMETOOLONG` from the kernel. Control calls (`mkdir`,
/// `rename`, `stat`, ...) carry the path in the request buffer and use the full 4095.
pub const DEFAULT_LIMITS: Limits = Limits {
    path_max: 4096,
    component_max: 255,
    transport_max: 4095,
};

/// Why the lexical resolver rejected a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathReason {
    /// An empty path without `AT_EMPTY_PATH`.
    Empty,
    /// The whole path exceeds `PATH_MAX` or the transport limit.
    TooLong,
    /// One component exceeds `NAME_MAX`.
    ComponentTooLong,
    /// The path contains a NUL byte.
    Nul,
    /// A relative path was given with a non-absolute base.
    NotAbsolute,
}

/// A resolved absolute path and the directory requirement of the input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    /// Absolute, lexically normalised path.
    pub abs: Vec<u8>,
    /// The input ended in `/`, `.` or `..`, so the final object must be a directory.
    pub must_be_dir: bool,
}

/// Resolve `path` against the absolute `base`, collapsing `.` and `..` lexically.
///
/// An empty path is `ENOENT` unless `empty_ok` (`AT_EMPTY_PATH`), in which case the base itself is
/// returned. Absolute paths ignore the base. `..` at the root stays at the root, which is the
/// POSIX rule and keeps `/..` a directory.
///
/// This is the lexical working-directory helper (`PWD`). A pathname service must call
/// [`resolve_components`] instead so the filesystem sees `..` and resolves it in order.
pub fn resolve(
    base: &[u8],
    path: &[u8],
    empty_ok: bool,
    limits: &Limits,
) -> Result<Resolved, PathReason> {
    resolve_with(base, path, empty_ok, limits, false)
}

/// Resolve `path` against the absolute `base`, preserving every `..` component.
///
/// The assembled absolute name is handed to the filesystem unchanged (apart from `.` and empty
/// components), so a missing intermediate name is reported before a parent step and a symlink is
/// followed before `..` is applied. `..` at the root is dropped because the root's parent is the
/// root itself.
pub fn resolve_components(
    base: &[u8],
    path: &[u8],
    empty_ok: bool,
    limits: &Limits,
) -> Result<Resolved, PathReason> {
    resolve_with(base, path, empty_ok, limits, true)
}

fn resolve_with(
    base: &[u8],
    path: &[u8],
    empty_ok: bool,
    limits: &Limits,
    preserve_dotdot: bool,
) -> Result<Resolved, PathReason> {
    if path.is_empty() {
        if !empty_ok {
            return Err(PathReason::Empty);
        }
        let abs = normalize_absolute(base, limits, preserve_dotdot)?;
        return Ok(Resolved {
            abs,
            must_be_dir: true,
        });
    }
    if path.len() > limits.path_max {
        return Err(PathReason::TooLong);
    }
    if path.contains(&0) || base.contains(&0) {
        return Err(PathReason::Nul);
    }
    if !base.starts_with(b"/") {
        return Err(PathReason::NotAbsolute);
    }

    let last = last_component(path);
    let must_be_dir = path.ends_with(b"/") || last == b"." || last == b"..";

    // A normalized input can move directly into the descriptor's boxed
    // path without resizing. An absolute name needs no space for the cwd.
    let prefix = if path.starts_with(b"/") {
        0
    } else {
        base.len() + usize::from(!base.ends_with(b"/"))
    };
    let mut absolute = Vec::with_capacity(limits.path_max.min(path.len() + prefix));
    if path.starts_with(b"/") {
        absolute.push(b'/');
    } else {
        absolute.extend_from_slice(base);
        if !absolute.ends_with(b"/") {
            absolute.push(b'/');
        }
    }

    for component in path.split(|&byte| byte == b'/') {
        match component {
            b"" | b"." => {}
            b".." if preserve_dotdot => {
                // The root's parent is the root. Leave every other `..` for the filesystem:
                // the preceding component may not exist, or may be a symbolic link whose
                // target decides the real parent directory.
                if absolute.len() > 1 {
                    if !absolute.ends_with(b"/") {
                        absolute.push(b'/');
                    }
                    absolute.extend_from_slice(b"..");
                }
            }
            b".." => {
                if absolute.len() > 1 {
                    if absolute.ends_with(b"/") {
                        absolute.pop();
                    }
                    while let Some(byte) = absolute.pop() {
                        if byte == b'/' {
                            break;
                        }
                    }
                    if absolute.len() > 1 && absolute.ends_with(b"/") {
                        absolute.pop();
                    }
                    if absolute.is_empty() {
                        absolute.push(b'/');
                    }
                }
            }
            _ => {
                if component.len() > limits.component_max {
                    return Err(PathReason::ComponentTooLong);
                }
                if absolute.len() > 1 && !absolute.ends_with(b"/") {
                    absolute.push(b'/');
                }
                absolute.extend_from_slice(component);
            }
        }
    }
    if absolute.is_empty() {
        absolute.push(b'/');
    }
    while absolute.len() > 1 && absolute.ends_with(b"/") {
        absolute.pop();
    }
    if absolute.len() > limits.path_max || absolute.len() > limits.transport_max {
        return Err(PathReason::TooLong);
    }
    Ok(Resolved {
        abs: absolute,
        must_be_dir,
    })
}

fn normalize_absolute(
    base: &[u8],
    limits: &Limits,
    preserve_dotdot: bool,
) -> Result<Vec<u8>, PathReason> {
    let resolved = resolve_with(b"/", base, false, limits, preserve_dotdot)?;
    if resolved.abs.len() > limits.transport_max {
        return Err(PathReason::TooLong);
    }
    Ok(resolved.abs)
}

fn last_component(path: &[u8]) -> &[u8] {
    match path.rsplit(|&byte| byte == b'/').next() {
        Some(last) => last,
        None => path,
    }
}

/// Prefix a resolved absolute path with `file:` exactly once (A-sys-7).
pub fn file_path(abs: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(abs.len() + 5);
    out.extend_from_slice(b"file:");
    out.extend_from_slice(abs);
    out
}
