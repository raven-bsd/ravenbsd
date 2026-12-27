// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! VideoCore mailbox property-buffer codec for a linear firmware display buffer.
//!
//! A property buffer is `{size, code}` followed by tags and a zero terminator. Each tag is
//! `{tag, buffer_bytes, request_bytes}` plus `buffer_bytes` of value space. The firmware replies
//! with the request address, clears `code` to `RESPONSE_SUCCESS`, sets bit 31 of every tag's value
//! length and fills the value space. This module only owns those byte rules; the mailbox registers,
//! the physical address and the cache maintenance live in the kernel glue.

/// Largest property buffer this codec builds or accepts.
pub const MAX_PROPERTY_BYTES: usize = 160;

/// Size of one EDID base block in bytes.
pub const EDID_BLOCK_BYTES: usize = 128;
/// EDID base-block tag payload: block number, status and 128 EDID bytes.
const EDID_TAG_PAYLOAD_BYTES: u32 = 136;
/// Offset of the first 18-byte descriptor in an EDID base block.
const EDID_DESCRIPTOR_START: usize = 54;
/// Size of one EDID descriptor.
const EDID_DESCRIPTOR_BYTES: usize = 18;
/// Number of 18-byte descriptors in an EDID base block.
const EDID_DESCRIPTOR_COUNT: usize = 4;

/// `GET_PHYSICAL_W_H` (request `0x00040003`); returns the firmware's current display size.
pub const TAG_GET_PHYSICAL_WH: u32 = 0x0004_0003;
/// `SET_PHYSICAL_W_H` (request `0x00048003`).
pub const TAG_SET_PHYSICAL_WH: u32 = 0x0004_8003;
/// `SET_VIRTUAL_W_H` (request `0x00048004`).
pub const TAG_SET_VIRTUAL_WH: u32 = 0x0004_8004;
/// `SET_DEPTH` (request `0x00048005`).
pub const TAG_SET_DEPTH: u32 = 0x0004_8005;
/// `SET_PIXEL_ORDER` (request `0x00048006`).
pub const TAG_SET_PIXEL_ORDER: u32 = 0x0004_8006;
/// `SET_ALPHA_MODE` (request `0x00048007`).
pub const TAG_SET_ALPHA_MODE: u32 = 0x0004_8007;
/// `SET_VIRTUAL_OFFSET` (request `0x00048009`).
pub const TAG_SET_VIRTUAL_OFFSET: u32 = 0x0004_8009;
/// `GET_PITCH` (request `0x00040008`).
pub const TAG_GET_PITCH: u32 = 0x0004_0008;
/// `ALLOCATE_BUFFER` (request `0x00040001`); the response carries the base and size.
pub const TAG_ALLOCATE_BUFFER: u32 = 0x0004_0001;
/// `GET_EDID_BLOCK` (request `0x00030020`); returns one 128-byte EDID block.
pub const TAG_GET_EDID_BLOCK: u32 = 0x0003_0020;
/// `GET_OVERSCAN` (request `0x0004000a`); returns top, bottom, left, right padding.
pub const TAG_GET_OVERSCAN: u32 = 0x0004_000a;
/// `SET_OVERSCAN` (request `0x0004800a`); sets top, bottom, left, right padding.
pub const TAG_SET_OVERSCAN: u32 = 0x0004_800a;

/// `SET_PIXEL_ORDER` value: blue, green, red bytes.
pub const PIXEL_ORDER_BGR: u32 = 0;
/// `SET_PIXEL_ORDER` value: red, green, blue bytes.
pub const PIXEL_ORDER_RGB: u32 = 1;
/// `SET_ALPHA_MODE` value: ignore the alpha byte (FreeBSD `BCM2835_MBOX_ALPHA_MODE_IGNORED`).
pub const ALPHA_MODE_IGNORED: u32 = 2;

/// VideoCore uncached SDRAM alias base for the legacy master view.
pub const VCBUS_SDRAM_UNCACHED: u32 = 0xC000_0000;
/// Size of the SDRAM window the VideoCore legacy master view can address.
pub const VCBUS_SDRAM_WINDOW: u32 = 0x4000_0000;

/// Convert an ARM physical SDRAM address to the VideoCore bus address the mailbox expects.
///
/// The BCM2711 legacy master view exposes only the first 1 GiB of SDRAM, at
/// `0xC000_0000`; the mailbox doorbell and the firmware's `ALLOCATE_BUFFER`
/// response use that alias (FreeBSD `bcm2838_memmap`, `bcm283x_armc_to_vcbus`).
#[must_use]
pub fn armc_to_vcbus(physical: u32) -> Option<u32> {
    if physical >= VCBUS_SDRAM_WINDOW {
        None
    } else {
        Some(VCBUS_SDRAM_UNCACHED.wrapping_add(physical))
    }
}

/// Convert a VideoCore bus address back to the ARM physical address.
#[must_use]
pub fn vcbus_to_armc(vcbus: u32) -> u32 {
    if vcbus >= VCBUS_SDRAM_UNCACHED {
        vcbus.wrapping_sub(VCBUS_SDRAM_UNCACHED)
    } else {
        vcbus
    }
}

/// Firmware response success code.
const RESPONSE_SUCCESS: u32 = 0x8000_0000;
/// Tag value-length response bit.
const RESPONSE_BIT: u32 = 0x8000_0000;
/// Size of the property-buffer header.
const HEADER_BYTES: usize = 8;
/// Size of one tag header.
const TAG_HEADER_BYTES: usize = 12;
/// Number of tags checked by [`decode_response`].
const TAG_COUNT: u8 = 8;

/// A display request sent in one property message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayRequest {
    /// Physical and virtual width in pixels.
    pub width: u32,
    /// Physical and virtual height in pixels.
    pub height: u32,
    /// Bits per pixel (8, 16 or 32).
    pub depth: u32,
    /// `PIXEL_ORDER_RGB` or `PIXEL_ORDER_BGR`.
    pub pixel_order: u32,
    /// Alignment requested for the allocated buffer.
    pub alignment: u32,
}

impl Default for DisplayRequest {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            depth: 32,
            pixel_order: PIXEL_ORDER_RGB,
            alignment: 4096,
        }
    }
}

/// The firmware's answer to an [`DisplayRequest`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DisplayInfo {
    /// VideoCore bus address of the allocated buffer.
    pub address: u32,
    /// Allocated buffer length in bytes.
    pub size: u32,
    /// Bytes from one row start to the next.
    pub pitch: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Virtual buffer width in pixels.
    pub virtual_width: u32,
    /// Virtual buffer height in pixels.
    pub virtual_height: u32,
    /// Virtual buffer horizontal offset in pixels.
    pub offset_x: u32,
    /// Virtual buffer vertical offset in pixels.
    pub offset_y: u32,
    /// Bits per pixel.
    pub depth: u32,
    /// Pixel-order value echoed by the firmware.
    pub pixel_order: u32,
}

/// A mailbox codec or firmware failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MailboxError {
    /// The supplied slice is smaller than the message.
    BufferTooSmall,
    /// The request has a width, height or depth the console does not support.
    InvalidRequest,
    /// The firmware reported a non-success buffer code.
    FirmwareError,
    /// A tag is missing, duplicated, unknown or has an inconsistent length.
    MalformedResponse,
    /// A tag did not set its response bit.
    TagFailed(u32),
    /// Allocated buffer is too small for the returned pitch and height.
    AllocationTooSmall,
}

/// Encode one display request; returns the message length in bytes.
///
/// The caller must place the buffer at a 16-byte-aligned, physically contiguous address and send
/// its VideoCore bus alias (see [`armc_to_vcbus`]) on mailbox channel 8.
pub fn encode_request(buffer: &mut [u8], request: &DisplayRequest) -> Result<usize, MailboxError> {
    if request.width == 0
        || request.height == 0
        || !matches!(request.depth, 8 | 16 | 32)
        || !matches!(request.pixel_order, PIXEL_ORDER_BGR | PIXEL_ORDER_RGB)
    {
        return Err(MailboxError::InvalidRequest);
    }
    let mut writer = Writer::new(buffer);
    writer.u32(0)?; // size, patched below
    writer.u32(0)?; // request code
    writer.tag(TAG_SET_PHYSICAL_WH, 8, 8, &[request.width, request.height])?;
    writer.tag(TAG_SET_VIRTUAL_WH, 8, 8, &[request.width, request.height])?;
    writer.tag(TAG_SET_VIRTUAL_OFFSET, 8, 8, &[0, 0])?;
    writer.tag(TAG_SET_DEPTH, 4, 4, &[request.depth])?;
    writer.tag(TAG_SET_ALPHA_MODE, 4, 4, &[ALPHA_MODE_IGNORED])?;
    writer.tag(TAG_SET_PIXEL_ORDER, 4, 4, &[request.pixel_order])?;
    writer.tag(TAG_ALLOCATE_BUFFER, 8, 4, &[request.alignment])?;
    writer.tag(TAG_GET_PITCH, 4, 0, &[])?;
    writer.u32(0)?; // end tag
    let size = u32::try_from(writer.cursor).map_err(|_| MailboxError::BufferTooSmall)?;
    writer.set_u32(0, size)?;
    Ok(writer.cursor)
}

/// Encode a `GET_PHYSICAL_W_H` request; returns the message length in bytes.
///
/// FreeBSD `bcm2835_mbox_fb_get_w_h` asks the firmware for the geometry it has already
/// configured before allocating the ARM-visible framebuffer. This keeps the kernel's pixel
/// geometry equal to the active scanout instead of guessing from a separate EDID path.
pub fn encode_geometry_request(buffer: &mut [u8]) -> Result<usize, MailboxError> {
    let mut writer = Writer::new(buffer);
    writer.u32(0)?; // size, patched below
    writer.u32(0)?; // request code
    writer.tag(TAG_GET_PHYSICAL_WH, 8, 0, &[0, 0])?;
    writer.u32(0)?; // end tag
    let size = u32::try_from(writer.cursor).map_err(|_| MailboxError::BufferTooSmall)?;
    writer.set_u32(0, size)?;
    Ok(writer.cursor)
}

/// Decode a `GET_PHYSICAL_W_H` response into `(width, height)`.
pub fn decode_geometry_response(buffer: &[u8]) -> Result<(u32, u32), MailboxError> {
    let size = usize::try_from(get_u32(buffer, 0)?).map_err(|_| MailboxError::MalformedResponse)?;
    if size < HEADER_BYTES + 4 || size > buffer.len() || size > MAX_PROPERTY_BYTES {
        return Err(MailboxError::MalformedResponse);
    }
    if get_u32(buffer, 4)? != RESPONSE_SUCCESS {
        return Err(MailboxError::FirmwareError);
    }
    let mut cursor = HEADER_BYTES;
    let mut geometry = None;
    loop {
        let tag = get_u32(buffer, cursor)?;
        if tag == 0 {
            break;
        }
        let buffer_bytes = usize::try_from(get_u32(buffer, cursor + 4)?)
            .map_err(|_| MailboxError::MalformedResponse)?;
        let response = get_u32(buffer, cursor + 8)?;
        if response & RESPONSE_BIT == 0 {
            return Err(MailboxError::TagFailed(tag));
        }
        let value_bytes = usize::try_from(response & !RESPONSE_BIT)
            .map_err(|_| MailboxError::MalformedResponse)?;
        if value_bytes > buffer_bytes || value_bytes < 8 {
            return Err(MailboxError::MalformedResponse);
        }
        let values = cursor + TAG_HEADER_BYTES;
        let end = values
            .checked_add(buffer_bytes)
            .ok_or(MailboxError::MalformedResponse)?;
        if tag != TAG_GET_PHYSICAL_WH || geometry.is_some() || end > size {
            return Err(MailboxError::MalformedResponse);
        }
        let width = get_u32(buffer, values)?;
        let height = get_u32(buffer, values + 4)?;
        if width == 0 || height == 0 {
            return Err(MailboxError::MalformedResponse);
        }
        geometry = Some((width, height));
        cursor = end;
    }
    if cursor + 4 > size {
        return Err(MailboxError::MalformedResponse);
    }
    geometry.ok_or(MailboxError::MalformedResponse)
}

/// Encode one EDID block request; returns the message length in bytes.
///
/// The request carries the block number in the EDID tag payload and leaves room for the
/// firmware's status word and 128-byte base block. It uses the same mailbox channel and cache
/// rules as [`encode_request`].
pub fn encode_edid_request(buffer: &mut [u8], block: u32) -> Result<usize, MailboxError> {
    let mut writer = Writer::new(buffer);
    writer.u32(0)?; // size, patched below
    writer.u32(0)?; // request code
    writer.tag(TAG_GET_EDID_BLOCK, EDID_TAG_PAYLOAD_BYTES, 4, &[block])?;
    writer.u32(0)?; // end tag
    let size = u32::try_from(writer.cursor).map_err(|_| MailboxError::BufferTooSmall)?;
    writer.set_u32(0, size)?;
    Ok(writer.cursor)
}

#[path = "monitor.rs"]
mod monitor;
pub use monitor::Monitor;
#[path = "hdmi.rs"]
pub mod hdmi;

/// Decode the first preferred detailed timing from a 128-byte EDID base block.
///
/// NetBSD's `edid_parse` validates the EDID signature and checksum, then takes the first
/// descriptor with a nonzero pixel clock as a detailed timing. The horizontal active width is
/// `[2] | ([4] & 0xf0) << 4` and the vertical active height is `[5] | ([7] & 0xf0) << 4`
/// relative to the 18-byte descriptor; monitor descriptors have a zero pixel clock and are
/// skipped.
#[must_use]
pub fn preferred_timing(edid: &[u8]) -> Option<(u32, u32)> {
    monitor_info(edid).map(|display| display.geometry)
}

fn monitor_info(edid: &[u8]) -> Option<Monitor> {
    const SIGNATURE: [u8; 8] = [0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00];
    let block = edid.get(..EDID_BLOCK_BYTES)?;
    if block.get(..SIGNATURE.len()) != Some(&SIGNATURE[..]) {
        return None;
    }
    let checksum = block.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte));
    if checksum != 0 {
        return None;
    }
    for index in 0..EDID_DESCRIPTOR_COUNT {
        let start = EDID_DESCRIPTOR_START + index * EDID_DESCRIPTOR_BYTES;
        let descriptor = block.get(start..start + EDID_DESCRIPTOR_BYTES)?;
        if descriptor[0] == 0 && descriptor[1] == 0 {
            continue;
        }
        let width = u32::from(descriptor[2]) | (u32::from(descriptor[4] & 0xf0) << 4);
        let height = u32::from(descriptor[5]) | (u32::from(descriptor[7] & 0xf0) << 4);
        if width > 0 && height > 0 {
            return Some(Monitor::new(block, descriptor, (width, height), index));
        }
    }
    None
}

/// Decode an EDID block mailbox response into the monitor's preferred `(width, height)`.
pub fn decode_edid_response(buffer: &[u8]) -> Result<(u32, u32), MailboxError> {
    decode_monitor(buffer).map(|display| display.geometry)
}

/// Decode the base block before the next property request reuses the buffer.
pub fn decode_monitor(buffer: &[u8]) -> Result<Monitor, MailboxError> {
    let size = usize::try_from(get_u32(buffer, 0)?).map_err(|_| MailboxError::MalformedResponse)?;
    if size < HEADER_BYTES + 4 || size > buffer.len() || size > MAX_PROPERTY_BYTES {
        return Err(MailboxError::MalformedResponse);
    }
    if get_u32(buffer, 4)? != RESPONSE_SUCCESS {
        return Err(MailboxError::FirmwareError);
    }
    let mut cursor = HEADER_BYTES;
    let mut timing = None;
    loop {
        let tag = get_u32(buffer, cursor)?;
        if tag == 0 {
            break;
        }
        let buffer_bytes = usize::try_from(get_u32(buffer, cursor + 4)?)
            .map_err(|_| MailboxError::MalformedResponse)?;
        let response = get_u32(buffer, cursor + 8)?;
        if response & RESPONSE_BIT == 0 {
            return Err(MailboxError::TagFailed(tag));
        }
        let value_bytes = usize::try_from(response & !RESPONSE_BIT)
            .map_err(|_| MailboxError::MalformedResponse)?;
        if value_bytes > buffer_bytes || !value_bytes.is_multiple_of(4) {
            return Err(MailboxError::MalformedResponse);
        }
        let payload_bytes =
            usize::try_from(EDID_TAG_PAYLOAD_BYTES).map_err(|_| MailboxError::MalformedResponse)?;
        if tag != TAG_GET_EDID_BLOCK
            || timing.is_some()
            || buffer_bytes < payload_bytes
            || value_bytes < payload_bytes
        {
            return Err(MailboxError::MalformedResponse);
        }
        let values = cursor + TAG_HEADER_BYTES;
        let end = values
            .checked_add(buffer_bytes)
            .ok_or(MailboxError::MalformedResponse)?;
        if end > size {
            return Err(MailboxError::MalformedResponse);
        }
        let status = get_u32(buffer, values + 4)?;
        if get_u32(buffer, values)? != 0 {
            return Err(MailboxError::MalformedResponse);
        }
        if status != 0 {
            return Err(MailboxError::FirmwareError);
        }
        let data_start = values + 8;
        let data_end = data_start
            .checked_add(EDID_BLOCK_BYTES)
            .ok_or(MailboxError::MalformedResponse)?;
        if data_end > end {
            return Err(MailboxError::MalformedResponse);
        }
        let edid = buffer
            .get(data_start..data_end)
            .ok_or(MailboxError::MalformedResponse)?;
        timing = Some(monitor_info(edid).ok_or(MailboxError::MalformedResponse)?);
        cursor = end;
    }
    if cursor + 4 > size {
        return Err(MailboxError::MalformedResponse);
    }
    timing.ok_or(MailboxError::MalformedResponse)
}

/// Decode a firmware display response into [`DisplayInfo`].
pub fn decode_response(buffer: &[u8]) -> Result<DisplayInfo, MailboxError> {
    let size = usize::try_from(get_u32(buffer, 0)?).map_err(|_| MailboxError::MalformedResponse)?;
    if size < HEADER_BYTES + 4 || size > buffer.len() || size > MAX_PROPERTY_BYTES {
        return Err(MailboxError::MalformedResponse);
    }
    if get_u32(buffer, 4)? != RESPONSE_SUCCESS {
        return Err(MailboxError::FirmwareError);
    }

    let mut cursor = HEADER_BYTES;
    let mut seen = 0u16;
    let mut info = DisplayInfo::default();
    loop {
        let tag = get_u32(buffer, cursor)?;
        if tag == 0 {
            break;
        }
        let buffer_bytes = usize::try_from(get_u32(buffer, cursor + 4)?)
            .map_err(|_| MailboxError::MalformedResponse)?;
        let response = get_u32(buffer, cursor + 8)?;
        if response & RESPONSE_BIT == 0 {
            return Err(MailboxError::TagFailed(tag));
        }
        let value_bytes = usize::try_from(response & !RESPONSE_BIT)
            .map_err(|_| MailboxError::MalformedResponse)?;
        if value_bytes > buffer_bytes || !value_bytes.is_multiple_of(4) {
            return Err(MailboxError::MalformedResponse);
        }
        let values = cursor + TAG_HEADER_BYTES;
        let end = values
            .checked_add(buffer_bytes)
            .ok_or(MailboxError::MalformedResponse)?;
        if end > size {
            return Err(MailboxError::MalformedResponse);
        }
        let value = |index: usize| -> Result<u32, MailboxError> {
            if index
                .checked_mul(4)
                .is_none_or(|offset| offset + 4 > value_bytes)
            {
                return Err(MailboxError::MalformedResponse);
            }
            get_u32(buffer, values + index * 4)
        };
        let bit = match tag {
            TAG_SET_PHYSICAL_WH => {
                info.width = value(0)?;
                info.height = value(1)?;
                1 << 0
            }
            TAG_SET_VIRTUAL_WH => {
                let width = value(0)?;
                let height = value(1)?;
                if width != info.width || height != info.height {
                    return Err(MailboxError::MalformedResponse);
                }
                info.virtual_width = width;
                info.virtual_height = height;
                1 << 1
            }
            TAG_SET_VIRTUAL_OFFSET => {
                let x = value(0)?;
                let y = value(1)?;
                if x != 0 || y != 0 {
                    return Err(MailboxError::MalformedResponse);
                }
                info.offset_x = x;
                info.offset_y = y;
                1 << 2
            }
            TAG_SET_DEPTH => {
                info.depth = value(0)?;
                1 << 3
            }
            TAG_SET_ALPHA_MODE => {
                if value(0)? != ALPHA_MODE_IGNORED {
                    return Err(MailboxError::MalformedResponse);
                }
                1 << 4
            }
            TAG_SET_PIXEL_ORDER => {
                info.pixel_order = value(0)?;
                1 << 5
            }
            TAG_ALLOCATE_BUFFER => {
                info.address = value(0)?;
                info.size = value(1)?;
                1 << 6
            }
            TAG_GET_PITCH => {
                info.pitch = value(0)?;
                1 << 7
            }
            _ => return Err(MailboxError::MalformedResponse),
        };
        if seen & bit != 0 {
            return Err(MailboxError::MalformedResponse);
        }
        seen |= bit;
        cursor = end;
    }
    if cursor + 4 > size || seen != (1u16 << TAG_COUNT) - 1 {
        return Err(MailboxError::MalformedResponse);
    }
    if info.pixel_order != PIXEL_ORDER_RGB && info.pixel_order != PIXEL_ORDER_BGR {
        return Err(MailboxError::MalformedResponse);
    }
    if info.address == 0
        || info.width == 0
        || info.height == 0
        || info.virtual_width != info.width
        || info.virtual_height != info.height
        || info.offset_x != 0
        || info.offset_y != 0
        || info.depth == 0
        || info.pitch == 0
    {
        return Err(MailboxError::MalformedResponse);
    }
    let required = u64::from(info.pitch)
        .checked_mul(u64::from(info.height))
        .ok_or(MailboxError::MalformedResponse)?;
    if required > u64::from(info.size) {
        return Err(MailboxError::AllocationTooSmall);
    }
    Ok(info)
}

/// Encode a `GET_OVERSCAN` request; returns the message length in bytes.
pub fn encode_overscan_query(buffer: &mut [u8]) -> Result<usize, MailboxError> {
    let mut writer = Writer::new(buffer);
    writer.u32(0)?;
    writer.u32(0)?;
    writer.tag(TAG_GET_OVERSCAN, 16, 0, &[])?;
    writer.u32(0)?;
    let size = u32::try_from(writer.cursor).map_err(|_| MailboxError::BufferTooSmall)?;
    writer.set_u32(0, size)?;
    Ok(writer.cursor)
}

/// Encode a `SET_OVERSCAN` request with top, bottom, left and right values.
pub fn encode_overscan_request(buffer: &mut [u8], values: [u32; 4]) -> Result<usize, MailboxError> {
    let mut writer = Writer::new(buffer);
    writer.u32(0)?;
    writer.u32(0)?;
    writer.tag(TAG_SET_OVERSCAN, 16, 16, &values)?;
    writer.u32(0)?;
    let size = u32::try_from(writer.cursor).map_err(|_| MailboxError::BufferTooSmall)?;
    writer.set_u32(0, size)?;
    Ok(writer.cursor)
}

/// Recover the full display raster from the firmware's inner geometry and overscan state.
///
/// `GET_PHYSICAL_W_H` reports the displayed image *inside* a nonzero overscan border. If that
/// border was cleared before the framebuffer allocation, adding the original border back gives
/// the full raster to request so the firmware does not scale the image. If the border remains or
/// its state is unknown, the inner geometry is already the pixel-exact framebuffer size.
#[must_use]
pub fn recover_display_mode(
    inner: (u32, u32),
    before: Option<[u32; 4]>,
    after: Option<[u32; 4]>,
) -> (u32, u32) {
    let (width, height) = inner;
    let Some([top, bottom, left, right]) = before else {
        return (width, height);
    };
    if [top, bottom, left, right] == [0, 0, 0, 0] || after != Some([0; 4]) {
        return (width, height);
    }
    let full_width = width
        .checked_add(left)
        .and_then(|value| value.checked_add(right));
    let full_height = height
        .checked_add(top)
        .and_then(|value| value.checked_add(bottom));
    match (full_width, full_height) {
        (Some(full_width), Some(full_height)) if full_width != 0 && full_height != 0 => {
            (full_width, full_height)
        }
        _ => (width, height),
    }
}

/// Decode a single overscan tag response (top, bottom, left, right).
pub fn decode_overscan_response(
    buffer: &[u8],
    expected_tag: u32,
) -> Result<[u32; 4], MailboxError> {
    let size = usize::try_from(get_u32(buffer, 0)?).map_err(|_| MailboxError::MalformedResponse)?;
    if size < HEADER_BYTES + TAG_HEADER_BYTES + 16 + 4
        || size > buffer.len()
        || size > MAX_PROPERTY_BYTES
    {
        return Err(MailboxError::MalformedResponse);
    }
    if get_u32(buffer, 4)? != RESPONSE_SUCCESS {
        return Err(MailboxError::FirmwareError);
    }
    let mut cursor = HEADER_BYTES;
    let mut values = None;
    loop {
        let tag = get_u32(buffer, cursor)?;
        if tag == 0 {
            break;
        }
        let buffer_bytes = usize::try_from(get_u32(buffer, cursor + 4)?)
            .map_err(|_| MailboxError::MalformedResponse)?;
        let response = get_u32(buffer, cursor + 8)?;
        if response & RESPONSE_BIT == 0 {
            return Err(MailboxError::TagFailed(tag));
        }
        let value_bytes = usize::try_from(response & !RESPONSE_BIT)
            .map_err(|_| MailboxError::MalformedResponse)?;
        if value_bytes > buffer_bytes || value_bytes < 16 || tag != expected_tag {
            return Err(MailboxError::MalformedResponse);
        }
        let payload = cursor + TAG_HEADER_BYTES;
        let end = payload
            .checked_add(buffer_bytes)
            .ok_or(MailboxError::MalformedResponse)?;
        if end > size || values.is_some() {
            return Err(MailboxError::MalformedResponse);
        }
        let start = payload;
        values = Some([
            get_u32(buffer, start)?,
            get_u32(buffer, start + 4)?,
            get_u32(buffer, start + 8)?,
            get_u32(buffer, start + 12)?,
        ]);
        cursor = end;
    }
    if cursor + 4 > size {
        return Err(MailboxError::MalformedResponse);
    }
    values.ok_or(MailboxError::MalformedResponse)
}

struct Writer<'a> {
    buffer: &'a mut [u8],
    cursor: usize,
}

impl<'a> Writer<'a> {
    fn new(buffer: &'a mut [u8]) -> Self {
        Self { buffer, cursor: 0 }
    }

    fn u32(&mut self, value: u32) -> Result<(), MailboxError> {
        let end = self
            .cursor
            .checked_add(4)
            .ok_or(MailboxError::BufferTooSmall)?;
        let slot = self
            .buffer
            .get_mut(self.cursor..end)
            .ok_or(MailboxError::BufferTooSmall)?;
        slot.copy_from_slice(&value.to_le_bytes());
        self.cursor = end;
        Ok(())
    }

    fn set_u32(&mut self, offset: usize, value: u32) -> Result<(), MailboxError> {
        let end = offset.checked_add(4).ok_or(MailboxError::BufferTooSmall)?;
        let slot = self
            .buffer
            .get_mut(offset..end)
            .ok_or(MailboxError::BufferTooSmall)?;
        slot.copy_from_slice(&value.to_le_bytes());
        Ok(())
    }

    fn tag(
        &mut self,
        tag: u32,
        buffer_bytes: u32,
        request_bytes: u32,
        values: &[u32],
    ) -> Result<(), MailboxError> {
        self.u32(tag)?;
        self.u32(buffer_bytes)?;
        self.u32(request_bytes)?;
        for value in values {
            self.u32(*value)?;
        }
        let written = u32::try_from(values.len())
            .ok()
            .and_then(|count| count.checked_mul(4))
            .ok_or(MailboxError::BufferTooSmall)?;
        if written > buffer_bytes {
            return Err(MailboxError::InvalidRequest);
        }
        let mut padding = buffer_bytes - written;
        while padding > 0 {
            self.u32(0)?;
            padding = padding.saturating_sub(4);
        }
        Ok(())
    }
}

fn get_u32(bytes: &[u8], offset: usize) -> Result<u32, MailboxError> {
    let end = offset
        .checked_add(4)
        .ok_or(MailboxError::MalformedResponse)?;
    let slice = bytes
        .get(offset..end)
        .ok_or(MailboxError::MalformedResponse)?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[cfg(test)]
#[path = "mailbox_ut.rs"]
mod tests;
