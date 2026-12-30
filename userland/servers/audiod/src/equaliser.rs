// SPDX-License-Identifier: BSD-3-Clause
//! Stereo processing at the common 48 kHz mixer rate.
use raven_proto_audio::settings::{Compressor, Equaliser};
include!(concat!(env!("OUT_DIR"), "/eq.rs"));

pub(crate) struct Processor {
    pub profile: Equaliser,
    pub compressor: Compressor,
    // Gain reduction in Q24 dB, shared by left and right.
    reduction: i64,
    state: [[[i64; 2]; 2]; 10],
    peak: i64,
}

const UNITY: i64 = 32767 << 8;

impl Processor {
    pub fn new() -> Self {
        Self {
            profile: Equaliser::FLAT,
            compressor: Compressor::OFF,
            reduction: 0,
            state: [[[0; 2]; 2]; 10],
            peak: UNITY,
        }
    }

    pub fn set(&mut self, profile: Equaliser) {
        if self.profile != profile {
            self.state = [[[0; 2]; 2]; 10];
            self.peak = UNITY;
            self.profile = profile;
        }
    }

    pub fn set_compressor(&mut self, c: Compressor) {
        if self.compressor.enabled != c.enabled {
            self.reduction = 0;
            self.peak = UNITY;
        }
        self.compressor = c;
    }

    pub fn reset_history(&mut self) {
        self.state = [[[0; 2]; 2]; 10];
        self.reduction = 0;
        self.peak = UNITY;
    }

    pub fn reduction_db(&self) -> u8 {
        ((self.reduction + (1 << 23)) >> 24) as u8
    }

    fn compress(&mut self, pair: &mut [i64; 2], params: [i16; 6]) {
        let [threshold, ratio, attack, release, makeup, knee] = params.map(i64::from);
        // Full scale is 2^23 with the EQ's eight fractional bits.
        // Normalize to [1,2), then add 6.0206 dB for each octave.
        let peak = pair[0].abs().max(pair[1].abs()).max(1);
        let exponent = i64::from(peak.ilog2());
        let index = ((peak << 8) >> exponent) - 256;
        let over = (exponent - 23) * 1541 + i64::from(DB[index as usize]) - threshold * 256;
        let width = knee * 256;
        // Quadratic interpolation joins the two slopes at the knee edges.
        let above = if 2 * over <= -width {
            0
        } else if 2 * over >= width {
            over
        } else {
            (over + width / 2).pow(2) / (2 * width)
        };
        let target = (above * (ratio - 1) << 16) / ratio;
        let delta = target - self.reduction;
        let samples = 48 * if delta > 0 { attack } else { release };
        self.reduction += delta.signum() * ((delta.abs() + samples - 1) / samples);
        let db = makeup * 256 - (self.reduction >> 16);
        let gain = (i64::from(WHOLE[((db >> 8) + 108) as usize])
            * i64::from(FRACTION[(db & 255) as usize]))
            >> 24;
        for sample in pair {
            *sample = (*sample * gain) >> 24;
        }
    }

    pub fn process(&mut self, pcm: &mut [i16]) {
        let eq = if self.profile.enabled {
            self.profile
        } else {
            Equaliser::FLAT
        };
        let bands = eq.bands();
        if !self.compressor.enabled && eq.preamp == 0 && bands == [0; 10] {
            return;
        }
        let params = self.compressor.parameters();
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
            if self.compressor.enabled {
                self.compress(&mut pair, params);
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
    fn linked_compression_tracks_attack_release_and_makeup() {
        let mut p = Processor::new();
        p.set(Equaliser {
            enabled: false,
            ..Equaliser::FLAT
        });
        let mut c = Compressor {
            enabled: true,
            preset: raven_proto_audio::settings::COMP_CUSTOM,
            custom: [-30, 4, 10, 100, 0, 0],
        };
        p.set_compressor(c);
        let block = |p: &mut Processor| {
            let mut pcm = [16384, -8192].repeat(480);
            p.process(&mut pcm);
            [pcm[958], pcm[959]]
        };
        block(&mut p);
        assert_eq!(p.reduction_db(), 11); // 63% of 18 dB
        for _ in 0..15 {
            block(&mut p);
        }
        let [l, r] = block(&mut p);
        assert_eq!(p.reduction_db(), 18);
        assert!((2050..2080).contains(&l));
        assert!((l + 2 * r).abs() <= 1);
        c.custom[4] = 6;
        p.set_compressor(c);
        assert!((4080..4160).contains(&block(&mut p)[0]));
        p.process(&mut [0; 9600]);
        assert_eq!(p.reduction_db(), 7);
        p.set_compressor(Compressor::OFF);
        assert_eq!(block(&mut p), [16384, -8192]);
        assert_eq!(p.reduction_db(), 0);
    }
    #[test]
    fn knee_is_smooth_and_extreme_boost_is_limited() {
        let mut p = Processor::new();
        let mut c = Compressor {
            enabled: true,
            preset: 4,
            custom: [-6, 2, 1, 100, 0, 16],
        };
        p.set_compressor(c);
        p.process(&mut [16384; 1920]);
        assert_eq!(p.reduction_db(), 1);
        c.custom = [-60, 1, 1, 10, 24, 0];
        p.set_compressor(c);
        let mut pcm = [i16::MIN, i16::MAX];
        p.process(&mut pcm);
        assert_eq!(pcm[0], -32767);
        assert!(pcm[1] > 32760);
    }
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
