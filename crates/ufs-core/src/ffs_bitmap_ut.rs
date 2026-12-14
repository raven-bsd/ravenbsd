// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

#[test]
fn set_and_clear_bits() {
    let mut map = [0u8; 4];
    set_bit(&mut map, 0).expect("set0");
    set_bit(&mut map, 9).expect("set9");
    assert!(bit_is_set(&map, 0));
    assert!(bit_is_set(&map, 9));
    clear_bit(&mut map, 0).expect("clear0");
    assert!(!bit_is_set(&map, 0));
    assert!(bit_is_set(&map, 9));
}

#[test]
fn set_bit_out_of_range_is_error() {
    let mut map = [0u8; 1];
    assert!(set_bit(&mut map, 8).is_err());
    assert!(clear_bit(&mut map, 8).is_err());
}

#[test]
fn block_operations_frag8() {
    let mut map = [0u8; 2];
    assert!(!is_block(3, &map, 0));
    set_block(3, &mut map, 0).expect("set");
    assert!(is_block(3, &map, 0));
    assert!(!is_free_block(3, &map, 0));
    clear_block(3, &mut map, 0).expect("clear");
    assert!(is_free_block(3, &map, 0));
    assert!(!is_block(3, &map, 0));
}

#[test]
fn block_operations_frag4() {
    let mut map = [0u8; 2];
    set_block(2, &mut map, 0).expect("set0");
    assert!(is_block(2, &map, 0));
    assert!(!is_block(2, &map, 1));
    set_block(2, &mut map, 1).expect("set1");
    assert!(is_block(2, &map, 1));
    assert_eq!(map[0], 0xff);
    clear_block(2, &mut map, 0).expect("clear0");
    assert_eq!(map[0], 0xf0);
}

#[test]
fn block_map_extracts_fragments() {
    let map = [0b1010_0101u8, 0xff];
    assert_eq!(block_map(8, &map, 0).expect("frag8"), 0b1010_0101);
    assert_eq!(block_map(4, &map, 0).expect("frag4 low"), 0b0101);
    assert_eq!(block_map(4, &map, 4).expect("frag4 high"), 0b1010);
    assert_eq!(block_map(1, &map, 1).expect("frag1"), 0);
}

#[test]
fn invalid_fragment_size_is_rejected() {
    let map = [0u8; 1];
    assert!(block_map(3, &map, 0).is_err());
    let mut frsum = [0i32; 8];
    assert!(fragacct(3, 0, &mut frsum, 1).is_err());
}

#[test]
fn fragacct_updates_runs() {
    let mut frsum = [0i32; 8];
    fragacct(8, 0b0000_0011, &mut frsum, 1).expect("two frags");
    assert!(frsum.iter().any(|value| *value > 0));
    let total: i32 = frsum.iter().sum();
    assert!(total > 0);
}

#[test]
fn mapsearch_finds_first_block() {
    let map = [0xffu8; 8];
    assert_eq!(mapsearch(8, 64, 0, 0, &map, 8).expect("search"), 0);
    let mut partial = [0u8; 8];
    partial[0] = 0x0f;
    assert_eq!(mapsearch(8, 64, 0, 0, &partial, 4).expect("search4"), 0);
}

#[test]
fn mapsearch_skips_used_block() {
    let mut map = [0xffu8; 8];
    map[0] = 0;
    assert_eq!(mapsearch(8, 64, 0, 0, &map, 8).expect("search"), 8);
}

#[test]
fn mapsearch_wraps_to_zero() {
    let mut map = [0u8; 8];
    map[0] = 0xff;
    assert_eq!(mapsearch(8, 64, 8, 8, &map, 8).expect("wrap"), 0);
}

#[test]
fn mapsearch_without_space_is_nospace() {
    let map = [0u8; 8];
    assert_eq!(mapsearch(8, 64, 0, 0, &map, 8), Err(UfsError::NoSpace));
}

fn check_every_subblock(frag: u32) {
    for byte in 0..2 {
        for start in (0..NBBY as u32).step_by(frag as usize) {
            let mut map = [0u8; 2];
            map[byte] = (((1u16 << frag) - 1) << start) as u8;
            let expected = byte as u32 * NBBY as u32 + start;
            for (pref, rotor) in [(0, 0), (8, 0), (0, 8)] {
                assert_eq!(
                    mapsearch(frag, 16, pref, rotor, &map, frag),
                    Ok(expected),
                    "frag={frag} byte={byte} start={start} pref={pref} rotor={rotor}"
                );
            }
        }
    }
}

#[test]
fn mapsearch_visits_every_subblock_frag1() {
    check_every_subblock(1);
}

#[test]
fn mapsearch_visits_every_subblock_frag2() {
    check_every_subblock(2);
}

#[test]
fn mapsearch_visits_every_subblock_frag4() {
    check_every_subblock(4);
}

// Independent bit-by-bit model: find maximal runs of exactly allocsiz within
// each filesystem block, in preferred-byte/wrap order. No production masks,
// tables, block_map or mapsearch helper are used to compute the answer.
fn reference_search(map: &[u8; 2], frag: usize, allocsiz: usize, start: usize) -> Option<u32> {
    for byte in (start..2).chain(0..start) {
        for block in (0..NBBY).step_by(frag) {
            let mut pos = block;
            while pos < block + frag {
                if map[byte] & (1 << pos) == 0 {
                    pos += 1;
                    continue;
                }
                let begin = pos;
                while pos < block + frag && map[byte] & (1 << pos) != 0 {
                    pos += 1;
                }
                if pos - begin == allocsiz {
                    return Some((byte * NBBY + begin) as u32);
                }
            }
        }
    }
    None
}

#[test]
fn mapsearch_matches_all_byte_patterns_and_run_sizes() {
    let mut cases = 0;
    for frag in [1, 2, 4, 8] {
        for allocsiz in 1..=frag {
            for pattern in 0..=u8::MAX {
                let map = [pattern, pattern.rotate_left(3)];
                for start in [0, 1] {
                    let expected =
                        reference_search(&map, frag, allocsiz, start).ok_or(UfsError::NoSpace);
                    assert_eq!(
                        mapsearch(
                            frag as u32,
                            16,
                            (start * NBBY) as u32,
                            0,
                            &map,
                            allocsiz as u32
                        ),
                        expected,
                        "frag={frag} size={allocsiz} pattern={pattern:#04x} start={start}"
                    );
                    cases += 1;
                }
            }
        }
    }
    assert_eq!(cases, 7680);
}

#[test]
fn mapsearch_does_not_join_runs_across_filesystem_blocks() {
    assert_eq!(
        mapsearch(4, 8, 0, 0, &[0b0011_1100], 4),
        Err(UfsError::NoSpace)
    );
    assert_eq!(mapsearch(8, 8, 0, 0, &[0xff], 4), Err(UfsError::NoSpace));
    assert_eq!(mapsearch(8, 8, 0, 0, &[0xff], 8), Ok(0));
}
