// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `innetgr(3)`: local netgroup membership.
//!
//! The lookup is a Rust port of the local-file path of
//! `freebsd:lib/libc/gen/getnetgrent.c` @
//! 133344405f532bd54ff3629a77d4c4e062f01fdb (BSD-3-Clause): the same
//! first-token group name, the same `(host,user,domain)` triples, recursive
//! group references, `\` line continuation, `#` comment lines and the same
//! "a missing query or a missing triple field matches" rule.  NIS is not a
//! Raven service, so the NSS/YP source path is not ported; `/etc/netgroup` is
//! the only source.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::ffi::c_char;

/// `O_RDONLY`.
const O_RDONLY: core::ffi::c_int = 0;
/// Upper bound on the database read (1 MiB).
const MAX_DATABASE: usize = 1024 * 1024;

/// One `(host,user,domain)` triple; an empty field is `None` and matches any query.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Triple {
    pub(crate) host: Option<Vec<u8>>,
    pub(crate) user: Option<Vec<u8>>,
    pub(crate) domain: Option<Vec<u8>>,
}

/// One member of a group: a triple or a reference to another group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Member {
    /// A literal membership triple.
    Triple(Triple),
    /// A nested group name.
    Group(Vec<u8>),
}

/// The netgroup database parsed from `/etc/netgroup`.
pub(crate) type Groups = BTreeMap<Vec<u8>, Vec<Member>>;

/// The query values; `None` matches any field.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Query<'a> {
    pub(crate) host: Option<&'a [u8]>,
    pub(crate) user: Option<&'a [u8]>,
    pub(crate) domain: Option<&'a [u8]>,
}

/// Split the file into logical lines, joining `\` continuations.
fn logical_lines(text: &[u8]) -> Vec<Vec<u8>> {
    let mut lines = Vec::new();
    let mut current = Vec::new();
    let mut continued = false;
    for raw in text.split(|byte| *byte == b'\n') {
        let mut line = raw.to_vec();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        if let Some(last) = line.last().copied()
            && last == b'\\'
        {
            line.pop();
            current.extend_from_slice(&line);
            continued = true;
            continue;
        }
        current.extend_from_slice(&line);
        lines.push(core::mem::take(&mut current));
        continued = false;
    }
    if continued || !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// Parse one triple body (the bytes between the parentheses).
fn parse_triple(body: &[u8]) -> Triple {
    let mut triple = Triple::default();
    let mut fields = body.split(|byte| *byte == b',');
    let mut assign = |slot: &mut Option<Vec<u8>>| {
        if let Some(field) = fields.next() {
            let field = trim(field);
            if !field.is_empty() {
                *slot = Some(field.to_vec());
            }
        }
    };
    assign(&mut triple.host);
    assign(&mut triple.user);
    assign(&mut triple.domain);
    triple
}

/// Trim leading and trailing spaces and tabs.
fn trim(mut value: &[u8]) -> &[u8] {
    while value.first() == Some(&b' ') || value.first() == Some(&b'\t') {
        value = value.get(1..).unwrap_or(&[]);
    }
    while value.last() == Some(&b' ') || value.last() == Some(&b'\t') {
        value = value.get(..value.len().saturating_sub(1)).unwrap_or(&[]);
    }
    value
}

/// Parse the netgroup text.
pub(crate) fn parse(text: &[u8]) -> Groups {
    let mut groups: Groups = BTreeMap::new();
    for line in logical_lines(text) {
        let trimmed = line.strip_prefix(b"#").is_some();
        if trimmed {
            continue;
        }
        let mut at = 0usize;
        while line.get(at) == Some(&b' ') || line.get(at) == Some(&b'\t') {
            at = at.saturating_add(1);
        }
        let name_start = at;
        while let Some(byte) = line.get(at)
            && *byte != b' '
            && *byte != b'\t'
        {
            at = at.saturating_add(1);
        }
        let name = line.get(name_start..at).unwrap_or(&[]);
        if name.is_empty() {
            continue;
        }
        let mut members = Vec::new();
        let rest = line.get(at..).unwrap_or(&[]);
        let mut index = 0usize;
        while index < rest.len() {
            match rest.get(index) {
                Some(b' ') | Some(b'\t') | Some(b',') => {
                    index = index.saturating_add(1);
                    continue;
                }
                Some(b'(') => {
                    let body_start = index.saturating_add(1);
                    let mut end = body_start;
                    while let Some(byte) = rest.get(end) {
                        if *byte == b')' {
                            break;
                        }
                        end = end.saturating_add(1);
                    }
                    let body = rest.get(body_start..end).unwrap_or(&[]);
                    members.push(Member::Triple(parse_triple(body)));
                    index = end.saturating_add(1);
                }
                _ => {
                    let start = index;
                    while let Some(byte) = rest.get(index)
                        && *byte != b' '
                        && *byte != b'\t'
                        && *byte != b','
                    {
                        index = index.saturating_add(1);
                    }
                    let reference = rest.get(start..index).unwrap_or(&[]);
                    if !reference.is_empty() {
                        members.push(Member::Group(reference.to_vec()));
                    }
                }
            }
        }
        let entry = groups.entry(name.to_vec()).or_default();
        entry.extend(members);
    }
    groups
}

/// Whether a triple matches the query.
fn triple_matches(triple: &Triple, query: &Query<'_>) -> bool {
    matches_field(query.host, triple.host.as_deref())
        && matches_field(query.user, triple.user.as_deref())
        && matches_field(query.domain, triple.domain.as_deref())
}

/// The donor rule: a missing query value or a missing record field matches.
fn matches_field(query: Option<&[u8]>, value: Option<&[u8]>) -> bool {
    match (query, value) {
        (None, _) | (_, None) => true,
        (Some(query), Some(value)) => query == value,
    }
}

/// Walk one group, guarding against reference cycles.
fn group_matches(
    groups: &Groups,
    name: &[u8],
    query: &Query<'_>,
    visited: &mut Vec<Vec<u8>>,
    depth: usize,
) -> bool {
    if depth > groups.len() || visited.iter().any(|seen| seen == name) {
        return false;
    }
    let Some(members) = groups.get(name) else {
        return false;
    };
    visited.push(name.to_vec());
    for member in members {
        match member {
            Member::Triple(triple) => {
                if triple_matches(triple, query) {
                    return true;
                }
            }
            Member::Group(reference) => {
                if group_matches(groups, reference, query, visited, depth.saturating_add(1)) {
                    return true;
                }
            }
        }
    }
    false
}

/// Look up membership in already-parsed text.
pub(crate) fn lookup(text: &[u8], group: &[u8], query: Query<'_>) -> bool {
    if group.is_empty() {
        return false;
    }
    let groups = parse(text);
    let mut visited = Vec::new();
    group_matches(&groups, group, &query, &mut visited, 0)
}

/// Read `/etc/netgroup`.
fn read_database() -> Option<Vec<u8>> {
    let path = b"/etc/netgroup\0";
    // SAFETY: `path` is a NUL-terminated literal and the mode is not needed.
    let fd = unsafe { super::open(path.as_ptr().cast::<c_char>(), O_RDONLY) };
    if fd < 0 {
        return None;
    }
    let mut data = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        // SAFETY: `chunk` is a live writable buffer.
        let count = unsafe {
            super::read(
                fd,
                chunk.as_mut_ptr().cast::<core::ffi::c_void>(),
                chunk.len(),
            )
        };
        if count <= 0 {
            break;
        }
        let count = usize::try_from(count).unwrap_or(0).min(chunk.len());
        data.extend_from_slice(chunk.get(..count).unwrap_or(&[]));
        if data.len() > MAX_DATABASE {
            break;
        }
    }
    // SAFETY: `fd` is the descriptor opened above.
    unsafe { super::close(fd) };
    Some(data)
}

/// `innetgr(group, host, user, domain)`.
///
/// # Safety
/// Every non-null pointer is a NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn innetgr(
    group: *const c_char,
    host: *const c_char,
    user: *const c_char,
    domain: *const c_char,
) -> core::ffi::c_int {
    if group.is_null() {
        return 0;
    }
    // SAFETY: the caller supplies NUL-terminated strings.
    let group = unsafe { crate::ffi::cstr::slice(group) };
    if group.is_empty() {
        return 0;
    }
    let host = if host.is_null() {
        None
    } else {
        // SAFETY: the caller supplies a NUL-terminated string.
        Some(unsafe { crate::ffi::cstr::slice(host) })
    };
    let user = if user.is_null() {
        None
    } else {
        // SAFETY: the caller supplies a NUL-terminated string.
        Some(unsafe { crate::ffi::cstr::slice(user) })
    };
    let domain = if domain.is_null() {
        None
    } else {
        // SAFETY: the caller supplies a NUL-terminated string.
        Some(unsafe { crate::ffi::cstr::slice(domain) })
    };
    let Some(text) = read_database() else {
        return 0;
    };
    let query = Query { host, user, domain };
    if lookup(&text, group, query) { 1 } else { 0 }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
#[path = "innetgr_ut.rs"]
mod tests;
