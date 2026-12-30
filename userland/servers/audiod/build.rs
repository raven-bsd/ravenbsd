// SPDX-License-Identifier: BSD-3-Clause
//! Precompute RBJ peaking EQ sections on the build host. The Pi userland
//! target uses soft float, and the audio thread needs only integer MACs.
use raven_proto_audio::settings::CENTRES;
use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let q28 = |v: f64| (v * 268435456.0).round() as i32;
    let gains: [i32; 25] = std::array::from_fn(|i| q28(10f64.powf((i as f64 - 12.) / 20.)));
    let sections = CENTRES.map(|frequency| {
        let w = std::f64::consts::TAU * frequency as f64 / 48000.;
        let alpha = w.sin() / (2. * std::f64::consts::SQRT_2);
        std::array::from_fn::<_, 25, _>(|i| {
            let a = 10f64.powf((i as f64 - 12.) / 40.);
            let norm = 1. + alpha / a;
            // b0, b1, b2, -a1 and -a2 for transposed direct form II.
            [
                1. + alpha * a,
                -2. * w.cos(),
                1. - alpha * a,
                2. * w.cos(),
                alpha / a - 1.,
            ]
            .map(|v| q28(v / norm))
        })
    });
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("eq.rs"),
        format!("const GAINS:[i32;25]={gains:?};\nstatic SECTIONS:[[[i32;5];25];10]={sections:?};"),
    )
    .unwrap();
}
