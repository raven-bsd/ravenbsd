// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use alloc::string::ToString;

use super::*;

// ffmpeg lavfi sine=frequency=440:sample_rate=44100:duration=0.12
// -ac 2 -b:a 64k -write_xing 0 -map_metadata -1 -bitexact
#[test]
fn tagged_mp3_short_reads_produce_stereo_pcm() {
    let bytes = include_bytes!("tone.mp3");
    let mut input = &bytes[..];
    let mut samples = Vec::new();
    decode(
        |out| {
            let n = input.len().min(7).min(out.len());
            out[..n].copy_from_slice(&input[..n]);
            input = &input[n..];
            Ok(n)
        },
        |rate, channels, pcm| {
            assert_eq!((rate, channels), (44100, 2));
            samples.extend_from_slice(pcm);
            Ok(())
        },
    )
    .unwrap();
    assert!(samples.len() >= 5292 * 4);
    assert!(
        samples
            .chunks_exact(4)
            .any(|s| i16::from_le_bytes([s[0], s[1]]) > 500)
    );
}

#[test]
fn wav_preserves_tail_and_rejects_truncation() {
    use raven_audio_core::wav::{Wav, encode};
    let bytes = encode(&Wav {
        rate: 48000,
        channels: 1,
        samples: vec![111; 4801],
    })
    .unwrap();
    for len in [bytes.len(), bytes.len() - 1, 0] {
        let mut input = &bytes[..len];
        let mut result = Vec::new();
        let status = decode(
            |out| std::io::Read::read(&mut input, out).map_err(|_| raven_abi::errno::Errno::EIO),
            |_, _, pcm| {
                result.extend_from_slice(pcm);
                Ok(())
            },
        );
        assert_eq!(status.is_ok(), len == bytes.len());
        if status.is_ok() {
            assert_eq!(result, bytes[44..]);
        }
    }
}

fn args(values: &[&str]) -> alloc::vec::Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

#[test]
fn a_single_path_parses() {
    let options = parse_args(&args(&["/tmp/tone.wav"])).expect("options");
    assert_eq!(options.path, "/tmp/tone.wav");
}

#[test]
fn no_path_is_usage() {
    let error = parse_args(&[]).expect_err("usage");
    assert!(error.contains("usage"));
}

#[test]
fn two_paths_are_usage() {
    let error = parse_args(&args(&["a.wav", "b.wav"])).expect_err("usage");
    assert!(error.contains("usage"));
}

#[test]
fn an_option_is_rejected() {
    let error = parse_args(&args(&["--fast", "a.wav"])).expect_err("option");
    assert!(error.contains("unknown option"));
}

#[test]
fn help_is_usage() {
    assert!(parse_args(&args(&["--help"])).is_err());
}

#[test]
fn the_summary_names_the_format() {
    assert_eq!(
        summary(48_000, 48_000, 2),
        "play: ok 48000 frames, 48000 Hz, 2 channels"
    );
    assert_eq!(
        summary(100, 44_100, 1),
        "play: ok 100 frames, 44100 Hz, 1 channel"
    );
}
