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
