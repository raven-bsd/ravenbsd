// SPDX-License-Identifier: BSD-3-Clause
//! EDID base-block monitor identity and detailed timing, following NetBSD
//! sys/dev/videomode/edid.c. The descriptor describes sink capabilities only.

/// EDID data retained after the mailbox response is reused.
pub struct Monitor {
    /// First detailed timing, for compatibility with the geometry fallback.
    pub geometry: (u32, u32),
    /// True if the EDID explicitly marks the first descriptor preferred.
    pub preferred: bool,
    /// First detailed timing if progressive with separate sync.
    pub progressive: Option<Timing>,
    name: [u8; 17],
}

impl Monitor {
    pub(super) fn new(block: &[u8], d: &[u8], geometry: (u32, u32), index: usize) -> Self {
        let preferred = index == 0 && block[24] & 2 != 0;
        Self {
            geometry,
            preferred,
            progressive: Timing::parse(d, geometry),
            name: filter_name(block).unwrap_or_default(),
        }
    }

    /// Raspberry Pi `[EDID=...]` filter key, if safe to embed literally.
    pub fn name(&self) -> Option<&str> {
        let name = core::str::from_utf8(&self.name)
            .ok()?
            .trim_end_matches('\0');
        (!name.is_empty()).then_some(name)
    }
}

fn filter_name(block: &[u8]) -> Option<[u8; 17]> {
    let id = u16::from_be_bytes([block[8], block[9]]);
    let mut name = [0; 17];
    for (out, shift) in name.iter_mut().zip([10, 5, 0]) {
        let letter = ((id >> shift) & 31) as u8;
        if !(1..=26).contains(&letter) {
            return None;
        }
        *out = b'A' - 1 + letter;
    }
    name[3] = b'-';
    let descriptor = block[54..126]
        .chunks_exact(18)
        .find(|d| d[..5] == [0, 0, 0, 0xfc, 0])?;
    let text = descriptor[5..].split(|b| matches!(b, 0 | b'\n')).next()?;
    let end = text.iter().rposition(|b| *b != b' ')?;
    for (out, &byte) in name[4..].iter_mut().zip(&text[..=end]) {
        *out = match byte {
            b' ' => b'_',
            b'-' | b'_' | b'.' | b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' => byte,
            _ => return None,
        };
    }
    Some(name)
}

/// Axes use Pi firmware order: active, polarity, front porch, sync, back porch.
pub struct Timing {
    /// Horizontal pixels.
    pub horizontal: [u32; 5],
    /// Vertical lines.
    pub vertical: [u32; 5],
    /// EDID clock in Hz, without rounding to an integer refresh rate.
    pub clock_hz: u32,
}

impl Timing {
    fn parse(d: &[u8], (width, height): (u32, u32)) -> Option<Self> {
        // Interlace, stereo, borders and composite sync need different semantics.
        if d[17] & 0xf9 != 0x18 || d[15] != 0 || d[16] != 0 {
            return None;
        }
        let bits = |i: usize| u32::from(d[i]);
        let axis = |active, polarity, blank: u32, front, sync| {
            let back = blank.checked_sub(front)?.checked_sub(sync)?;
            (sync != 0).then_some([active, polarity, front, sync, back])
        };
        Some(Self {
            horizontal: axis(
                width,
                (bits(17) >> 1) & 1,
                bits(3) | ((bits(4) & 15) << 8),
                bits(8) | ((bits(11) & 0xc0) << 2),
                bits(9) | ((bits(11) & 0x30) << 4),
            )?,
            vertical: axis(
                height,
                (bits(17) >> 2) & 1,
                bits(6) | ((bits(7) & 15) << 8),
                (bits(10) >> 4) | ((bits(11) & 12) << 2),
                (bits(10) & 15) | ((bits(11) & 3) << 4),
            )?,
            clock_hz: u32::from(u16::from_le_bytes([d[0], d[1]])) * 10_000,
        })
    }

    /// Pi 4 HDMI processes two pixels per clock. Never round a sink's porches.
    pub fn even_horizontal(&self) -> bool {
        let [active, _, front, sync, back] = self.horizontal;
        (active | front | sync | back) & 1 == 0
    }

    /// Nominal refresh of the descriptor, rounded to the nearest millihertz.
    pub fn refresh_millihz(&self) -> u64 {
        let total =
            |[active, _, front, sync, back]: [u32; 5]| u64::from(active + front + sync + back);
        let pixels = total(self.horizontal) * total(self.vertical);
        (u64::from(self.clock_hz) * 1000 + pixels / 2) / pixels
    }
}
