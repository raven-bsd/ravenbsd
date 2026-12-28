// SPDX-License-Identifier: BSD-3-Clause
//! Allocation-free EDID and display policy. Descriptor fields follow NetBSD
//! sys/dev/videomode/edid.c. Only explicit progressive separate-sync timings
//! can be programmed; dimensions alone never authorize a mode switch.

/// Drivers supply hardware constraints and own programming and rollback.
pub trait DisplayDriver {
    /// Driver-specific result, including any verification failure.
    type Output;
    /// Whether this exact timing can be generated without rounding.
    fn supports(&self, timing: &Timing) -> bool;
    /// Apply one selected timing.
    fn program(&mut self, timing: Timing) -> Self::Output;
}

/// Common encoder limits. Drivers can additionally test PLL or link constraints.
pub struct Capabilities {
    /// Inclusive pixel clock range.
    pub clock_hz: core::ops::RangeInclusive<u32>,
    /// Maximum active pixels per line.
    pub max_width: u32,
    /// Maximum active lines per frame.
    pub max_height: u32,
    /// Pixel granularity for the active region, both porches and sync.
    pub horizontal_step: u32,
}

impl Capabilities {
    /// Match exact advertised values; never round a timing to make it fit.
    pub fn supports(&self, mode: &Timing) -> bool {
        let [w, _, front, sync, back] = mode.horizontal;
        self.clock_hz.contains(&mode.clock_hz)
            && w <= self.max_width
            && mode.vertical[0] <= self.max_height
            && self.horizontal_step != 0
            && [w, front, sync, back]
                .into_iter()
                .all(|n| n.is_multiple_of(self.horizontal_step))
    }
}

/// Require two consecutive observations before reporting a hotplug event.
pub struct Changes {
    active: Option<Monitor>,
    previous: Option<Monitor>,
}

impl Changes {
    /// Start with the monitor used during initialization.
    pub fn new(active: Option<Monitor>) -> Self {
        Self {
            active,
            previous: active,
        }
    }

    /// Includes disconnects and timing changes at the same active resolution.
    pub fn observe(&mut self, sample: Option<Monitor>) -> bool {
        let changed = self.previous == sample && self.active != sample;
        self.previous = sample;
        if changed {
            self.active = sample;
        }
        changed
    }
}

fn checked_block(bytes: &[u8]) -> Option<&[u8; 128]> {
    let b: &[u8; 128] = bytes.try_into().ok()?;
    (b.iter().fold(0u8, |sum, x| sum.wrapping_add(*x)) == 0).then_some(b)
}

fn geometry(d: &[u8]) -> Option<(u32, u32)> {
    let w = u32::from(d[2]) | (u32::from(d[4] & 0xf0) << 4);
    let h = u32::from(d[5]) | (u32::from(d[7] & 0xf0) << 4);
    ((d[0] | d[1]) != 0 && w != 0 && h != 0).then_some((w, h))
}

/// Owned base block and one optional CTA extension for early boot.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Monitor {
    /// First detailed timing, for compatibility with the geometry fallback.
    pub geometry: (u32, u32),
    /// True if the EDID explicitly marks the first descriptor preferred.
    pub preferred: bool,
    /// First detailed timing if progressive with separate sync.
    pub progressive: Option<Timing>,
    base: [u8; 128],
    cta: Option<[u8; 128]>,
    name: [u8; 17],
}

impl Monitor {
    /// Validate an EDID 1.x base block. Allow an extension-only display.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let block = checked_block(bytes)?;
        if block[..8] != [0, 255, 255, 255, 255, 255, 255, 0] || block[18] != 1 || block[19] > 4 {
            return None;
        }
        let first = block[54..126]
            .chunks_exact(18)
            .enumerate()
            .find_map(|(i, d)| geometry(d).map(|g| (i, d, g)));
        if first.is_none() && block[126] == 0 {
            return None;
        }
        Some(Self {
            base: *block,
            cta: None,
            geometry: first.map_or((0, 0), |(_, _, g)| g),
            preferred: first.is_some_and(|(i, _, _)| i == 0 && block[24] & 2 != 0),
            progressive: first.and_then(|(_, d, g)| Timing::parse(d, g)),
            name: filter_name(block).unwrap_or_default(),
        })
    }

    /// Number of extension blocks advertised by the base.
    pub fn extensions(&self) -> u8 {
        self.base[126]
    }

    /// Physical image size. EDID 1.4 may encode aspect alone when one
    /// centimetre field is zero. Prefer a preferred DTD's millimetres,
    /// allowing for rounding in the coarser base fields.
    pub fn physical_mm(&self) -> Option<(u32, u32)> {
        let b = &self.base;
        let cm = (b[21] != 0 && b[22] != 0).then(|| (u32::from(b[21]) * 10, u32::from(b[22]) * 10));
        if !self.preferred || self.progressive.is_none() {
            return cm;
        }
        let w = u32::from(b[66]) | (u32::from(b[68] & 0xf0) << 4);
        let h = u32::from(b[67]) | (u32::from(b[68] & 15) << 8);
        if w == 0 || h == 0 {
            return cm;
        }
        if cm.is_some_and(|(x, y)| x.abs_diff(w) > 10 || y.abs_diff(h) > 10) {
            return None;
        }
        Some((w, h))
    }

    /// Ignore malformed or unsupported extensions without losing the base.
    pub fn add_cta(&mut self, bytes: &[u8]) -> bool {
        let Some(b) = checked_block(bytes) else {
            return false;
        };
        let start = usize::from(b[2]);
        if self.extensions() == 0
            || b[0] != 2
            || b[1] < 3
            || !(4..=109).contains(&start)
            || usize::from(b[3] & 15) > (127 - start) / 18
        {
            return false;
        }
        let mut i = 4;
        while i < start {
            i += 1 + usize::from(b[i] & 31);
        }
        if i != start {
            return false;
        }
        self.cta = Some(*b);
        true
    }

    /// Prefer the base preferred mode, then CTA native modes, then the
    /// remaining supported DTDs in advertised order.
    pub fn select(&self, driver: &impl DisplayDriver) -> Option<Timing> {
        let mut best = None;
        let mut candidate = |d: &[u8], rank: u8| {
            if let Some(t) = geometry(d).and_then(|g| Timing::parse(d, g))
                && driver.supports(&t)
                && best.is_none_or(|(r, _)| rank < r)
            {
                best = Some((rank, t));
            }
        };
        for (i, d) in self.base[54..126].chunks_exact(18).enumerate() {
            candidate(d, if i == 0 && self.preferred { 0 } else { 2 });
        }
        if let Some(b) = &self.cta {
            for (i, d) in b[usize::from(b[2])..127].chunks_exact(18).enumerate() {
                candidate(d, if i < usize::from(b[3] & 15) { 1 } else { 2 });
            }
        }
        best.map(|(_, t)| t)
    }

    /// Leave the device untouched if no complete supported mode exists.
    pub fn configure<D: DisplayDriver>(&self, driver: &mut D) -> Option<D::Output> {
        self.select(driver).map(|t| driver.program(t))
    }

    /// Manufacturer and display name for diagnostic output only.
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

/// Each axis contains active, polarity, front porch, sync and back porch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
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
            (front != 0 && sync != 0 && back != 0).then_some([active, polarity, front, sync, back])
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

    fn edges([active, _, front, sync, back]: [u32; 5]) -> (u32, u32, u32) {
        let start = active.saturating_add(front);
        let end = start.saturating_add(sync);
        (start, end, end.saturating_add(back))
    }

    /// Horizontal sync start, sync end and total pixels.
    pub fn horizontal_edges(&self) -> (u32, u32, u32) {
        Self::edges(self.horizontal)
    }

    /// Vertical sync start, sync end and total lines.
    pub fn vertical_edges(&self) -> (u32, u32, u32) {
        Self::edges(self.vertical)
    }

    /// Test a two-pixel clock constraint without rounding any porches.
    pub fn even_horizontal(&self) -> bool {
        let [active, _, front, sync, back] = self.horizontal;
        (active | front | sync | back) & 1 == 0
    }

    /// Nominal refresh of the descriptor, rounded to the nearest millihertz.
    pub fn refresh_millihz(&self) -> u64 {
        let pixels = u64::from(self.horizontal_edges().2) * u64::from(self.vertical_edges().2);
        (u64::from(self.clock_hz) * 1000 + pixels / 2)
            .checked_div(pixels)
            .unwrap_or(0)
    }
}
