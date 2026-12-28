// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the VideoCore property codec.

use super::*;

fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

/// Turn an encoded request into the firmware's success response.
fn respond(buffer: &mut [u8], len: usize, info: &DisplayInfo) {
    put_u32(buffer, 4, RESPONSE_SUCCESS);
    let mut cursor = HEADER_BYTES;
    while cursor < len {
        let tag = read_u32(buffer, cursor);
        if tag == 0 {
            break;
        }
        let buffer_bytes = read_u32(buffer, cursor + 4) as usize;
        let (response_len, values): (u32, &[u32]) = match tag {
            TAG_SET_PHYSICAL_WH => (8, &[info.width, info.height]),
            TAG_SET_VIRTUAL_WH => (8, &[info.width, info.height]),
            TAG_SET_VIRTUAL_OFFSET => (8, &[0, 0]),
            TAG_SET_DEPTH => (4, &[info.depth]),
            TAG_SET_ALPHA_MODE => (4, &[ALPHA_MODE_IGNORED]),
            TAG_SET_PIXEL_ORDER => (4, &[info.pixel_order]),
            TAG_ALLOCATE_BUFFER => (8, &[info.address, info.size]),
            TAG_GET_PITCH => (4, &[info.pitch]),
            _ => (0, &[]),
        };
        put_u32(buffer, cursor + 8, RESPONSE_BIT | response_len);
        for (index, value) in values.iter().enumerate() {
            put_u32(buffer, cursor + TAG_HEADER_BYTES + index * 4, *value);
        }
        cursor += TAG_HEADER_BYTES + buffer_bytes;
    }
}

fn info() -> DisplayInfo {
    DisplayInfo {
        address: 0xc000_0000,
        size: 1280 * 720 * 4,
        pitch: 4096,
        width: 1280,
        height: 720,
        virtual_width: 1280,
        virtual_height: 720,
        offset_x: 0,
        offset_y: 0,
        depth: 32,
        pixel_order: PIXEL_ORDER_RGB,
    }
}

#[test]
fn encodes_the_documented_tag_sequence() {
    let mut buffer = [0u8; MAX_PROPERTY_BYTES];
    let len = encode_request(&mut buffer, &DisplayRequest::default()).expect("encode");
    assert_eq!(len, 156);
    assert_eq!(read_u32(&buffer, 0), 156);
    assert_eq!(read_u32(&buffer, 4), 0);
    assert_eq!(read_u32(&buffer, 8), TAG_SET_PHYSICAL_WH);
    assert_eq!(read_u32(&buffer, 12), 8);
    assert_eq!(read_u32(&buffer, 16), 8);
    assert_eq!(read_u32(&buffer, 20), 1280);
    assert_eq!(read_u32(&buffer, 24), 720);
    assert_eq!(read_u32(&buffer, len - 4), 0);
}

#[test]
fn decodes_a_successful_response() {
    let mut buffer = [0u8; MAX_PROPERTY_BYTES];
    let len = encode_request(&mut buffer, &DisplayRequest::default()).expect("encode");
    let expected = info();
    respond(&mut buffer, len, &expected);
    assert_eq!(decode_response(&buffer[..len]), Ok(expected));
}

#[test]
fn rejects_a_firmware_error_code() {
    let mut buffer = [0u8; MAX_PROPERTY_BYTES];
    let len = encode_request(&mut buffer, &DisplayRequest::default()).expect("encode");
    let expected = info();
    respond(&mut buffer, len, &expected);
    put_u32(&mut buffer, 4, 0x8000_0001);
    assert_eq!(
        decode_response(&buffer[..len]),
        Err(MailboxError::FirmwareError)
    );
}

#[test]
fn rejects_a_tag_without_the_response_bit() {
    let mut buffer = [0u8; MAX_PROPERTY_BYTES];
    let len = encode_request(&mut buffer, &DisplayRequest::default()).expect("encode");
    let expected = info();
    respond(&mut buffer, len, &expected);
    put_u32(&mut buffer, 16, 8);
    assert_eq!(
        decode_response(&buffer[..len]),
        Err(MailboxError::TagFailed(TAG_SET_PHYSICAL_WH))
    );
}

#[test]
fn rejects_a_missing_tag() {
    let mut buffer = [0u8; MAX_PROPERTY_BYTES];
    let len = encode_request(&mut buffer, &DisplayRequest::default()).expect("encode");
    let expected = info();
    respond(&mut buffer, len, &expected);
    // Overwrite the first tag with the zero terminator.
    put_u32(&mut buffer, 8, 0);
    assert_eq!(
        decode_response(&buffer[..len]),
        Err(MailboxError::MalformedResponse)
    );
}

#[test]
fn rejects_an_allocation_smaller_than_pitch_times_height() {
    let mut buffer = [0u8; MAX_PROPERTY_BYTES];
    let len = encode_request(&mut buffer, &DisplayRequest::default()).expect("encode");
    let mut expected = info();
    expected.size = 4096;
    respond(&mut buffer, len, &expected);
    assert_eq!(
        decode_response(&buffer[..len]),
        Err(MailboxError::AllocationTooSmall)
    );
}

/// FreeBSD `bcm2838_memmap` maps ARM 0..1 GiB to the VideoCore legacy master view at
/// `0xC000_0000..0x1_0000_0000`; the property-buffer address written to mailbox channel 8
/// is a bus address, not the ARM physical address.
#[test]
fn maps_the_property_buffer_to_the_videocore_bus_window() {
    assert_eq!(armc_to_vcbus(0x0000_0000), Some(0xC000_0000));
    assert_eq!(armc_to_vcbus(0x0020_0000), Some(0xC020_0000));
    assert_eq!(armc_to_vcbus(0x3FFF_F000), Some(0xFFFF_F000));
    assert_eq!(armc_to_vcbus(0x4000_0000), None);
}

/// FreeBSD `bcm283x_vcbus_to_armc` maps the firmware's allocation address back to ARM
/// physical and keeps the donor's identity fallback for an address outside the alias.
#[test]
fn maps_the_firmware_display_address_back_to_arm_physical() {
    assert_eq!(vcbus_to_armc(0xC000_0000), 0x0000_0000);
    assert_eq!(vcbus_to_armc(0xC020_0000), 0x0020_0000);
    assert_eq!(vcbus_to_armc(0x0020_0000), 0x0020_0000);
}

/// NetBSD `rpi_fb_init` rejects a mode whose `ALLOCATE_BUFFER` address is zero even when the
/// size and geometry are valid.
#[test]
fn rejects_a_zero_display_address() {
    let mut buffer = [0u8; MAX_PROPERTY_BYTES];
    let len = encode_request(&mut buffer, &DisplayRequest::default()).expect("encode");
    let mut expected = info();
    expected.address = 0;
    respond(&mut buffer, len, &expected);
    assert_eq!(
        decode_response(&buffer[..len]),
        Err(MailboxError::MalformedResponse)
    );
}

#[test]
fn encodes_and_decodes_the_firmware_geometry_query() {
    let mut buffer = [0u8; MAX_PROPERTY_BYTES];
    let len = encode_geometry_request(&mut buffer).expect("encode");
    assert_eq!(len, 32);
    assert_eq!(read_u32(&buffer, 0), 32);
    assert_eq!(read_u32(&buffer, 8), TAG_GET_PHYSICAL_WH);
    assert_eq!(read_u32(&buffer, 12), 8);
    assert_eq!(read_u32(&buffer, 16), 0);
    put_u32(&mut buffer, 4, RESPONSE_SUCCESS);
    put_u32(&mut buffer, 16, RESPONSE_BIT | 8);
    put_u32(&mut buffer, 20, 1920);
    put_u32(&mut buffer, 24, 1080);
    assert_eq!(decode_geometry_response(&buffer[..len]), Ok((1920, 1080)));
}

#[test]
fn rejects_nonzero_virtual_offset_or_wrong_alpha() {
    let mut buffer = [0u8; MAX_PROPERTY_BYTES];
    let len = encode_request(&mut buffer, &DisplayRequest::default()).expect("encode");
    let expected = info();
    respond(&mut buffer, len, &expected);
    // Locate TAG_SET_VIRTUAL_OFFSET and change its first value.
    let mut cursor = HEADER_BYTES;
    let mut found = false;
    while cursor < len {
        let tag = read_u32(&buffer, cursor);
        if tag == 0 {
            break;
        }
        let bytes = read_u32(&buffer, cursor + 4) as usize;
        if tag == TAG_SET_VIRTUAL_OFFSET {
            put_u32(&mut buffer, cursor + TAG_HEADER_BYTES, 4);
            found = true;
            break;
        }
        cursor += TAG_HEADER_BYTES + bytes;
    }
    assert!(found);
    assert_eq!(
        decode_response(&buffer[..len]),
        Err(MailboxError::MalformedResponse)
    );
}

fn edid_block_at(width: u32, height: u32, slot: usize) -> [u8; EDID_BLOCK_BYTES] {
    let mut block = [0u8; EDID_BLOCK_BYTES];
    block[18..20].copy_from_slice(&[1, 4]);
    block[..8].copy_from_slice(&[0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00]);
    let start = EDID_DESCRIPTOR_START + slot * EDID_DESCRIPTOR_BYTES;
    let descriptor = &mut block[start..start + EDID_DESCRIPTOR_BYTES];
    descriptor[0] = 0x02;
    descriptor[1] = 0x3a; // 148.5 MHz
    descriptor[2] = (width & 0xff) as u8;
    descriptor[4] = (((width >> 8) & 0x0f) as u8) << 4;
    descriptor[5] = (height & 0xff) as u8;
    descriptor[7] = (((height >> 8) & 0x0f) as u8) << 4;
    let sum = block[..EDID_BLOCK_BYTES - 1]
        .iter()
        .fold(0u8, |sum, byte| sum.wrapping_add(*byte));
    block[EDID_BLOCK_BYTES - 1] = 0u8.wrapping_sub(sum);
    block
}

fn edid_block(width: u32, height: u32) -> [u8; EDID_BLOCK_BYTES] {
    edid_block_at(width, height, 0)
}

fn respond_edid(buffer: &mut [u8], len: usize, edid: &[u8; EDID_BLOCK_BYTES], status: u32) {
    put_u32(buffer, 4, RESPONSE_SUCCESS);
    let mut cursor = HEADER_BYTES;
    while cursor < len {
        let tag = read_u32(buffer, cursor);
        if tag == 0 {
            break;
        }
        let buffer_bytes = read_u32(buffer, cursor + 4) as usize;
        if tag == TAG_GET_EDID_BLOCK {
            put_u32(buffer, cursor + 8, RESPONSE_BIT | EDID_TAG_PAYLOAD_BYTES);
            put_u32(buffer, cursor + 12, 0);
            put_u32(buffer, cursor + 16, status);
            buffer[cursor + 20..cursor + 20 + EDID_BLOCK_BYTES].copy_from_slice(edid);
        }
        cursor += TAG_HEADER_BYTES + buffer_bytes;
    }
}

#[test]
fn encodes_an_edid_block_request_with_a_136_byte_payload() {
    let mut buffer = [0u8; MAX_PROPERTY_BYTES];
    let len = encode_edid_request(&mut buffer, 0).expect("encode");
    assert_eq!(len, 160);
    assert_eq!(read_u32(&buffer, 0), 160);
    assert_eq!(read_u32(&buffer, 8), TAG_GET_EDID_BLOCK);
    assert_eq!(read_u32(&buffer, 12), EDID_TAG_PAYLOAD_BYTES);
    assert_eq!(read_u32(&buffer, 16), 4);
    assert_eq!(read_u32(&buffer, 20), 0);
    assert_eq!(read_u32(&buffer, len - 4), 0);
}

#[test]
fn decodes_the_edid_preferred_timing_from_the_response() {
    let mut buffer = [0u8; MAX_PROPERTY_BYTES];
    let len = encode_edid_request(&mut buffer, 0).expect("encode");
    let edid = edid_block(1920, 1080);
    respond_edid(&mut buffer, len, &edid, 0);
    assert_eq!(decode_edid_response(&buffer[..len]), Ok((1920, 1080)));
}

#[test]
fn edid_extension_reply_must_match_requested_block() {
    let mut buf = [0; MAX_PROPERTY_BYTES];
    let len = encode_edid_request(&mut buf, 1).unwrap();
    let block = edid_block(800, 600);
    respond_edid(&mut buf, len, &block, 0);
    assert!(decode_block(&buf, 1).is_err());
    put_u32(&mut buf, 20, 1);
    assert_eq!(decode_block(&buf, 1).unwrap(), block);
}

fn panel_monitor() -> Monitor {
    let mut block = edid_block(1024, 600);
    block[24] = 2;
    block[54..66].copy_from_slice(&[0x24, 0x13, 0, 0x20, 0x41, 88, 24, 0x20, 40, 104, 0x36, 0]);
    block[71] = 0x1a;
    block[127] = block[..127].iter().fold(0u8, |s, b| s.wrapping_sub(*b));
    Monitor::parse(&block).unwrap()
}

#[test]
fn hdmi_zero_clock_with_metadata_allows_set_and_delayed_readback() {
    let mut target = None;
    let mut reads = 0;
    let mut exchange = |msg: &mut [u8]| {
        let size = read_u32(msg, 12);
        put_u32(msg, 4, RESPONSE_SUCCESS);
        put_u32(msg, 16, RESPONSE_BIT | size);
        match read_u32(msg, 8) {
            0x40013 => put_u32(msg, 20, 1),
            0x40016 => put_u32(msg, 20, 7),
            0x40018 => put_u32(msg, 24, 297_000_000),
            0x40017 => {
                assert_eq!(read_u32(msg, 20), 7);
                reads += 1;
                if reads <= 2 {
                    put_u32(msg, 20, 7 | (16 << 16));
                    put_u32(msg, 52, 3);
                } else {
                    msg[20..56].copy_from_slice(&target.unwrap_or([0; 36]));
                }
            }
            0x48017 => {
                assert_eq!(read_u32(msg, 20), 7);
                assert_eq!(read_u32(msg, 24), 49000);
                assert!(target.replace(msg[20..56].try_into().unwrap()).is_none());
                put_u32(msg, 16, RESPONSE_BIT);
            }
            _ => panic!(),
        }
        true
    };
    let signal = hdmi::select(&mut exchange, Some(&panel_monitor())).unwrap();
    assert!(!signal.verified());
    let active = signal.after_allocation(&mut exchange).unwrap();
    assert!(active.verified());
    assert_eq!(active.geometry(), (1024, 600));
    assert_eq!(reads, 3);
}

#[test]
fn hdmi_trace_identifies_unanswered_enumeration() {
    let mut log = std::string::String::new();
    {
        let mut exchange = hdmi::traced(
            |msg| {
                put_u32(msg, 4, RESPONSE_SUCCESS);
                true
            },
            |line| {
                use core::fmt::Write;
                writeln!(log, "{line}").unwrap();
            },
        );
        assert!(hdmi::select(&mut exchange, Some(&panel_monitor())).is_none());
    }
    assert!(log.contains("GET_NUM_DISPLAYS"));
    assert!(log.contains("status=80000000 response=00000000"));
}

#[test]
fn malformed_current_signal_is_not_an_absent_readback() {
    let monitor = panel_monitor();
    let mut exchange = |msg: &mut [u8]| {
        let size = read_u32(msg, 12);
        put_u32(msg, 4, RESPONSE_SUCCESS);
        put_u32(msg, 16, RESPONSE_BIT | size);
        match read_u32(msg, 8) {
            0x40013 => put_u32(msg, 20, 1),
            0x40016 => put_u32(msg, 20, 2),
            0x40017 => put_u32(msg, 24, 49000), // nonzero clock but invalid totals
            _ => panic!("must stop at malformed readback"),
        }
        true
    };
    assert!(hdmi::select(&mut exchange, Some(&monitor)).is_none());
}

#[test]
fn hdmi_pi4_extended_limits_and_unanswered_set_are_provisional() {
    for (limit, status, expected) in [
        (300_000_000, RESPONSE_SUCCESS, true),
        (48_000_000, RESPONSE_SUCCESS, false),
        (300_000_000, 0x80000001, false),
    ] {
        let mut writes = 0;
        let signal = hdmi::select(
            &mut |msg| {
                let size = read_u32(msg, 12);
                put_u32(msg, 4, RESPONSE_SUCCESS);
                put_u32(msg, 16, RESPONSE_BIT | size);
                match read_u32(msg, 8) {
                    0x40013 => put_u32(msg, 20, 1),
                    0x40016 => put_u32(msg, 20, 2),
                    0x40017 => assert_eq!(read_u32(msg, 24), 0),
                    0x40018 => {
                        put_u32(msg, 16, RESPONSE_BIT | 16);
                        put_u32(msg, 20, limit);
                        put_u32(msg, 24, 300_000_000);
                    }
                    0x48017 => {
                        writes += 1;
                        assert_eq!(read_u32(msg, 24), 49000);
                        put_u32(msg, 4, status);
                        put_u32(msg, 16, 0);
                    }
                    _ => panic!(),
                }
                true
            },
            Some(&panel_monitor()),
        );
        assert_eq!(writes, usize::from(limit >= 49_000_000));
        assert_eq!(
            signal.map(|s| (s.geometry(), s.verified())),
            expected.then_some(((1024, 600), false))
        );
    }
}

#[test]
fn hdmi_programs_valid_dtd_when_get_timing_is_unavailable() {
    let monitor = panel_monitor();
    for ack in [false, true] {
        let mut writes = 0;
        let signal = hdmi::select(
            &mut |msg| {
                let size = read_u32(msg, 12);
                put_u32(msg, 4, RESPONSE_SUCCESS);
                match read_u32(msg, 8) {
                    0x40013 => put_u32(msg, 20, 1),
                    0x40016 => put_u32(msg, 20, 2),
                    0x40018 => put_u32(msg, 20, 297_000_000),
                    0x40017 => return true,
                    0x48017 => {
                        writes += 1;
                        assert_eq!(read_u32(msg, 24), 49_000);
                        assert_eq!(read_u32(msg, 32), (1312 << 16) | 1168);
                        assert_eq!(read_u32(msg, 44), 624);
                        if ack {
                            put_u32(msg, 16, RESPONSE_BIT);
                        }
                        return true;
                    }
                    _ => panic!(),
                }
                put_u32(msg, 16, RESPONSE_BIT | size);
                true
            },
            Some(&monitor),
        );
        assert_eq!(writes, 1);
        assert_eq!(
            signal.map(|s| (s.geometry(), s.verified())),
            ack.then_some(((1024, 600), false))
        );
    }
}

#[test]
fn hdmi_switches_signal_only_after_validated_preference_and_checks_readback() {
    let mut block = edid_block(1024, 600);
    block[24] = 2;
    block[54..66].copy_from_slice(&[0x00, 0x14, 0, 0x40, 0x41, 88, 35, 0x20, 40, 80, 0x35, 0]);
    block[71] = 0x1a;
    block[127] = block[..127].iter().fold(0u8, |s, b| s.wrapping_sub(*b));
    let monitor = Monitor::parse(&block).unwrap();
    let old = [
        2,
        148500,
        2008 << 16 | 1920,
        2200 << 16 | 2052,
        1080 << 16,
        1089 << 16 | 1084,
        1125,
        60,
        3,
    ];
    let new = [
        2,
        51200,
        1064 << 16 | 1024,
        1344 << 16 | 1144,
        600 << 16,
        608 << 16 | 603,
        635,
        60,
        1,
    ];
    for (auto, limit, corrupt, sets) in [
        (true, 297000000, false, 1),
        (true, 297000000, true, 2),
        (false, 297000000, false, 0),
        (true, 50000000, false, 0),
    ] {
        let mut current = old;
        let mut writes = 0;
        let mut exchange = |msg: &mut [u8]| {
            let size = read_u32(msg, 12);
            assert_eq!(msg.len(), size as usize + 24);
            assert_eq!(read_u32(msg, 16), 0);
            let reply: &[u32] = match read_u32(msg, 8) {
                0x40013 => &[1],
                0x40016 => &[2],
                0x40018 => &[limit, limit],
                0x40017 => {
                    assert_eq!(read_u32(msg, 20), 2);
                    &current
                }
                0x48017 => {
                    let request = core::array::from_fn(|i| read_u32(msg, 20 + i * 4));
                    assert_eq!(request, if writes == 0 { new } else { old });
                    current = request;
                    if corrupt && writes == 0 {
                        current[1] += 1000;
                    }
                    writes += 1;
                    &current
                }
                _ => panic!("unexpected tag"),
            };
            put_u32(msg, 4, RESPONSE_SUCCESS);
            put_u32(msg, 16, RESPONSE_BIT | size);
            for (i, &word) in reply.iter().enumerate() {
                put_u32(msg, 20 + i * 4, word);
            }
            true
        };
        let signal = hdmi::select(&mut exchange, auto.then_some(&monitor)).unwrap();
        assert_eq!(
            signal.frame_millihz(),
            if sets == 1 { 59_993 } else { 60_000 }
        );
        assert!(signal.verify(&mut exchange));
        assert_eq!(
            signal.geometry(),
            if sets == 1 { (1024, 600) } else { (1920, 1080) }
        );
        assert_eq!(writes, sets);
    }
}

#[test]
fn hdmi_rejects_missing_or_ambiguous_display_without_setting_timing() {
    for count in [0, 2] {
        assert!(
            hdmi::select(
                &mut |msg| {
                    assert_eq!(read_u32(msg, 8), 0x40013);
                    put_u32(msg, 4, RESPONSE_SUCCESS);
                    put_u32(msg, 16, RESPONSE_BIT | 4);
                    put_u32(msg, 20, count);
                    true
                },
                None
            )
            .is_none()
        );
    }
    assert!(hdmi::select(&mut |_| false, None).is_none());
    assert!(hdmi::select(&mut |_| true, None).is_none());
}

#[test]
fn edid_identifies_odd_pi4_horizontal_timings_without_rounding() {
    let mut block = edid_block(1024, 600);
    block[54..66].copy_from_slice(&[0x24, 0x13, 0, 0x20, 0x41, 88, 22, 0x20, 5, 13, 0x23, 0]);
    block[71] = 0x1c;
    block[127] = block[..127].iter().fold(0u8, |s, b| s.wrapping_sub(*b));
    let display = Monitor::parse(&block).unwrap();
    assert!(!display.preferred);
    let mode = display.progressive.unwrap();
    assert_eq!(mode.horizontal, [1024, 0, 5, 13, 270]);
    assert!(!mode.even_horizontal());
}

#[test]
fn edid_preserves_custom_progressive_timing_and_monitor_filter() {
    let mut block = edid_block(1024, 600);
    block[8..10].copy_from_slice(&0x0443u16.to_be_bytes()); // ABC
    block[24] = 2;
    block[54..66].copy_from_slice(&[0x00, 0x14, 0, 0x40, 0x41, 88, 35, 0x20, 40, 80, 0x35, 0]);
    block[71] = 0x1a;
    block[75] = 0xfc;
    block[77..90].copy_from_slice(b"Test LCD\n    ");
    let mut buffer = [0; MAX_PROPERTY_BYTES];
    let len = encode_edid_request(&mut buffer, 0).unwrap();
    for (flags, front, valid) in [(0x1a, 40, true), (0x9a, 40, false), (0x1a, 250, false)] {
        block[71] = flags;
        block[62] = front;
        block[127] = block[..127].iter().fold(0u8, |s, b| s.wrapping_sub(*b));
        respond_edid(&mut buffer, len, &block, 0);
        let display = decode_monitor(&buffer[..len]).unwrap();
        assert_eq!(display.geometry, (1024, 600));
        assert_eq!(display.name(), Some("ABC-Test_LCD"));
        assert_eq!(display.progressive.is_some(), valid);
        if let Some(mode) = display.progressive {
            assert!(display.preferred && mode.even_horizontal());
            assert_eq!(mode.horizontal, [1024, 1, 40, 80, 200]);
            assert_eq!(mode.vertical, [600, 0, 3, 5, 27]);
            assert_eq!(mode.clock_hz, 51_200_000);
            assert_eq!(mode.refresh_millihz(), 59_993);
        }
    }
}

#[test]
fn skips_monitor_descriptors_and_uses_the_next_detailed_timing() {
    let edid = edid_block_at(2560, 1440, 1);
    assert_eq!(preferred_timing(&edid), Some((2560, 1440)));
}

#[test]
fn reads_high_nibble_active_dimension_bits() {
    let edid = edid_block(3840, 2160);
    assert_eq!(preferred_timing(&edid), Some((3840, 2160)));
}

#[test]
fn rejects_an_edid_with_a_bad_checksum_or_status() {
    let mut edid = edid_block(1920, 1080);
    edid[20] ^= 0x01;
    assert_eq!(preferred_timing(&edid), None);

    let mut buffer = [0u8; MAX_PROPERTY_BYTES];
    let len = encode_edid_request(&mut buffer, 0).expect("encode");
    let good = edid_block(1920, 1080);
    respond_edid(&mut buffer, len, &good, 1);
    assert_eq!(
        decode_edid_response(&buffer[..len]),
        Err(MailboxError::FirmwareError)
    );
}

#[test]
fn rejects_an_edid_with_no_detailed_timing() {
    let edid = edid_block(0, 0);
    assert_eq!(preferred_timing(&edid), None);
}

#[test]
fn encodes_and_decodes_overscan_requests() {
    let mut buffer = [0u8; MAX_PROPERTY_BYTES];
    let query_len = encode_overscan_query(&mut buffer).expect("query encode");
    assert_eq!(query_len, 40);
    assert_eq!(read_u32(&buffer, 8), TAG_GET_OVERSCAN);
    assert_eq!(read_u32(&buffer, 12), 16);
    assert_eq!(read_u32(&buffer, 16), 0);

    put_u32(&mut buffer, 4, RESPONSE_SUCCESS);
    put_u32(&mut buffer, 16, RESPONSE_BIT | 16);
    put_u32(&mut buffer, 20, 0);
    put_u32(&mut buffer, 24, 0);
    put_u32(&mut buffer, 28, 0);
    put_u32(&mut buffer, 32, 0);
    assert_eq!(
        decode_overscan_response(&buffer[..query_len], TAG_GET_OVERSCAN),
        Ok([0; 4])
    );

    let set_len = encode_overscan_request(&mut buffer, [0; 4]).expect("set encode");
    assert_eq!(set_len, 40);
    assert_eq!(read_u32(&buffer, 8), TAG_SET_OVERSCAN);
    assert_eq!(read_u32(&buffer, 16), 16);
    assert_eq!(read_u32(&buffer, 20), 0);
    put_u32(&mut buffer, 4, RESPONSE_SUCCESS);
    put_u32(&mut buffer, 16, RESPONSE_BIT | 16);
    assert_eq!(
        decode_overscan_response(&buffer[..set_len], TAG_SET_OVERSCAN),
        Ok([0; 4])
    );
    put_u32(&mut buffer, 20, 1);
    assert_eq!(
        decode_overscan_response(&buffer[..set_len], TAG_SET_OVERSCAN),
        Ok([1, 0, 0, 0])
    );
}

#[test]
fn rejects_malformed_overscan_and_virtual_geometry_responses() {
    let mut buffer = [0u8; MAX_PROPERTY_BYTES];
    let query_len = encode_overscan_query(&mut buffer).expect("query encode");
    put_u32(&mut buffer, 4, RESPONSE_SUCCESS);
    put_u32(&mut buffer, 16, RESPONSE_BIT | 12);
    assert_eq!(
        decode_overscan_response(&buffer[..query_len], TAG_GET_OVERSCAN),
        Err(MailboxError::MalformedResponse)
    );
    put_u32(&mut buffer, 16, 0);
    assert_eq!(
        decode_overscan_response(&buffer[..query_len], TAG_GET_OVERSCAN),
        Err(MailboxError::TagFailed(TAG_GET_OVERSCAN))
    );

    let mut buffer = [0u8; MAX_PROPERTY_BYTES];
    let len = encode_request(&mut buffer, &DisplayRequest::default()).expect("encode");
    let expected = info();
    respond(&mut buffer, len, &expected);
    let mut cursor = HEADER_BYTES;
    let mut found = false;
    while cursor < len {
        let tag = read_u32(&buffer, cursor);
        if tag == 0 {
            break;
        }
        let bytes = read_u32(&buffer, cursor + 4) as usize;
        if tag == TAG_SET_VIRTUAL_WH {
            put_u32(&mut buffer, cursor + TAG_HEADER_BYTES, 1024);
            put_u32(&mut buffer, cursor + TAG_HEADER_BYTES + 4, 600);
            found = true;
            break;
        }
        cursor += TAG_HEADER_BYTES + bytes;
    }
    assert!(found);
    assert_eq!(
        decode_response(&buffer[..len]),
        Err(MailboxError::MalformedResponse)
    );
}

#[test]
fn accepts_bgr_pixel_order_from_the_firmware() {
    let mut buffer = [0u8; MAX_PROPERTY_BYTES];
    let len = encode_request(&mut buffer, &DisplayRequest::default()).expect("encode");
    let mut expected = info();
    expected.pixel_order = PIXEL_ORDER_BGR;
    respond(&mut buffer, len, &expected);
    assert_eq!(decode_response(&buffer[..len]), Ok(expected));
}

#[test]
fn recovers_full_raster_only_when_a_nonzero_overscan_border_was_cleared() {
    assert_eq!(
        recover_display_mode((1024, 600), Some([0; 4]), Some([0; 4])),
        (1024, 600)
    );
    assert_eq!(
        recover_display_mode((928, 504), Some([48, 48, 48, 48]), Some([0; 4])),
        (1024, 600)
    );
    assert_eq!(
        recover_display_mode((928, 504), Some([48, 48, 48, 48]), Some([48, 48, 48, 48])),
        (928, 504)
    );
    assert_eq!(
        recover_display_mode((928, 504), Some([48, 48, 48, 48]), None),
        (928, 504)
    );
    assert_eq!(
        recover_display_mode((928, 504), None, Some([0; 4])),
        (928, 504)
    );
    assert_eq!(
        recover_display_mode((u32::MAX, 504), Some([0, 0, 1, 1]), Some([0; 4])),
        (u32::MAX, 504)
    );
}

#[test]
fn rejects_a_short_buffer_and_unsupported_depth() {
    let mut small = [0u8; 16];
    assert_eq!(
        encode_request(&mut small, &DisplayRequest::default()),
        Err(MailboxError::BufferTooSmall)
    );
    let mut buffer = [0u8; MAX_PROPERTY_BYTES];
    let request = DisplayRequest {
        depth: 24,
        ..DisplayRequest::default()
    };
    assert_eq!(
        encode_request(&mut buffer, &request),
        Err(MailboxError::InvalidRequest)
    );
}
