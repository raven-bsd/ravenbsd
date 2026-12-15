// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Decode retained native records into the log scheme's text view.

use raven_abi::errno::Errno;
use raven_abi::types::klog::{HEADER_LEN, MAX_BODY};
use raven_logd::Ring;

/// Import complete records without changing their diagnostic bodies.
pub fn ingest(ring: &mut Ring, mut data: &[u8]) -> Result<(), Errno> {
    while !data.is_empty() {
        let header = data.get(..HEADER_LEN).ok_or(Errno::EPROTO)?;
        let ns = u64::from_le_bytes(
            header
                .get(..8)
                .ok_or(Errno::EPROTO)?
                .try_into()
                .map_err(|_| Errno::EPROTO)?,
        );
        let size = usize::from(u16::from_le_bytes(
            header
                .get(10..12)
                .ok_or(Errno::EPROTO)?
                .try_into()
                .map_err(|_| Errno::EPROTO)?,
        ));
        if size > MAX_BODY {
            return Err(Errno::EPROTO);
        }
        let end = HEADER_LEN.saturating_add(size);
        let body = data.get(HEADER_LEN..end).ok_or(Errno::EPROTO)?;
        let prefix = alloc::format!("{}.{:03} ", ns / 1_000_000_000, (ns / 1_000_000) % 1000);
        ring.push(prefix.as_bytes());
        ring.push(body);
        if !body.ends_with(b"\n") {
            ring.push(b"\n");
        }
        data = data.get(end..).ok_or(Errno::EPROTO)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "native_ut.rs"]
mod tests;
