// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Request and reply calculations for a unicast SNTP client.

#![no_std]
#![forbid(unsafe_code)]

use raven_abi::types::Timespec;

/// NTP header length with no extensions or authenticator.
pub const HEADER_LEN: usize = 48;

const NTP_EPOCH: u64 = 2_208_988_800;
const UNIX_2020: u64 = 1_577_836_800;
const UNIX_2100: u64 = 4_102_444_800;
const NS: u64 = 1_000_000_000;

/// Write an NTPv4 client header with a unique request timestamp.
#[must_use]
pub fn request(origin: [u8; 8]) -> [u8; HEADER_LEN] {
    let mut packet = [0; HEADER_LEN];
    packet[0] = (4 << 3) | 3;
    packet[40..48].copy_from_slice(&origin);
    packet
}

/// A validated server reply and its measured network delay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Measurement {
    /// Estimated UTC at receipt.
    pub time: Timespec,
    /// Network round-trip delay excluding server processing time.
    pub delay_ns: u64,
    /// Server stratum (1..=15).
    pub stratum: u8,
}

/// Validate a unicast server reply and estimate UTC at receipt.
///
/// The checks follow NetBSD's imported SNTP `process_pkt`. The standard four-timestamp
/// calculation yields server transmit time plus half the network delay at receipt. Using
/// elapsed monotonic time for the local interval also works before realtime is initialized.
#[must_use]
pub fn measure(packet: &[u8], origin: [u8; 8], round_trip_ns: u64) -> Option<Measurement> {
    let header = packet.get(..HEADER_LEN)?;
    let flags = header[0];
    if flags >> 6 == 3
        || !matches!((flags >> 3) & 7, 3 | 4)
        || flags & 7 != 4
        || !(1..=15).contains(&header[1])
        || header[24..32] != origin
    {
        return None;
    }
    let received = unix_ns(header[32..40].try_into().ok()?)?;
    let sent = unix_ns(header[40..48].try_into().ok()?)?;
    let server_ns = sent.checked_sub(received)?;
    let network_ns = round_trip_ns.checked_sub(server_ns)?;
    let now = sent.checked_add(network_ns / 2)?;
    Some(Measurement {
        time: Timespec {
            tv_sec: (now / NS) as i64,
            tv_nsec: (now % NS) as i64,
        },
        delay_ns: network_ns,
        stratum: header[1],
    })
}

/// Return only the estimated UTC from [`measure`].
#[must_use]
pub fn sample(packet: &[u8], origin: [u8; 8], round_trip_ns: u64) -> Option<Timespec> {
    measure(packet, origin, round_trip_ns).map(|measurement| measurement.time)
}

/// A large phase error is stepped; smaller errors are slewed.
pub const STEP_THRESHOLD_NS: i64 = 128_000_000;
/// Maximum phase correction rate, matching the kernel's `adjtime` slew.
pub const MAX_SLEW_PPB: i64 = 500_000;
/// Keep normal NTP frequency corrections well inside the kernel slew budget.
pub const MAX_TRACKED_FREQUENCY_PPB: i64 = 200_000;
/// Do not estimate frequency from two samples less than one minute apart.
pub const MIN_FREQUENCY_INTERVAL_NS: u64 = 60 * NS;
/// Ignore sub-0.1 ms residuals when updating frequency to avoid chasing jitter.
pub const FREQUENCY_DEADBAND_NS: u64 = 100_000;

/// The action `sntpd` should request from the kernel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Step `CLOCK_REALTIME` to the server estimate.
    Step {
        /// Target wall clock.
        target: Timespec,
    },
    /// Slew the phase offset and apply the frequency correction.
    Slew {
        /// Pending phase correction in nanoseconds.
        offset_ns: i64,
        /// Frequency correction in parts per billion.
        frequency_ppb: i64,
    },
}

/// Convert a timespec to non-negative Unix nanoseconds.
#[must_use]
pub fn timespec_ns(time: Timespec) -> Option<u64> {
    let seconds = u64::try_from(time.tv_sec).ok()?;
    let nanos = u64::try_from(time.tv_nsec).ok()?;
    if nanos >= NS {
        return None;
    }
    seconds.checked_mul(NS)?.checked_add(nanos)
}

/// Server-minus-local time in nanoseconds.
#[must_use]
pub fn offset_ns(server: Timespec, local: Timespec) -> Option<i64> {
    let server = i128::from(timespec_ns(server)?);
    let local = i128::from(timespec_ns(local)?);
    i64::try_from(server - local).ok()
}

/// Add non-negative nanoseconds to a timespec.
#[must_use]
pub fn add_ns(time: Timespec, delta_ns: u64) -> Option<Timespec> {
    let total = u128::from(timespec_ns(time)?).checked_add(u128::from(delta_ns))?;
    let seconds = total / u128::from(NS);
    let nanos = total % u128::from(NS);
    Some(Timespec {
        tv_sec: i64::try_from(seconds).ok()?,
        tv_nsec: i64::try_from(nanos).ok()?,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Sample {
    offset_ns: i64,
    sample_monotonic_ns: u64,
    pending_ns: i64,
}

/// Phase-adjustment policy for a single daemon.
///
/// The daemon queries the kernel's old pending offset before each update.
/// Drift is estimated across the complete interval between two samples,
/// including any phase correction applied during that interval:
///
/// `delta = (offset_now - offset_previous + slew_applied) / elapsed`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Discipline {
    previous: Option<Sample>,
}

impl Discipline {
    /// A fresh discipline with no previous sample.
    #[must_use]
    pub const fn new() -> Self {
        Self { previous: None }
    }

    /// Choose a step or slew using the kernel's previous adjustment values.
    ///
    /// `offset_ns` is server time minus local time at the sample. Returns the
    /// action and the next discipline state; the caller commits the state only
    /// after the kernel accepts the action. Steps reset the sample history;
    /// the kernel preserves the learned frequency.
    #[must_use]
    pub fn plan(
        &self,
        target: Timespec,
        offset_ns: i64,
        now_ns: u64,
        old_offset_ns: i64,
        old_frequency_ppb: i64,
    ) -> (Action, Self) {
        if !(-STEP_THRESHOLD_NS..=STEP_THRESHOLD_NS).contains(&offset_ns) {
            return (
                Action::Step { target },
                Self {
                    previous: Some(Sample {
                        offset_ns: 0,
                        sample_monotonic_ns: now_ns,
                        pending_ns: 0,
                    }),
                },
            );
        }
        let mut frequency_ppb =
            old_frequency_ppb.clamp(-MAX_TRACKED_FREQUENCY_PPB, MAX_TRACKED_FREQUENCY_PPB);
        if let Some(previous) = self.previous {
            let interval_ns = now_ns.saturating_sub(previous.sample_monotonic_ns);
            if interval_ns >= MIN_FREQUENCY_INTERVAL_NS {
                // The previous command may still have a pending remainder.
                // The amount actually applied during the interval is the
                // requested phase minus what remains now.
                let applied_ns = i128::from(previous.pending_ns) - i128::from(old_offset_ns);
                let residual_ns =
                    i128::from(offset_ns) - i128::from(previous.offset_ns) + applied_ns;
                if residual_ns.unsigned_abs() >= u128::from(FREQUENCY_DEADBAND_NS) {
                    let delta = residual_ns * i128::from(NS) / i128::from(interval_ns);
                    let delta = i64::try_from(delta).unwrap_or(if delta.is_negative() {
                        i64::MIN
                    } else {
                        i64::MAX
                    });
                    frequency_ppb = frequency_ppb
                        .saturating_add(delta)
                        .clamp(-MAX_TRACKED_FREQUENCY_PPB, MAX_TRACKED_FREQUENCY_PPB);
                }
            }
        }
        let next = Self {
            previous: Some(Sample {
                offset_ns,
                sample_monotonic_ns: now_ns,
                pending_ns: offset_ns,
            }),
        };
        (
            Action::Slew {
                offset_ns,
                frequency_ppb,
            },
            next,
        )
    }
}

/// Time needed to slew `offset_ns` at [`MAX_SLEW_PPB`].
#[must_use]
pub fn slew_duration_ns(offset_ns: i64) -> u64 {
    let abs = u128::from(offset_ns.unsigned_abs());
    let duration = abs * u128::from(NS) / (MAX_SLEW_PPB as u128);
    u64::try_from(duration).unwrap_or(u64::MAX)
}

fn unix_ns(wire: [u8; 8]) -> Option<u64> {
    let timestamp = u64::from_be_bytes(wire);
    if timestamp == 0 {
        return None;
    }
    let seconds = (timestamp >> 32) as u32;
    // Unfold the 2036 rollover into the deployment's supported UTC window.
    let since_floor = seconds.wrapping_sub((UNIX_2020 + NTP_EPOCH) as u32);
    let unix = UNIX_2020 + u64::from(since_floor);
    (unix < UNIX_2100).then(|| unix * NS + ((u64::from(timestamp as u32) * NS) >> 32))
}

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;
