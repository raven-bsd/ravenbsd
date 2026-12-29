// SPDX-License-Identifier: BSD-3-Clause
use raven_usb_audio::function::discover;
use raven_usb_core::Configuration;
const M0: &[u8] = include_bytes!("data/m0.usb");

#[test]
fn composite_and_relocated_composite() {
    for offset in [0, 5] {
        let mut bytes = M0.to_vec();
        bytes[8..17].fill(0);
        let mut rest = &mut bytes[18..];
        while !rest.is_empty() {
            let (d, next) = rest.split_at_mut(rest[0] as usize);
            match (d[1], d[2]) {
                (4, _) => d[2] += offset,
                (5, _) => d[2] += offset,
                (0x24, 1) if d.len() == 10 => {
                    d[8] += offset;
                    d[9] += offset;
                }
                (0x24, 6) => d[3] += offset,
                (0x24, 3) => d[7] += offset,
                _ => {}
            }
            rest = next;
        }
        let config = Configuration::parse(&bytes[18..]).unwrap();
        let a = discover(&config);
        assert_eq!(a.len(), 2);
        for (i, s) in a.iter().enumerate() {
            assert_eq!(s.control, offset);
            assert_eq!(s.interface, offset + 1 + i as u8);
            assert_eq!(s.endpoint.address.to_byte(), offset + [2, 130][i]);
            assert_eq!(s.feature.unwrap().unit, offset + 9 + i as u8);
            assert_eq!(s.capture(), i == 1);
            assert_eq!(s.lock_ms, 1);
            let rate = [48000, 16000][i];
            assert_eq!(s.negotiate(rate, 8).unwrap().frame_bytes(), 4);
            assert!(s.negotiate(rate, 64).is_none());
            assert!(s.negotiate(44100, 8).is_none());
        }
    }
}

#[test]
fn uac2_clock_range_not_a_union_of_all_alternates() {
    let mut b = vec![
        9, 2, 0, 0, 2, 1, 0, 128, 50, 8, 11, 7, 2, 1, 0, 32, 0, 9, 4, 7, 0, 0, 1, 1, 32, 0, 9, 36,
        1, 0, 2, 1, 34, 0, 0, 8, 36, 10, 42, 3, 7, 0, 0, 17, 36, 2, 33, 1, 1, 0, 42, 2, 3, 0, 0, 0,
        0, 0, 0, 0, 9, 4, 8, 0, 0, 1, 2, 32, 0, 9, 4, 8, 3, 2, 1, 2, 32, 0, 16, 36, 1, 33, 0, 1, 1,
        0, 0, 0, 2, 3, 0, 0, 0, 0, 6, 36, 2, 1, 4, 24, 7, 5, 6, 5, 0, 4, 4, 8, 37, 1, 0, 0, 0, 0,
        0, 7, 5, 0x87, 0x11, 4, 0, 4,
    ];
    b[2] = b.len() as u8;
    let mut alt = discover(&Configuration::parse(&b).unwrap()).pop().unwrap();
    assert_eq!(alt.clock, Some(42));
    assert_eq!(alt.feedback.unwrap().address.to_byte(), 0x87);
    assert_eq!(alt.alternate, 3);
    assert!(alt.negotiate(96000, 8).is_none());
    assert!(alt.clock_ranges(&[255, 255]).is_none());
    let mut rates = vec![1, 0];
    for n in [44100u32, 96000, 100] {
        rates.extend(n.to_le_bytes());
    }
    alt.clock_ranges(&rates).unwrap();
    assert_eq!(alt.negotiate(96000, 8).unwrap().bit_resolution, 24);
    assert!(alt.negotiate(44101, 8).is_none());
    assert!(alt.negotiate(192000, 8).is_none());
}

#[test]
fn every_truncation_and_single_corruption_is_bounded() {
    for i in 18..M0.len() {
        assert!(Configuration::parse(&M0[18..i]).is_err());
        for value in [0, 1, 255] {
            let mut mutated = M0.to_vec();
            mutated[i] = value;
            if let Ok(cfg) = Configuration::parse(&mutated[18..]) {
                let _ = discover(&cfg);
            }
        }
    }
}
