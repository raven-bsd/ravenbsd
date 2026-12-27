// SPDX-License-Identifier: BSD-3-Clause
//! Pi 4 VideoCore timing property protocol. Wire layout: Raspberry Pi
//! firmware GET_DISPLAY_TIMING / SET_TIMING, 36-byte little-endian payload.
//! Keep the original payload intact for rollback (including VIC and flags).

use super::{Monitor, RESPONSE_BIT, RESPONSE_SUCCESS, Writer, get_u32};

const COUNT: u32 = 0x40013;
const ID: u32 = 0x40016;
const GET: u32 = 0x40017;
const SET: u32 = 0x48017;
const LIMITS: u32 = 0x40018;
const INTERLACE: u32 = 4;
const DOUBLE_CLOCK: u32 = 1 << 10;

fn property<const N: usize>(
    exchange: &mut impl FnMut(&mut [u8]) -> bool,
    tag: u32,
    words: [u32; N],
) -> Option<[u32; N]> {
    let mut buffer = [0; 60];
    let bytes = u32::try_from(N * 4).ok()?;
    let size = bytes + 24;
    let msg = buffer.get_mut(..size as usize)?;
    let mut writer = Writer::new(msg);
    writer.u32(size).ok()?;
    writer.u32(0).ok()?;
    writer.tag(tag, bytes, 0, &words).ok()?;
    writer.u32(0).ok()?;
    if !exchange(msg)
        || get_u32(msg, 0).ok()? != size
        || get_u32(msg, 4).ok()? != RESPONSE_SUCCESS
        || get_u32(msg, 8).ok()? != tag
        || get_u32(msg, 12).ok()? != bytes
        || get_u32(msg, 16).ok()? != RESPONSE_BIT | bytes
        || get_u32(msg, msg.len() - 4).ok()? != 0
    {
        return None;
    }
    let mut result = [0; N];
    for (i, word) in result.iter_mut().enumerate() {
        *word = get_u32(msg, 20 + i * 4).ok()?;
    }
    Some(result)
}

/// One verified firmware timing and the value preceding any switch.
#[derive(Clone, Copy)]
pub struct Signal {
    original: [u32; 9],
    current: [u32; 9],
}

fn read(exchange: &mut impl FnMut(&mut [u8]) -> bool, id: u32) -> Option<[u32; 9]> {
    let mut query = [0; 9];
    query[0] = id;
    let t = property(exchange, GET, query)?;
    let axis =
        |active, start, end, total| 0 < active && active <= start && start < end && end <= total;
    (t[0] & 255 == id
        && t[1] > 0
        && t[1] <= 600_000
        && axis(t[2] & 65535, t[2] >> 16, t[3] & 65535, t[3] >> 16)
        && axis(t[4] >> 16, t[5] & 65535, t[5] >> 16, t[6] & 65535))
    .then_some(t)
}

impl Signal {
    /// Active scanout dimensions.
    pub fn geometry(self) -> (u32, u32) {
        (self.current[2] & 65535, self.current[4] >> 16)
    }

    /// Pixel clock in kHz, horizontal/vertical totals and interlace flag.
    pub fn timing(self) -> (u32, u32, u32, bool) {
        let t = self.current;
        (t[1], t[3] >> 16, t[6] & 65535, t[8] & INTERLACE != 0)
    }

    /// Frame rate from the read-back pixel clock and nonzero totals.
    pub fn frame_millihz(self) -> u64 {
        let (clock, x, y, _) = self.timing();
        let pixels = u64::from(x) * u64::from(y);
        (u64::from(clock) * 1_000_000 + pixels / 2) / pixels
    }

    /// Whether a non-default timing was verified.
    pub fn changed(self) -> bool {
        self.current != self.original
    }

    /// Recheck after the firmware has allocated the framebuffer.
    pub fn verify(self, exchange: &mut impl FnMut(&mut [u8]) -> bool) -> bool {
        read(exchange, self.current[0] & 255) == Some(self.current)
    }

    /// Restore the previous timing if display allocation or verification failed.
    pub fn restore(self, exchange: &mut impl FnMut(&mut [u8]) -> bool) -> Option<Self> {
        let _ = property(exchange, SET, self.original);
        let old = Self {
            current: self.original,
            ..self
        };
        old.verify(exchange).then_some(old)
    }
}

/// Only switch a single HDMI output with an unambiguous preferred EDID
/// descriptor. No synthesized timings, rounding of porches or scaling.
pub fn select(
    exchange: &mut impl FnMut(&mut [u8]) -> bool,
    monitor: Option<&Monitor>,
) -> Option<Signal> {
    if property(exchange, COUNT, [0])? != [1] {
        return None;
    }
    let [id @ (2 | 7)] = property(exchange, ID, [0])? else {
        return None;
    };
    let original = read(exchange, id)?;
    let old = Signal {
        original,
        current: original,
    };
    let Some(display) = monitor.filter(|m| m.preferred) else {
        return Some(old);
    };
    let Some(mode) = display.progressive.as_ref() else {
        return Some(old);
    };
    if (old.geometry() == display.geometry && original[8] & INTERLACE == 0)
        || !mode.even_horizontal()
        || original[8] & DOUBLE_CLOCK != 0
    {
        return Some(old);
    }
    let Some(limits) = property(exchange, LIMITS, [0, 0]) else {
        return Some(old);
    };
    let limit = if id == 2 { limits[0] } else { limits[1] };
    let [w, hp, hf, hs, hb] = mode.horizontal;
    let [h, vp, vf, vs, vb] = mode.vertical;
    let refresh = (mode.refresh_millihz() + 500) / 1000;
    if mode.clock_hz > limit
        || mode.clock_hz < 25_000_000
        || w > 4096
        || h > 2160
        || refresh == 0
        || refresh > u64::from(u16::MAX)
        || hf == 0
        || hb == 0
        || vf == 0
        || vb == 0
    {
        return Some(old);
    }
    let pair = |lo, hi| lo | (hi << 16);
    // Custom timing: no CEA VIC. Preserve RGB range and DVI signalling.
    let flags = (original[8] & 0x300) | hp | (vp << 1);
    let target = [
        id,
        mode.clock_hz / 1000,
        pair(w, w + hf),
        pair(w + hf + hs, w + hf + hs + hb),
        pair(0, h),
        pair(h + vf, h + vf + vs),
        h + vf + vs + vb,
        refresh as u32,
        flags,
    ];
    // SET may return an empty acknowledgement. Read the actual signal even
    // on an error, since firmware may have applied the request.
    let _ = property(exchange, SET, target);
    match read(exchange, id) {
        Some(current) if current == original => Some(old),
        Some(current)
            if current[1..7] == target[1..7] && current[8] & (7 | DOUBLE_CLOCK) == flags & 7 =>
        {
            Some(Signal { original, current })
        }
        _ => old.restore(exchange),
    }
}
