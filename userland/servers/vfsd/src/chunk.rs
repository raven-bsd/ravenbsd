// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Bounded chunk loop for the vfsd proxy.

/// The largest staging window one provider request may cover.
///
/// The kernel capture cap is 4 MiB (`kernel/src/ipc/protocol.rs::MAX_TRANSFER`); a regular-file
/// proxy uses one window of the requested length up to that bound.
#[allow(dead_code)] // the proxy caller is target-only; the host build omits it
pub(crate) const MAX_WINDOW: usize = 4 * 1024 * 1024;

/// Staging window for one requested transfer: the requested length, capped at [`MAX_WINDOW`].
#[allow(dead_code)] // the proxy caller is target-only; the host build omits it
pub(crate) fn window_len(requested: usize) -> usize {
    requested.min(MAX_WINDOW)
}

/// Bound non-regular providers to 64 KiB without allocating a full
/// window for short requests. The transfer granularity stays unchanged.
#[allow(dead_code)]
pub(crate) fn proxy_window(requested: usize, regular: bool) -> usize {
    if regular {
        window_len(requested)
    } else {
        requested.min(64 * 1024)
    }
}

/// Page size used by the kernel capture window.
const PAGE: usize = 4096;

/// Bytes to skip inside an oversized staging allocation so the window starts page-aligned.
///
/// A heap allocation only guarantees its `Layout` alignment; the capture window rejects a span
/// whose page-rounded length including displacement exceeds [`MAX_WINDOW`], so the proxy windows
/// the bytes it owns explicitly.
#[allow(dead_code)] // the proxy caller is target-only; the host build omits it
pub(crate) fn alignment_offset(address: usize) -> usize {
    (PAGE - (address & (PAGE - 1))) & (PAGE - 1)
}

/// Failure while copying through a chunk callback.
#[allow(dead_code)] // the proxy caller is target-only; the host build omits it
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ChunkError<E> {
    /// The callback failed before any byte was committed.
    Io(E),
    /// The callback reported more bytes than the slice it was given.
    Overrun,
}

/// Copy `out.len()` bytes through `scratch` using `read(done, slice)`.
///
/// The callback receives the number of bytes already copied and a slice no larger than `scratch`;
/// it returns the bytes written into that slice. A short read ends the copy, matching a file EOF or
/// a target that cannot fill the requested chunk. An error after a positive prefix returns that
/// prefix, matching FreeBSD `dofileread`; only a zero-progress error is reported.
#[allow(dead_code)] // the proxy caller is target-only; the host build omits it
pub(crate) fn copy_chunks<E>(
    out: &mut [u8],
    scratch: &mut [u8],
    mut read: impl FnMut(usize, &mut [u8]) -> Result<usize, E>,
) -> Result<usize, ChunkError<E>> {
    let mut done = 0usize;
    while done < out.len() {
        debug_assert!(!scratch.is_empty());
        let capacity = (out.len() - done).min(scratch.len());
        let got = match read(done, &mut scratch[..capacity]) {
            Ok(got) => got,
            Err(error) => {
                return if done == 0 {
                    Err(ChunkError::Io(error))
                } else {
                    Ok(done)
                };
            }
        };
        if got > capacity {
            return Err(ChunkError::Overrun);
        }
        out[done..done + got].copy_from_slice(&scratch[..got]);
        done += got;
        if got < capacity {
            break;
        }
    }
    Ok(done)
}

/// Copy `input` through `scratch` using `write(done, slice)`.
///
/// The callback receives the bytes already written and its slice. A short write ends the copy; an
/// error after a positive prefix returns that prefix (FreeBSD `dofilewrite`).
#[allow(dead_code)] // the proxy caller is target-only; the host build omits it
pub(crate) fn copy_write_chunks<E>(
    input: &[u8],
    scratch: &mut [u8],
    mut write: impl FnMut(usize, &[u8]) -> Result<usize, E>,
) -> Result<usize, ChunkError<E>> {
    let mut done = 0usize;
    while done < input.len() {
        debug_assert!(!scratch.is_empty());
        let capacity = (input.len() - done).min(scratch.len());
        scratch[..capacity].copy_from_slice(&input[done..done + capacity]);
        let got = match write(done, &scratch[..capacity]) {
            Ok(got) => got,
            Err(error) => {
                return if done == 0 {
                    Err(ChunkError::Io(error))
                } else {
                    Ok(done)
                };
            }
        };
        if got > capacity {
            return Err(ChunkError::Overrun);
        }
        done += got;
        if got < capacity {
            break;
        }
    }
    Ok(done)
}

#[cfg(test)]
#[path = "chunk_ut.rs"]
mod tests;
