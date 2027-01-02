// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Integer calibration math for the TSC and the LAPIC timer.
//!
//! The crate is deliberately dependency-free and `forbid(unsafe_code)`. All divisions use
//! `u128` intermediates and the public functions return `Option` instead of panicking on rates
//! that cannot be represented.

#![no_std]
#![forbid(unsafe_code)]

/// Nanoseconds in one second.
pub const NS_PER_SEC: u128 = 1_000_000_000;
/// Fixed-point shift used by the TSC-to-nanoseconds scale.
pub const TSC_SHIFT: u32 = 32;

/// A fixed-point `ns = (ticks * mult) >> shift` conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scale {
    /// Multiplier.
    pub mult: u64,
    /// Right shift, always [`TSC_SHIFT`] in this implementation.
    pub shift: u32,
}

/// Derive the TSC frequency from CPUID leaf 0x15.
///
/// `eax` is the denominator, `ebx` the numerator and `ecx` the crystal frequency in Hz. The leaf
/// is only useful when all three fields are non-zero.
pub fn tsc_hz_from_cpuid15(eax: u32, ebx: u32, ecx: u32) -> Option<u64> {
    if eax == 0 || ebx == 0 || ecx == 0 {
        return None;
    }
    let hz = (u128::from(ecx).checked_mul(u128::from(ebx))?) / u128::from(eax);
    let hz = u64::try_from(hz).ok()?;
    (hz != 0).then_some(hz)
}

/// Derive the TSC frequency from CPUID leaf 0x16's base-frequency field.
pub fn tsc_hz_from_cpuid16(base_mhz: u32) -> Option<u64> {
    if base_mhz == 0 {
        return None;
    }
    u64::from(base_mhz).checked_mul(1_000_000)
}

/// Counts per second from a count and the elapsed time.
pub fn counts_per_second(counts: u64, elapsed_ns: u64) -> Option<u64> {
    if elapsed_ns == 0 {
        return None;
    }
    let rate = u128::from(counts).checked_mul(NS_PER_SEC)? / u128::from(elapsed_ns);
    u64::try_from(rate).ok()
}

/// Initial LAPIC count that produces `hz` interrupts per second.
pub fn lapic_initial_count(counts_per_sec: u64, hz: u32) -> Option<u32> {
    if counts_per_sec == 0 || hz == 0 {
        return None;
    }
    let hz = u128::from(hz);
    let count = (u128::from(counts_per_sec) + hz / 2) / hz;
    let count = u32::try_from(count).ok()?;
    (count != 0).then_some(count)
}

/// Encode a LAPIC timer divisor (1, 2, 4, ..., 128) as the 4-bit DIV_CONF value.
pub fn lapic_divisor_bits(divisor: u32) -> Option<u8> {
    match divisor {
        1 => Some(0b0000),
        2 => Some(0b0001),
        4 => Some(0b0010),
        8 => Some(0b0011),
        16 => Some(0b1000),
        32 => Some(0b1001),
        64 => Some(0b1010),
        128 => Some(0b1011),
        _ => None,
    }
}

/// Build the `ticks -> nanoseconds` scale for a TSC frequency.
///
/// `1e9 * 2^32 / hz` fits `u64` for every frequency from 1 MHz to 10 GHz; the rounding error is
/// far below 1 ppm in that range.
pub fn scale_for_tsc(tsc_hz: u64) -> Option<Scale> {
    if tsc_hz == 0 {
        return None;
    }
    let numerator = NS_PER_SEC.checked_shl(TSC_SHIFT)?;
    let mult = numerator
        .checked_add(u128::from(tsc_hz) / 2)?
        .checked_div(u128::from(tsc_hz))?;
    let mult = u64::try_from(mult).ok()?;
    (mult != 0).then_some(Scale {
        mult,
        shift: TSC_SHIFT,
    })
}

/// Convert TSC ticks to nanoseconds, saturating at `u64::MAX`.
pub fn tsc_to_ns(ticks: u64, scale: Scale) -> u64 {
    let ns = (u128::from(ticks) * u128::from(scale.mult)) >> scale.shift;
    if ns > u128::from(u64::MAX) {
        u64::MAX
    } else {
        ns as u64
    }
}

/// Convert nanoseconds to TSC ticks, saturating at `u64::MAX`.
pub fn ns_to_tsc(ns: u64, scale: Scale) -> u64 {
    if scale.mult == 0 {
        return 0;
    }
    let ticks = (u128::from(ns) << scale.shift) / u128::from(scale.mult);
    if ticks > u128::from(u64::MAX) {
        u64::MAX
    } else {
        ticks as u64
    }
}

/// Maximum phase slewing rate: 500 ppm, the BSD `adjtime` rate.
pub const MAX_SLEW_PPB: i64 = 500_000;
/// Maximum frequency adjustment accepted by the kernel: 500,000 ppm.
///
/// This deliberately mirrors OpenBSD's `ADJFREQ_MAX` (500,000,000 ns/s
/// shifted left 32 bits), so a future `adjfreq(2)` wrapper can pass its
/// validated range through unchanged. Combined with the 500 ppm slew rate,
/// the total rate remains in `0.4995..=1.5005`, so realtime cannot run
/// backwards. `sntpd` applies its own tighter ±200 ppm tracking bound.
pub const MAX_FREQUENCY_PPB: i64 = 500_000_000;

/// A rejected clock adjustment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockError {
    /// The requested frequency is outside `-MAX_FREQUENCY_PPB..=MAX_FREQUENCY_PPB`.
    FrequencyOutOfRange,
}

/// The wall clock's phase and frequency state.
///
/// The monotonic clock is never adjusted. Between syscalls the wall clock is
/// `anchor + elapsed + elapsed*frequency + applied slew`, with the phase
/// offset slewed linearly at [`MAX_SLEW_PPB`] until it reaches zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClockState {
    anchor_ns: u64,
    /// Exact realtime at the anchor in units of `ns * 10^9`.
    realtime_num: i128,
    /// Signed pending phase in units of `ns * 10^9`, preserving sub-ns phase
    /// across frequency-only reanchoring.
    pending_phase_num: i128,
    frequency_ppb: i64,
    /// Exact realtime epoch at monotonic zero, in units of `ns * 10^9`.
    boot_realtime_num: i128,
}

impl ClockState {
    /// An unset clock at monotonic zero.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            anchor_ns: 0,
            realtime_num: 0,
            pending_phase_num: 0,
            frequency_ppb: 0,
            boot_realtime_num: 0,
        }
    }

    /// Set the wall clock to `realtime_ns` at `now_ns`.
    ///
    /// A step cancels any pending phase slew but preserves the learned
    /// frequency correction, so an NTP step does not discard drift history.
    /// The reported boot time is re-anchored only by these explicit steps and
    /// never drifts with frequency or slew corrections.
    pub fn set(&mut self, realtime_ns: u64, now_ns: u64) {
        let scale = NS_PER_SEC as i128;
        self.anchor_ns = now_ns;
        self.realtime_num = i128::from(realtime_ns) * scale;
        self.pending_phase_num = 0;
        self.boot_realtime_num = self.realtime_num - i128::from(now_ns) * scale;
    }

    /// Wall-clock epoch corresponding to monotonic zero, fixed between steps.
    #[must_use]
    pub fn boot_realtime_ns(&self) -> u64 {
        let value = self.boot_realtime_num.div_euclid(NS_PER_SEC as i128);
        value.clamp(0, i128::from(u64::MAX)) as u64
    }

    /// Wall-clock nanoseconds and remaining phase slew at `now_ns`.
    ///
    /// Frequency and slew are combined in one fixed-point numerator before a
    /// single Euclidean floor, so realtime never steps backwards when both
    /// corrections are negative. The realtime result is signed so a negative
    /// correction near the Unix epoch is represented without wrapping; callers
    /// publishing `u64` clamp.
    ///
    /// The published remainder rounds away from zero, so a fractional pending
    /// phase cannot be reported as complete before it reaches exactly zero.
    #[must_use]
    pub fn position(&self, now_ns: u64) -> (i128, i64) {
        let (realtime_num, remaining_num) = self.position_parts(now_ns);
        (
            realtime_num.div_euclid(NS_PER_SEC as i128),
            publish_remaining_ns(remaining_num),
        )
    }

    /// Exact realtime and signed remaining phase numerators at `now_ns`.
    fn position_parts(&self, now_ns: u64) -> (i128, i128) {
        let elapsed = i128::from(now_ns.saturating_sub(self.anchor_ns));
        let scale = NS_PER_SEC as i128;
        let frequency_num = elapsed * i128::from(self.frequency_ppb);
        let slew_capacity_num = elapsed * i128::from(MAX_SLEW_PPB);
        let applied_num = if self.pending_phase_num >= 0 {
            self.pending_phase_num.min(slew_capacity_num)
        } else {
            -((-self.pending_phase_num).min(slew_capacity_num))
        };
        (
            self.realtime_num + elapsed * scale + frequency_num + applied_num,
            self.pending_phase_num - applied_num,
        )
    }

    /// Current phase slew still to apply at `now_ns`.
    #[must_use]
    pub fn pending_slew_ns(&self, now_ns: u64) -> i64 {
        self.position(now_ns).1
    }

    /// Current `(pending_slew_ns, frequency_ppb)` without changing the state.
    #[must_use]
    pub fn query(&self, now_ns: u64) -> (i64, i64) {
        (self.position(now_ns).1, self.frequency_ppb)
    }

    /// Current frequency correction in parts per billion.
    #[must_use]
    pub const fn frequency_ppb(&self) -> i64 {
        self.frequency_ppb
    }

    /// Replace the pending phase offset and/or frequency at `now_ns`.
    ///
    /// Returns the old published `(pending_slew_ns, frequency_ppb)` before
    /// the change. A supplied offset replaces the old pending offset,
    /// matching BSD `adjtime(2)` rather than accumulating corrections.
    /// Frequency-only changes preserve both the exact fractional realtime
    /// accumulator and the exact fractional pending phase.
    ///
    /// # Errors
    /// [`ClockError::FrequencyOutOfRange`] when the requested frequency
    /// exceeds [`MAX_FREQUENCY_PPB`]; no state is changed in that case.
    pub fn adjust(
        &mut self,
        now_ns: u64,
        offset_ns: Option<i64>,
        frequency_ppb: Option<i64>,
    ) -> Result<(i64, i64), ClockError> {
        if let Some(frequency) = frequency_ppb
            && !(-MAX_FREQUENCY_PPB..=MAX_FREQUENCY_PPB).contains(&frequency)
        {
            return Err(ClockError::FrequencyOutOfRange);
        }
        let (current_realtime_num, remaining_num) = self.position_parts(now_ns);
        let old = (publish_remaining_ns(remaining_num), self.frequency_ppb);
        self.anchor_ns = now_ns;
        self.realtime_num = current_realtime_num;
        self.pending_phase_num = remaining_num;
        if let Some(frequency) = frequency_ppb {
            self.frequency_ppb = frequency;
        }
        if let Some(offset) = offset_ns {
            self.pending_phase_num = i128::from(offset) * NS_PER_SEC as i128;
        }
        Ok(old)
    }
}

/// Round a signed `ns * 10^9` remainder away from zero to whole nanoseconds.
fn publish_remaining_ns(remaining_num: i128) -> i64 {
    let seconds = NS_PER_SEC as i128;
    let whole = remaining_num / seconds;
    let fraction = remaining_num % seconds;
    let rounded = if fraction > 0 {
        whole + 1
    } else if fraction < 0 {
        whole - 1
    } else {
        whole
    };
    i64::try_from(rounded).unwrap_or(if remaining_num < 0 {
        i64::MIN
    } else {
        i64::MAX
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_scale_accuracy(hz: u64) {
        let scale = scale_for_tsc(hz).expect("scale");
        for ns in [1_000u64, 1_000_000, 1_000_000_000, 86_400_000_000_000] {
            let ticks = ((u128::from(ns) * u128::from(hz)) / NS_PER_SEC) as u64;
            let measured = tsc_to_ns(ticks, scale);
            let error = measured.abs_diff(ns);
            let relative = error as f64 / ns as f64;
            assert!(
                relative <= 1e-6,
                "hz={hz} ns={ns} measured={measured} relative={relative}"
            );
        }
    }

    #[test]
    fn cpuid15_normal() {
        assert_eq!(tsc_hz_from_cpuid15(1, 24, 100_000_000), Some(2_400_000_000));
    }

    #[test]
    fn cpuid15_zero_fields_mean_unknown() {
        assert_eq!(tsc_hz_from_cpuid15(0, 24, 100_000_000), None);
        assert_eq!(tsc_hz_from_cpuid15(1, 0, 100_000_000), None);
        assert_eq!(tsc_hz_from_cpuid15(1, 24, 0), None);
    }

    #[test]
    fn cpuid15_max_values_do_not_overflow() {
        assert_eq!(
            tsc_hz_from_cpuid15(1, u32::MAX, u32::MAX),
            Some(u64::from(u32::MAX) * u64::from(u32::MAX))
        );
    }

    #[test]
    fn cpuid16_normal() {
        assert_eq!(tsc_hz_from_cpuid16(2400), Some(2_400_000_000));
        assert_eq!(tsc_hz_from_cpuid16(0), None);
    }

    #[test]
    fn counts_per_second_normal() {
        assert_eq!(counts_per_second(1_000, 10_000_000), Some(100_000));
        assert_eq!(counts_per_second(0, 10_000_000), Some(0));
    }

    #[test]
    fn counts_per_second_needs_time() {
        assert_eq!(counts_per_second(1, 0), None);
    }

    #[test]
    fn lapic_initial_count_rounds() {
        assert_eq!(lapic_initial_count(6_250_000, 1_000), Some(6_250));
        assert_eq!(lapic_initial_count(1, 1_000), None);
        assert_eq!(lapic_initial_count(0, 1_000), None);
        assert_eq!(lapic_initial_count(1_000, 0), None);
    }

    #[test]
    fn divisor_encoding_is_architectural() {
        assert_eq!(lapic_divisor_bits(1), Some(0b0000));
        assert_eq!(lapic_divisor_bits(2), Some(0b0001));
        assert_eq!(lapic_divisor_bits(8), Some(0b0011));
        assert_eq!(lapic_divisor_bits(16), Some(0b1000));
        assert_eq!(lapic_divisor_bits(128), Some(0b1011));
        assert_eq!(lapic_divisor_bits(3), None);
        assert_eq!(lapic_divisor_bits(256), None);
    }

    #[test]
    fn scale_at_one_mhz() {
        assert_scale_accuracy(1_000_000);
    }

    #[test]
    fn scale_at_ten_mhz() {
        assert_scale_accuracy(10_000_000);
    }

    #[test]
    fn scale_at_one_ghz() {
        assert_scale_accuracy(1_000_000_000);
    }

    #[test]
    fn scale_at_ten_ghz() {
        assert_scale_accuracy(10_000_000_000);
    }

    #[test]
    fn scale_rejects_zero() {
        assert_eq!(scale_for_tsc(0), None);
    }

    #[test]
    fn tsc_to_ns_saturates() {
        let scale = scale_for_tsc(1_000_000_000).unwrap();
        assert_eq!(tsc_to_ns(u64::MAX, scale), u64::MAX);
    }

    #[test]
    fn ns_to_tsc_saturates() {
        let scale = scale_for_tsc(1_000_000_000).unwrap();
        assert_eq!(ns_to_tsc(u64::MAX, scale), u64::MAX);
    }

    #[test]
    fn ns_to_tsc_round_trip_is_close() {
        let scale = scale_for_tsc(2_400_000_000).unwrap();
        let ns = 1_234_567_890u64;
        let ticks = ns_to_tsc(ns, scale);
        let back = tsc_to_ns(ticks, scale);
        assert!(back.abs_diff(ns) <= 1);
    }

    #[test]
    fn monotonic_ticks_give_monotonic_ns() {
        let scale = scale_for_tsc(3_000_000_000).unwrap();
        let mut previous = 0;
        for ticks in [0u64, 1, 1000, 1_000_000, u64::MAX / 2] {
            let ns = tsc_to_ns(ticks, scale);
            assert!(ns >= previous);
            previous = ns;
        }
    }

    #[test]
    fn clock_step_preserves_frequency_and_clears_slew() {
        let mut clock = ClockState::new();
        clock.set(1_000_000_000, 100);
        assert_eq!(clock.position(100), (1_000_000_000, 0));
        clock.adjust(100, Some(600_000), Some(1_000)).unwrap();
        assert!(clock.pending_slew_ns(100) == 600_000);
        clock.set(2_000_000_000, 200);
        assert!(clock.pending_slew_ns(200) == 0);
        assert_eq!(clock.frequency_ppb(), 1_000);
        assert_eq!(clock.position(1_000_000_200).0, 3_000_001_000);
    }

    #[test]
    fn clock_slew_is_bounded_and_handles_both_signs() {
        let mut clock = ClockState::new();
        clock.set(10_000_000_000, 0);
        // 500 ppm = 500 ns per 1 ms.
        assert_eq!(clock.adjust(0, Some(1_000), None), Ok((0, 0)));
        assert_eq!(clock.position(1_000_000).0, 10_001_000_500);
        assert_eq!(clock.pending_slew_ns(1_000_000), 500);
        assert_eq!(clock.pending_slew_ns(2_000_000), 0);
        assert_eq!(clock.position(3_000_000).0, 10_003_001_000);
        assert_eq!(clock.adjust(3_000_000, Some(-1_000), None), Ok((0, 0)));
        assert_eq!(clock.position(4_000_000).0, 10_004_000_500);
        assert_eq!(clock.position(5_000_000).0, 10_005_000_000);
    }

    #[test]
    fn clock_frequency_and_slew_combine_and_offset_replaces_pending() {
        let mut clock = ClockState::new();
        clock.set(20_000_000_000, 0);
        clock.adjust(0, Some(500), Some(100_000)).unwrap();
        assert_eq!(clock.position(1_000_000).0, 20_001_000_600);
        assert_eq!(clock.pending_slew_ns(500_000), 250);
        let old = clock.adjust(1_000_000, Some(-1_000), None).unwrap();
        assert_eq!(old, (0, 100_000));
        assert_eq!(clock.pending_slew_ns(1_000_000), -1_000);
        assert!(
            clock
                .adjust(1_000_000, None, Some(MAX_FREQUENCY_PPB + 1))
                .is_err()
        );
        assert_eq!(clock.frequency_ppb(), 100_000);
    }

    #[test]
    fn boot_time_is_stable_across_frequency_and_slew() {
        let mut clock = ClockState::new();
        clock.set(1_800_000_000_000_000_000, 5_000);
        let boot = clock.boot_realtime_ns();
        assert_eq!(boot, 1_800_000_000_000_000_000 - 5_000);
        clock.adjust(5_000, Some(1_000_000), Some(100_000)).unwrap();
        for now in [5_000u64, 1_000_005_000, 60_000_005_000] {
            let _ = clock.position(now);
            assert_eq!(clock.boot_realtime_ns(), boot);
        }
        clock.set(1_900_000_000_000_000_000, 10_000);
        assert_eq!(clock.boot_realtime_ns(), 1_900_000_000_000_000_000 - 10_000);
    }

    #[test]
    fn pending_phase_survives_frequency_only_reanchoring() {
        for sign in [1i64, -1] {
            let mut clock = ClockState::new();
            clock.set(10_000_000_000, 0);
            assert_eq!(clock.adjust(0, Some(sign), Some(0)), Ok((0, 0)));
            assert_eq!(clock.position(0).1, sign);
            assert_eq!(clock.pending_slew_ns(1), sign);
            let early_floor = if sign > 0 { 0 } else { -1 };
            assert_eq!(clock.position(1).0, 10_000_000_001 + early_floor);
            // A 1 ns phase takes 2,000 ns to slew (500 ppm).
            assert_eq!(clock.pending_slew_ns(1_999), sign);
            assert_eq!(clock.position(1_999).0, 10_000_001_999 + early_floor);
            assert_eq!(clock.pending_slew_ns(2_000), 0);
            assert_eq!(clock.position(2_000).0, 10_000_002_000 + i128::from(sign));

            // Reanchor by changing only frequency at a sub-microsecond point.
            let mut clock = ClockState::new();
            clock.set(10_000_000_000, 0);
            clock.adjust(0, Some(sign), Some(0)).unwrap();
            let old = clock.adjust(1, None, Some(1_000)).unwrap();
            assert_eq!(old, (sign, 0));
            assert_eq!(clock.pending_slew_ns(1), sign);
            assert_eq!(clock.pending_slew_ns(1_999), sign);
            assert_eq!(clock.pending_slew_ns(2_000), 0);

            // Repeated frequency-only updates at 1 ns intervals must not lose
            // the fractional remainder or report completion early.
            let mut clock = ClockState::new();
            clock.set(10_000_000_000, 0);
            clock.adjust(0, Some(sign), Some(0)).unwrap();
            for now in 0..2_000u64 {
                assert_eq!(
                    clock.pending_slew_ns(now),
                    sign,
                    "premature completion sign={sign} now={now}"
                );
                let frequency = if now % 2 == 0 { 1_000 } else { -1_000 };
                let old = clock.adjust(now, None, Some(frequency)).unwrap();
                assert_eq!(old.0, sign, "published premature completion now={now}");
                assert_eq!(clock.pending_slew_ns(now), sign);
            }
            assert_eq!(clock.pending_slew_ns(2_000), 0);
        }
    }

    #[test]
    fn repeated_reanchoring_matches_uninterrupted_realtime() {
        for sign in [1i64, -1] {
            for frequency_ppb in [0i64, 1_000, -1_000] {
                let mut reference = ClockState::new();
                let mut repeated = ClockState::new();
                reference.set(10_000_000_000, 0);
                repeated.set(10_000_000_000, 0);
                reference
                    .adjust(0, Some(sign), Some(frequency_ppb))
                    .unwrap();
                repeated.adjust(0, Some(sign), Some(frequency_ppb)).unwrap();
                let start = repeated.position(0).0;
                let mut previous = start;

                for now in 0..=2_000u64 {
                    let expected_exact = reference.position_parts(now);
                    let expected = reference.position(now);
                    assert!(expected.0 >= previous, "realtime moved backwards");
                    previous = expected.0;
                    assert_eq!(
                        repeated.position_parts(now),
                        expected_exact,
                        "exact sign={sign} frequency={frequency_ppb} now={now}"
                    );
                    assert_eq!(
                        repeated.position(now),
                        expected,
                        "sign={sign} frequency={frequency_ppb} now={now}"
                    );
                    let old = repeated.adjust(now, None, Some(frequency_ppb)).unwrap();
                    assert_eq!(old, (expected.1, frequency_ppb));
                    assert_eq!(
                        repeated.position_parts(now),
                        expected_exact,
                        "post-reanchor exact sign={sign} frequency={frequency_ppb} now={now}"
                    );
                    assert_eq!(
                        repeated.position(now),
                        expected,
                        "post-reanchor sign={sign} frequency={frequency_ppb} now={now}"
                    );
                }

                if frequency_ppb == 0 {
                    assert_eq!(
                        repeated.position(2_000).0 - start,
                        2_000 + i128::from(sign),
                        "elapsed realtime sign={sign}"
                    );
                }
            }
        }
    }

    #[test]
    fn combined_negative_corrections_never_move_backwards() {
        // Regression for the review counterexample: -200 ppm frequency and
        // an active negative slew with both effects hitting a rounding edge.
        let mut clock = ClockState::new();
        clock.set(10_000_000_000, 0);
        clock
            .adjust(0, Some(-1_000_000_000), Some(-200_000))
            .unwrap();
        let mut previous = clock.position(0).0;
        for now in 1..=20_000 {
            let current = clock.position(now).0;
            assert!(current >= previous, "moved backwards at {now} ns");
            previous = current;
        }
        // The negative slew finishes at 200 us for a -100 ns offset; check
        // monotonicity through the completion boundary and max kernel limits.
        let mut clock = ClockState::new();
        clock.set(10_000_000_000, 0);
        clock
            .adjust(0, Some(-100), Some(-MAX_FREQUENCY_PPB))
            .unwrap();
        let mut previous = clock.position(0).0;
        for now in 1..=210_000 {
            let current = clock.position(now).0;
            assert!(current >= previous, "moved backwards at {now} ns");
            previous = current;
        }
    }
}
