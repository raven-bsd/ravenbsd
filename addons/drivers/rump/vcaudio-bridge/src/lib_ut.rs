// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
use super::*;
use raven_proto_audio::ring::RingProducer;

#[test]
fn four_periods_per_block_then_short_tail_and_silence() {
    let mut region = vec![0; SIZE];
    let layout = layout();
    layout.write_header(&mut region, 0).unwrap();
    let mut writer = RingProducer::new(&mut region, layout).unwrap();
    for level in 1..=5 {
        writer.write(&[level; 1920]).unwrap();
    }
    let mut reader = Playback::new(RingConsumer::new(&mut region, layout).unwrap());
    let mut block = [0xff; 7680];
    reader.refill(&mut block);
    for (i, chunk) in block.chunks_exact(1920).enumerate() {
        assert_eq!(chunk, [i as u8 + 1; 1920]);
    }
    reader.refill(&mut block);
    assert_eq!(block[..1920], [5; 1920]);
    assert_eq!(block[1920..], [0; 5760]);
    assert_eq!(reader.ring.read_index(), 0);
    reader.refill(&mut block);
    assert_eq!(reader.ring.read_index(), 1920);
    assert_eq!(block, [0; 7680]);
    reader.refill(&mut block);
    assert_eq!(reader.ring.read_index(), 2400);
    assert_eq!(reader.ring.underruns(), 0);
    assert_eq!(
        reader.ring.complete_frames(1),
        Err(raven_proto_audio::ring::RingError::Layout)
    );
}

#[test]
fn running_short_block_counts_missing_periods_but_drain_is_silent() {
    for (running, expected) in [(true, 3), (false, 0)] {
        let mut region = vec![0; SIZE];
        let layout = layout();
        layout.write_header(&mut region, 0).unwrap();
        let mut writer = RingProducer::new(&mut region, layout).unwrap();
        writer.write(&[1; 1920]).unwrap();
        writer.start();
        if !running {
            writer.drain();
        }
        let mut reader = Playback::new(RingConsumer::new(&mut region, layout).unwrap());
        reader.refill(&mut [0; 7680]);
        assert_eq!(reader.ring.underruns(), expected);
    }
}
