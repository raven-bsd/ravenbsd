// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Application payload measurement at the socket protocol boundary.

use raven_proto_net::{Response, SocketRequest};

/// Extract application bytes from a successful typed socket read or write.
///
/// The byte count returned by the scheme also includes the protocol header; the monitor
/// charges only the validated payload, with short transfers charged at their actual length.
pub fn typed_payload(request: &[u8], reply: &[u8]) -> Option<(usize, usize)> {
    match SocketRequest::decode(request).ok()? {
        SocketRequest::Read { len: requested } => [11, 17].into_iter().find_map(|header| {
            let Response::Read { len, .. } = Response::decode(reply.get(..header)?).ok()? else {
                return None;
            };
            (len <= requested && header + len as usize == reply.len()).then_some((len as usize, 0))
        }),
        SocketRequest::Write { data, .. } => {
            let Response::Write { len } = Response::decode(reply).ok()? else {
                return None;
            };
            (len as usize <= data.len()).then_some((0, len as usize))
        }
        _ => None,
    }
}

#[cfg(test)]
#[path = "account_ut.rs"]
mod tests;
