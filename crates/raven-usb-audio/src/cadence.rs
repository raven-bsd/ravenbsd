// SPDX-License-Identifier: BSD-3-Clause
//! One accumulator per USB clock domain. The fractional part survives clock updates.
use crate::PcmFormat;

const SCALE: u64 = 1 << 24;
#[derive(Debug)]
pub struct Cadence {
    nominal: u64,
    rate: u64,
    phase: u64,
    interval: u32,
    frame_bytes: u32,
    capacity: u16,
}
impl Cadence {
    pub fn new(fmt: PcmFormat, interval: u32, capacity: u16) -> Option<Self> {
        fmt.validate().ok()?;
        if !interval.is_power_of_two() || interval > 32768 {
            return None;
        }
        let nominal = u64::from(fmt.rate_hz) * SCALE;
        let mut clock = Self {
            nominal,
            rate: nominal,
            phase: 0,
            interval,
            frame_bytes: fmt.frame_bytes(),
            capacity,
        };
        clock.update(nominal)?;
        Some(clock)
    }

    fn update(&mut self, rate: u64) -> Option<()> {
        if self.nominal.abs_diff(rate) > self.nominal / 50
            || (rate * u64::from(self.interval)).div_ceil(8000 * SCALE)
                * u64::from(self.frame_bytes)
                > u64::from(self.capacity)
        {
            return None;
        }
        self.rate = rate;
        Some(())
    }

    /// Full-speed 10.14 samples/frame or high-speed 16.16 samples/microframe.
    pub fn explicit(&mut self, high_speed: bool, packet: &[u8]) -> Option<()> {
        let rate = match (high_speed, packet) {
            (false, [a, b, c]) => {
                u64::from(u32::from_le_bytes([*a, *b, *c, 0])) * 1000 * (SCALE >> 14)
            }
            (true, [a, b, c, d]) => {
                u64::from(u32::from_le_bytes([*a, *b, *c, *d])) * 8000 * (SCALE >> 16)
            }
            _ => return None,
        };
        self.update(rate)
    }

    /// A measured window from a verified common-clock source, in USB microframes.
    pub fn implicit(&mut self, frames: u32, elapsed: u32) -> Option<()> {
        self.update(
            u64::from(frames)
                .checked_mul(8000 * SCALE)?
                .checked_div(u64::from(elapsed))?,
        )
    }

    /// Whole PCM frame count including the carry from previous service intervals.
    pub fn next_frames(&mut self) -> usize {
        self.phase += self.rate * u64::from(self.interval);
        let frames = self.phase / (8000 * SCALE);
        self.phase %= 8000 * SCALE;
        frames as usize
    }
}

#[test]
fn clock_tracks_fractional_rates_and_rejects_bad_feedback() {
    let fmt = PcmFormat {
        channels: 2,
        subframe_bytes: 2,
        bit_resolution: 16,
        rate_hz: 44100,
    };
    let mut c = Cadence::new(fmt, 8, 180).unwrap();
    assert_eq!(
        (0..1_800_000).map(|_| c.next_frames()).sum::<usize>(),
        44100 * 1800
    );
    assert!(c.explicit(true, &[0; 4]).is_none());
    assert!(c.explicit(false, &[0; 4]).is_none());
    assert!(c.explicit(true, &[255; 4]).is_none());
    c.implicit(4411, 800).unwrap();
    assert_eq!((0..100).map(|_| c.next_frames()).sum::<usize>(), 4411);
    let mut c = Cadence::new(
        PcmFormat {
            rate_hz: 48000,
            ..fmt
        },
        8,
        196,
    )
    .unwrap();
    c.explicit(true, &(6u32 << 16).to_le_bytes()).unwrap();
    assert_eq!(c.next_frames(), 48);
    c.explicit(false, &(48u32 << 14).to_le_bytes()[..3])
        .unwrap();
    assert_eq!(c.next_frames(), 48);
}
