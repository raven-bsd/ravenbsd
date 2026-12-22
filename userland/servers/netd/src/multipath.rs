// SPDX-License-Identifier: BSD-3-Clause
//! Control messages for the libc SOL_MPTCP extension. An address announcement
//! is not a negotiated subflow. Report no data paths on a fallback stream.

use raven_abi::errno::Errno;
use raven_mptcp::{Address, Error, Path, PathManager};

pub(super) fn control(
    paths: Option<&mut PathManager>,
    op: u8,
    data: &[u8],
    out: &mut [u8],
) -> Result<usize, Errno> {
    if out.len() < 2 {
        return Err(Errno::E2BIG);
    }
    let result = paths
        .ok_or(Errno::ENOPROTOOPT)
        .and_then(|paths| match (op, data) {
            (12 | 14, [2, id, flags @ 0..=1, 0, a, b, c, d, hi, lo, _, _]) if *id != 0 => {
                let addr = Address::V4([*a, *b, *c, *d]);
                let port = u16::from_be_bytes([*hi, *lo]);
                let mut path = Path::new(*id, addr, (port != 0).then_some(port));
                path.backup = *flags == 1;
                if op == 12 {
                    paths.announce(path).map_err(|error| match error {
                        Error::Duplicate => Errno::EEXIST,
                        _ => Errno::ENOSPC,
                    })?;
                } else {
                    let old = paths.get(*id).ok_or(Errno::ENOENT)?;
                    if old.address != addr || old.port != path.port {
                        return Err(Errno::EINVAL);
                    }
                    paths
                        .set_backup(*id, path.backup)
                        .map_err(|_| Errno::ENOENT)?;
                }
                Ok(&[0u8, 0][..])
            }
            (13, [id]) => {
                paths.remove(*id).map_err(|_| Errno::ENOENT)?;
                Ok(&[0, 0][..])
            }
            (15, []) => Ok(&[8, 0, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0][..]),
            (16, []) => Ok(&[9, 0, 0, 0][..]),
            _ => Err(Errno::EINVAL),
        });
    let error;
    let bytes = match result {
        Ok(bytes) => bytes,
        Err(errno) => {
            let [lo, hi] = errno.0.to_le_bytes();
            error = [6, 0, lo, hi];
            &error
        }
    };
    out.get_mut(..bytes.len())
        .ok_or(Errno::E2BIG)?
        .copy_from_slice(bytes);
    Ok(bytes.len())
}
