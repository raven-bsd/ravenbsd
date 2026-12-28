// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::Errno;
use alloc::vec;
use nanomp3_core::{DecodeError, Decoder, MAX_SAMPLES_PER_FRAME};

type Read<'a> = dyn FnMut(&mut [u8]) -> Result<usize, Errno> + 'a;
type Output<'a> = dyn FnMut(u32, u8, &[u8]) -> Result<(), Errno> + 'a;

fn fill(read: &mut Read<'_>, out: &mut [u8]) -> Result<usize, Errno> {
    let mut done = 0;
    while done < out.len() {
        let n = read(&mut out[done..])?;
        if n == 0 {
            break;
        }
        if n > out.len() - done {
            return Err(Errno::EIO);
        }
        done += n;
    }
    Ok(done)
}

fn exact(read: &mut Read<'_>, out: &mut [u8]) -> Result<(), Errno> {
    if fill(read, out)? != out.len() {
        return Err(Errno::EINVAL);
    }
    Ok(())
}

fn skip(read: &mut Read<'_>, mut len: usize, scratch: &mut [u8]) -> Result<(), Errno> {
    while len > 0 {
        let n = len.min(scratch.len());
        exact(read, &mut scratch[..n])?;
        len -= n;
    }
    Ok(())
}

fn wav(read: &mut Read<'_>, output: &mut Output<'_>, size: u32) -> Result<(), Errno> {
    let mut remaining = size.checked_sub(4).ok_or(Errno::EINVAL)?;
    let mut format = None;
    let mut scratch = vec![0; 4096];
    while remaining >= 8 {
        let mut header = [0; 8];
        exact(read, &mut header)?;
        let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
        remaining = (remaining - 8)
            .checked_sub(len)
            .and_then(|n| n.checked_sub(len & 1))
            .ok_or(Errno::EINVAL)?;
        let mut left = len as usize;
        match &header[..4] {
            b"fmt " if format.is_none() && len >= 16 => {
                exact(read, &mut scratch[..16])?;
                let (rate, channels) = raven_audio_core::wav::pcm_format(&scratch[..16], len)
                    .map_err(|_| Errno::EINVAL)?;
                if channels > 2 {
                    return Err(Errno::EOPNOTSUPP);
                }
                format = Some((rate, channels as u8));
                left -= 16;
            }
            b"data" => {
                let (rate, channels) = format.ok_or(Errno::EINVAL)?;
                if left == 0 || !left.is_multiple_of(usize::from(channels) * 2) {
                    return Err(Errno::EINVAL);
                }
                while left > 0 {
                    let n = left.min(scratch.len());
                    exact(read, &mut scratch[..n])?;
                    output(rate, channels, &scratch[..n])?;
                    left -= n;
                }
                return Ok(());
            }
            _ => {}
        }
        skip(read, left + (len & 1) as usize, &mut scratch)?;
    }
    Err(Errno::EINVAL)
}

/// Decode one file in bounded buffers. Output is interleaved S16LE.
pub fn decode(
    mut read: impl FnMut(&mut [u8]) -> Result<usize, Errno>,
    mut output: impl FnMut(u32, u8, &[u8]) -> Result<(), Errno>,
) -> Result<(), Errno> {
    let mut input = vec![0; 16 * 1024];
    exact(&mut read, &mut input[..10])?;
    if input.starts_with(b"RIFF") {
        exact(&mut read, &mut input[10..12])?;
        if &input[8..12] != b"WAVE" {
            return Err(Errno::EINVAL);
        }
        let size = u32::from_le_bytes([input[4], input[5], input[6], input[7]]);
        return wav(&mut read, &mut output, size);
    }
    let mut len = 10;
    if input.starts_with(b"ID3") {
        let mut size = 0usize;
        for &b in &input[6..10] {
            if b > 127 {
                return Err(Errno::EINVAL);
            }
            size = (size << 7) | usize::from(b);
        }
        skip(&mut read, size, &mut input)?;
        len = 0;
    }
    let mut decoder = Decoder::new();
    let mut pcm = vec![0i16; MAX_SAMPLES_PER_FRAME];
    let mut bytes = vec![0; MAX_SAMPLES_PER_FRAME * 2];
    let mut played = false;
    loop {
        len += fill(&mut read, &mut input[len..])?;
        if len == 0 || (len == 128 && input.starts_with(b"TAG")) {
            break;
        }
        let (used, frame) = decoder.decode(&input[..len], &mut pcm);
        if used == 0 || used > len {
            return Err(Errno::EINVAL);
        }
        input.copy_within(used..len, 0);
        len -= used;
        let info = match frame {
            Ok(info) => info,
            Err(DecodeError::ReservoirUnavailable(_)) if !played => continue,
            Err(_) => return Err(Errno::EINVAL),
        };
        let channels = info.channels.num();
        let n = info.samples_produced * usize::from(channels);
        for (pair, sample) in bytes.chunks_exact_mut(2).zip(&pcm[..n]) {
            pair.copy_from_slice(&sample.to_le_bytes());
        }
        output(info.sample_rate, channels, &bytes[..2 * n])?;
        played = true;
    }
    if played { Ok(()) } else { Err(Errno::EINVAL) }
}
