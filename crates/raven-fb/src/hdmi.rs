// SPDX-License-Identifier: BSD-3-Clause
//! Pi 4 VideoCore timing property protocol. Wire layout: Raspberry Pi
//! firmware GET_DISPLAY_TIMING / SET_TIMING, 36-byte little-endian payload.
//! Keep the original payload intact for rollback (including VIC and flags).

use super::super::display::{Capabilities, DisplayDriver, Timing};
use super::{Monitor, RESPONSE_BIT, RESPONSE_SUCCESS, Writer, get_u32};

const COUNT: u32 = 0x40013;
const ID: u32 = 0x40016;
const GET: u32 = 0x40017;
const SET: u32 = 0x48017;
const LIMITS: u32 = 0x40018;
const INTERLACE: u32 = 4;
const DOUBLE_CLOCK: u32 = 1 << 10;

/// Trace each single-tag transaction, including ignored tags and failed
/// transports. Keep periodic EDID polling outside this adapter.
pub fn traced(
    mut exchange: impl FnMut(&mut [u8]) -> bool,
    mut log: impl FnMut(core::fmt::Arguments<'_>),
) -> impl FnMut(&mut [u8]) -> bool {
    move |msg| {
        let word = |data: &[u8], offset| get_u32(data, offset).unwrap_or_default();
        let op = match word(msg, 8) {
            COUNT => "GET_NUM_DISPLAYS",
            ID => "GET_DISPLAY_ID",
            GET => "GET_DISPLAY_TIMING",
            SET => "SET_TIMING",
            LIMITS => "GET_DISPLAY_CFG",
            0x10006 => "GET_VC_MEMORY",
            _ => "unknown",
        };
        let arg = word(msg, 20);
        if word(msg, 8) == SET {
            log(format_args!(
                "SET_TIMING id={} clock_khz={} raster={}x{}",
                arg & 255,
                word(msg, 24),
                word(msg, 28) & 65535,
                word(msg, 36) >> 16
            ));
        }
        let ok = exchange(msg);
        if ok {
            log(format_args!(
                "{op} arg={arg:x} status={:08x} response={:08x} data={},{}",
                word(msg, 4),
                word(msg, 16),
                word(msg, 20),
                word(msg, 24)
            ));
            if word(msg, 8) == GET && word(msg, 24) != 0 {
                log(format_args!(
                    "timing h={:08x}/{:08x} v={:08x}/{:08x}/{:08x} flags={:x}",
                    word(msg, 28),
                    word(msg, 32),
                    word(msg, 36),
                    word(msg, 40),
                    word(msg, 44),
                    word(msg, 52)
                ));
            }
        } else {
            log(format_args!("{op} transport failed"));
        }
        ok
    }
}

/// Firmware-reserved SDRAM from GET_VC_MEMORY, in ARM physical addresses.
pub fn video_memory(exchange: &mut impl FnMut(&mut [u8]) -> bool) -> Option<(u64, u64)> {
    let [base, len] = property(exchange, 0x10006, [0, 0])?;
    let end = base.checked_add(len)?;
    (base != 0 && len != 0 && (base | len) & 4095 == 0 && end <= super::VCBUS_SDRAM_WINDOW)
        .then_some((u64::from(base), u64::from(len)))
}

fn property<const N: usize>(
    exchange: &mut impl FnMut(&mut [u8]) -> bool,
    tag: u32,
    words: [u32; N],
) -> Option<[u32; N]> {
    transaction(exchange, tag, words).map(|(data, _)| data)
}

// Keep list completion distinct from a tag acknowledgement. FKMS sends
// SET_TIMING via rpi_firmware_property_list, which checks list status only.
fn transaction<const N: usize>(
    exchange: &mut impl FnMut(&mut [u8]) -> bool,
    tag: u32,
    words: [u32; N],
) -> Option<([u32; N], bool)> {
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
        || get_u32(msg, msg.len() - 4).ok()? != 0
    {
        return None;
    }
    let response = get_u32(msg, 16).ok()?;
    // Newer firmware advertises a longer display configuration. Only read
    // the two clock limits that fit our requested prefix.
    if response != RESPONSE_BIT | bytes
        && !(tag == LIMITS && response == RESPONSE_BIT | 16)
        && !(tag == SET && matches!(response, 0 | RESPONSE_BIT))
    {
        return None;
    }
    let mut result = [0; N];
    for (i, word) in result.iter_mut().enumerate() {
        *word = get_u32(msg, 20 + i * 4).ok()?;
    }
    Some((result, response != 0))
}

/// Firmware timing, with readback evidence kept separate from a SET acknowledgement.
#[derive(Clone, Copy)]
pub struct Signal {
    original: Option<[u32; 9]>,
    current: [u32; 9],
    verified: bool,
}

// An unsupported query or zeroed timing is distinct from a contradictory signal.
fn read(exchange: &mut impl FnMut(&mut [u8]) -> bool, id: u32) -> Result<Option<[u32; 9]>, ()> {
    read_status(exchange, id).map(|(timing, _)| timing)
}

// The second value distinguishes a valid zero-clock reply from an ignored GET.
fn read_status(
    exchange: &mut impl FnMut(&mut [u8]) -> bool,
    id: u32,
) -> Result<(Option<[u32; 9]>, bool), ()> {
    let mut query = [0; 9];
    query[0] = id;
    let Some(t) = property(exchange, GET, query) else {
        return Ok((None, false));
    };
    // vc4_fkms_get_fw_mode uses a zero clock as the no-mode sentinel.
    // Display/VIC and flags may still be populated.
    if t[1] == 0 {
        return Ok((None, t[0] & 255 == id));
    }
    let axis =
        |active, start, end, total| 0 < active && active <= start && start < end && end <= total;
    (t[0] & 255 == id
        && t[1] <= 600_000
        && axis(t[2] & 65535, t[2] >> 16, t[3] & 65535, t[3] >> 16)
        && axis(t[4] >> 16, t[5] & 65535, t[5] >> 16, t[6] & 65535))
    .then_some((Some(t), true))
    .ok_or(())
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

    /// Whether the requested or observed timing differs from boot.
    pub fn changed(self) -> bool {
        Some(self.current) != self.original
    }

    /// False when the requested timing has no confirming readback.
    pub fn verified(self) -> bool {
        self.verified
    }

    /// Check the exact saved firmware record.
    pub fn verify(self, exchange: &mut impl FnMut(&mut [u8]) -> bool) -> bool {
        read(exchange, self.current[0] & 255) == Ok(Some(self.current))
    }

    /// Retry an unavailable readback after allocation. A missing reply
    /// cannot establish native output or supersede earlier verified timing.
    pub fn after_allocation(self, exchange: &mut impl FnMut(&mut [u8]) -> bool) -> Option<Self> {
        match read(exchange, self.current[0] & 255) {
            Ok(Some(current)) if same_timing(&current, &self.current) => Some(Self {
                current,
                verified: true,
                ..self
            }),
            Ok(None) if !self.verified => Some(self),
            _ => None,
        }
    }

    /// Restore the previous timing if display allocation or verification failed.
    pub fn restore(self, exchange: &mut impl FnMut(&mut [u8]) -> bool) -> Option<Self> {
        let original = self.original?;
        let _ = property(exchange, SET, original);
        let old = Self {
            current: original,
            verified: true,
            ..self
        };
        old.verify(exchange).then_some(old)
    }
}

// Firmware may fill in VIC and rounded refresh metadata on readback.
fn same_timing(t: &[u32; 9], target: &[u32; 9]) -> bool {
    t[1..7] == target[1..7] && (t[8] ^ target[8]) & (7 | DOUBLE_CLOCK) == 0
}

/// Probe a single HDMI pipeline. The mailbox interface is the Pi firmware
/// ABI documented by Raspberry Pi's vc4_firmware_kms.c (set_timings).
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
    let original = read(exchange, id).ok()?;
    let old = original.map(|current| Signal {
        original,
        current,
        verified: true,
    });
    let Some(display) = monitor else { return old };
    if original.is_some_and(|t| t[8] & DOUBLE_CLOCK != 0) {
        return old;
    }
    // Older firmware may omit the per-port limit. Stay within single-link
    // DVI bandwidth in that case, never overriding a smaller advertised cap.
    let limit = property(exchange, LIMITS, [0, 0])
        .map(|limits| if id == 2 { limits[0] } else { limits[1] })
        .filter(|&hz| hz != 0)
        .unwrap_or(165_000_000);
    display
        .configure(&mut VideoCore {
            exchange,
            id,
            original,
            limit,
        })
        .unwrap_or(old)
}

struct VideoCore<'a, F> {
    exchange: &'a mut F,
    id: u32,
    original: Option<[u32; 9]>,
    limit: u32,
}

impl<F: FnMut(&mut [u8]) -> bool> DisplayDriver for VideoCore<'_, F> {
    type Output = Option<Signal>;

    fn supports(&self, mode: &Timing) -> bool {
        let refresh = (mode.refresh_millihz() + 500) / 1000;
        let caps = Capabilities {
            clock_hz: 25_000_000..=self.limit.min(600_000_000),
            max_width: 4096,
            max_height: 2160,
            horizontal_step: 2,
        };
        caps.supports(mode) && (1..=u64::from(u16::MAX)).contains(&refresh)
    }

    fn program(&mut self, mode: Timing) -> Self::Output {
        let id = self.id;
        let original = self.original;
        let exchange = &mut self.exchange;
        let [w, hp, ..] = mode.horizontal;
        let [h, vp, ..] = mode.vertical;
        let (hs, he, ht) = mode.horizontal_edges();
        let (vs, ve, vt) = mode.vertical_edges();
        let refresh = (mode.refresh_millihz() + 500) / 1000;
        let pair = |lo, hi| lo | (hi << 16);
        // Custom timing: no CEA VIC. Preserve RGB range and DVI signalling.
        let flags = original.map_or(0, |t| t[8] & 0x300) | hp | (vp << 1);
        let target = [
            id,
            mode.clock_hz / 1000,
            pair(w, hs),
            pair(he, ht),
            pair(0, h),
            pair(vs, ve),
            vt,
            refresh as u32,
            flags,
        ];
        // SET may return an empty acknowledgement. Read the actual signal even
        // on an error, since firmware may have applied the request.
        let matches = |t: &[u32; 9]| same_timing(t, &target);
        let requested = Signal {
            original,
            current: target,
            verified: false,
        };
        if let Some(current) = original.filter(matches) {
            return Some(Signal {
                original,
                current,
                verified: true,
            });
        }
        let set = transaction(exchange, SET, target);
        match read_status(exchange, id) {
            Ok((Some(current), _)) if Some(current) == original || matches(&current) => {
                Some(Signal {
                    original,
                    current,
                    verified: true,
                })
            }
            Ok((None, answered))
                if original.is_none() && set.is_some_and(|(_, ack)| ack || answered) =>
            {
                Some(requested)
            }
            _ => requested.restore(exchange),
        }
    }
}
