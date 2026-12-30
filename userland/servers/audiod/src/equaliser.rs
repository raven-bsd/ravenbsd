// SPDX-License-Identifier: BSD-3-Clause
//! Stereo processing at the common 48 kHz mixer rate.
use raven_proto_audio::settings::Equaliser;
include!(concat!(env!("OUT_DIR"), "/eq.rs"));

pub(crate) struct Processor {
    pub profile: Equaliser,
    state: [[[i64; 2]; 2]; 10],
    peak: i64,
}

const UNITY: i64 = 32767 << 8;

impl Processor {
    pub fn new() -> Self {
        Self {
            profile: Equaliser::FLAT,
            state: [[[0; 2]; 2]; 10],
            peak: UNITY,
        }
    }

    pub fn set(&mut self, profile: Equaliser) {
        if self.profile != profile {
            *self = Self::new();
            self.profile = profile;
        }
    }

    pub fn process(&mut self, pcm: &mut [i16]) {
        let eq = self.profile;
        let bands = eq.bands();
        if !eq.enabled || (eq.preamp == 0 && bands == [0; 10]) {
            return;
        }
        let trim = i64::from(GAINS[(eq.preamp + 12) as usize]);
        for frame in pcm.chunks_exact_mut(2) {
            // Eight fractional bits between sections. Bound the internal
            // signal to leave headroom for the sum of three Q28 products.
            let mut pair = [frame[0], frame[1]].map(|x| (i64::from(x) * trim) >> 20);
            for (i, &gain) in bands.iter().enumerate() {
                if gain == 0 {
                    continue;
                }
                let [b0, b1, b2, a1, a2] = SECTIONS[i][(gain + 12) as usize].map(i64::from);
                for (x, z) in pair.iter_mut().zip(&mut self.state[i]) {
                    let y = ((b0 * *x + z[0] + (1 << 27)) >> 28).clamp(-(1 << 30), 1 << 30);
                    z[0] = b1 * *x + a1 * y + z[1];
                    z[1] = b2 * *x + a2 * y;
                    *x = y;
                }
            }
            // Stereo-linked peak limiter: immediate attack, ~100 ms release.
            self.peak = (self.peak - (self.peak - UNITY + 4799) / 4800)
                .max(pair[0].abs())
                .max(pair[1].abs());
            for (dst, sample) in frame.iter_mut().zip(pair) {
                let limited = if self.peak > UNITY {
                    sample * UNITY / self.peak
                } else {
                    sample
                };
                *dst = ((limited + 128) >> 8) as i16;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use raven_proto_audio::settings::{CENTRES, CUSTOM};
    #[test]
    fn flat_and_bypass_are_exact() {
        let mut p = Processor::new();
        let original = [i16::MIN, i16::MAX, 0, 1, -1, 42];
        let mut v = original;
        p.process(&mut v);
        assert_eq!(v, original);
        p.set(Equaliser {
            enabled: false,
            preset: 1,
            preamp: 12,
            ..Equaliser::FLAT
        });
        p.process(&mut v);
        assert_eq!(v, original);
    }
    #[test]
    fn centre_gain_and_channel_isolation() {
        for (i, hz) in CENTRES.into_iter().enumerate() {
            for db in [-12, 12] {
                let mut eq = Equaliser {
                    preset: CUSTOM,
                    ..Equaliser::FLAT
                };
                eq.custom[i] = db;
                let mut p = Processor::new();
                p.set(eq);
                let mut pcm: Vec<_> = (0..24000)
                    .flat_map(|n| {
                        [
                            (2000. * (std::f64::consts::TAU * n as f64 * hz as f64 / 48000.).sin())
                                as i16,
                            0,
                        ]
                    })
                    .collect();
                let power = |v: &[i16]| {
                    v[24000..]
                        .iter()
                        .map(|&x| f64::from(x).powi(2))
                        .sum::<f64>()
                };
                let before = power(&pcm);
                for period in pcm.chunks_mut(960) {
                    p.process(period)
                }
                let measured = 10. * (power(&pcm) / before).log10();
                assert!((measured - f64::from(db)).abs() < 0.25, "{hz}: {measured}");
                assert!(pcm.chunks_exact(2).all(|s| s[1] == 0));
            }
        }
    }
    #[test]
    fn limiter_keeps_stereo_balance() {
        let mut p = Processor::new();
        p.set(Equaliser {
            preamp: 12,
            ..Equaliser::FLAT
        });
        let mut pcm = [30000, -15000];
        p.process(&mut pcm);
        assert_eq!(pcm[0], 32767);
        assert!((i32::from(pcm[0]) + 2 * i32::from(pcm[1])).abs() <= 1);
    }
}
