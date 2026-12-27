// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Raspberry Pi 4 HDMI display-console early glue.
//!
//! The boot path asks VideoCore for HDMI timing separately from framebuffer geometry.
//! It reads the firmware's inner physical geometry and overscan border,
//! clears a nonzero border when the firmware permits it, and recovers the full raster before
//! requesting a linear display buffer with virtual size equal to physical size, zero virtual
//! offsets, ignored alpha and zero overscan over mailbox channel 8. Monitor EDID preferred timing
//! may be requested through SET_TIMING with readback before allocating scanout. Overriding a
//! different negotiated mode with the EDID preference would make the firmware scale the
//! framebuffer. The buffer is mapped through the existing HHDM, and every kernel log line is
//! mirrored to it. The UART remains the primary/recovery console: a missing mailbox, a malformed
//! property response or an unmapped buffer logs one fallback line and leaves serial output
//! untouched.
//!
//! The message buffer and the display buffer are normal cacheable SDRAM. The CPU owns the buffer
//! before the mailbox write and the firmware owns the display buffer after it is handed over, so
//! the glue cleans the property buffer before the doorbell, invalidates it after the response, and
//! keeps authoritative logical cells whose native Terminus bitmap pixels are rasterised 1:1
//! inside the 5% safe-area whole-cell grid. Synchronized updates survive arbitrary transport
//! splits. Changed cells are composed in a bounded scratch band and committed as complete scanline
//! runs cleaned before VideoCore reads them. This is a text console; there is no GPU command
//! stream or DRM. After the boot enclosure drains,
//! `fb_output` keeps parsing ordered while a sleeping worker snapshots bounded dirty cells and
//! paints outside the terminal/IRQ lock, as in FreeBSD VT.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::arch::HHDM_BASE;

// The crate source is shared with `crates/raven-fb`, where host tests exercise the full screen
// that the early console does not use yet.
#[path = "../../../../crates/raven-fb/src/cell.rs"]
#[allow(dead_code, clippy::arithmetic_side_effects, clippy::indexing_slicing)]
mod cell;
#[path = "../../../../crates/raven-fb/src/font.rs"]
#[allow(dead_code, clippy::arithmetic_side_effects, clippy::indexing_slicing)]
mod font;
#[path = "../../../../crates/raven-fb/src/mailbox.rs"]
#[allow(dead_code, clippy::arithmetic_side_effects, clippy::indexing_slicing)]
mod mailbox;
#[path = "../../../../crates/raven-fb/src/pixel.rs"]
#[allow(dead_code, clippy::arithmetic_side_effects, clippy::indexing_slicing)]
mod pixel;
#[path = "../../../../crates/raven-fb/src/present.rs"]
#[allow(dead_code, clippy::arithmetic_side_effects, clippy::indexing_slicing)]
mod present;
#[path = "../../../../crates/raven-fb/src/text.rs"]
#[allow(dead_code, clippy::arithmetic_side_effects, clippy::indexing_slicing)]
mod text;

use mailbox::DisplayRequest;
use pixel::PixelFormat;
use present::ConsoleLayout;
#[path = "fb_output.rs"]
mod output;
pub use output::{begin_batch, end_batch, start_deferred, write_text};

/// Pi 4 mailbox register window (peripheral base `0xFE00_0000` + `0xB880`).
const MAILBOX_PHYS: u64 = 0xFE00_B880;
/// Mailbox 0 read register.
const MAILBOX_READ: u64 = 0x00;
/// Mailbox status register (full/empty bits).
const MAILBOX_STATUS: u64 = 0x18;
/// Mailbox 1 write register.
const MAILBOX_WRITE: u64 = 0x20;
/// Status bit: the interface cannot accept a write.
const STATUS_FULL: u32 = 0x8000_0000;
/// Status bit: no response is pending.
const STATUS_EMPTY: u32 = 0x4000_0000;
/// Property-buffer channel.
const CHANNEL_PROPERTY: u32 = 8;
/// First address outside the HHDM RAM window mapped by the Pi 4 entry stub.
const HHDM_RAM_END: u64 = 0x8000_0000;
/// AArch64 cache-line size used for maintenance (Cortex-A72 is 64 bytes).
const CACHE_LINE: usize = 64;
/// Bounded mailbox polls; a stuck firmware interface falls back to UART.
const MAILBOX_POLLS: u32 = 2_000_000;

/// Firmware requires 16-byte alignment, but cache invalidation requires exclusive cache lines.
/// Padding this object to 64-byte boundaries prevents discarding adjacent dirty kernel state.
#[repr(align(64))]
struct AlignedBuffer([u8; mailbox::MAX_PROPERTY_BYTES]);

const _: () = assert!(core::mem::align_of::<AlignedBuffer>() >= CACHE_LINE);
const _: () = assert!(core::mem::size_of::<AlignedBuffer>().is_multiple_of(CACHE_LINE));

struct BufferCell(UnsafeCell<AlignedBuffer>);

// SAFETY: only single-threaded mailbox initialization accesses this buffer.
unsafe impl Sync for BufferCell {}

static BUFFER: BufferCell = BufferCell(UnsafeCell::new(AlignedBuffer(
    [0; mailbox::MAX_PROPERTY_BYTES],
)));

static ACTIVE: AtomicBool = AtomicBool::new(false);
static KERNEL_OFFSET: AtomicU64 = AtomicU64::new(0);
static FRAMEBUFFER_PHYS: AtomicU64 = AtomicU64::new(0);
static FRAMEBUFFER_LEN: AtomicU64 = AtomicU64::new(0);
static FRAMEBUFFER_WIDTH: AtomicU32 = AtomicU32::new(0);
static FRAMEBUFFER_HEIGHT: AtomicU32 = AtomicU32::new(0);
static FRAMEBUFFER_PITCH: AtomicU32 = AtomicU32::new(0);
static FRAMEBUFFER_DEPTH: AtomicU32 = AtomicU32::new(0);

/// Active HDMI framebuffer geometry reported by the firmware.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Bytes between two scanlines.
    pub pitch: u32,
    /// Bits per pixel.
    pub depth: u32,
}

/// Return the live framebuffer geometry, or `None` when the HDMI console is not active.
pub fn geometry() -> Option<Geometry> {
    let width = FRAMEBUFFER_WIDTH.load(Ordering::Acquire);
    let height = FRAMEBUFFER_HEIGHT.load(Ordering::Acquire);
    let pitch = FRAMEBUFFER_PITCH.load(Ordering::Acquire);
    let depth = FRAMEBUFFER_DEPTH.load(Ordering::Acquire);
    (width != 0 && height != 0 && pitch != 0 && depth != 0).then_some(Geometry {
        width,
        height,
        pitch,
        depth,
    })
}

/// Usable text columns for the native Terminus strike and 5% safe-area cell grid.
pub fn columns() -> Option<u32> {
    let mode = geometry()?;
    Some(ConsoleLayout::new(mode.width, mode.height)?.columns())
}

/// Physical display-buffer range handed over by the firmware, once `init` has succeeded.
///
/// The kernel's own page tables must map this range through the HHDM before the first logger
/// write after the TTBR switch: the firmware may allocate the buffer inside the GPU memory hole
/// that is outside the FDT /memory regions.
pub fn framebuffer_range() -> Option<(u64, u64)> {
    let base = FRAMEBUFFER_PHYS.load(Ordering::Acquire);
    let len = FRAMEBUFFER_LEN.load(Ordering::Acquire);
    (base != 0 && len != 0).then_some((base, len))
}

/// Record the kernel's virtual-to-physical offset.
///
/// Called by the Pi 4 boot path before `kmain`, because the mailbox needs the physical address of
/// the property buffer and of the returned display buffer.
pub fn set_kernel_offset(offset: u64) {
    KERNEL_OFFSET.store(offset, Ordering::Release);
}

/// Query the firmware display buffer and start mirroring kernel log output to it.
///
/// Prefer verified HDMI timing; retain the firmware geometry path when the
/// optional timing properties are unavailable. `hdmi=firmware` suppresses SET.
///
/// The requested response is validated against the requested physical/virtual geometry, depth,
/// pixel order and pitch before the buffer is mapped. Any mailbox, geometry or validation
/// failure is logged and leaves the UART-only path in place.
pub fn init(auto: bool) {
    if ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let offset = KERNEL_OFFSET.load(Ordering::Acquire);
    if offset == 0 {
        crate::kprintln!("fb: no Pi 4 kernel offset; UART only");
        return;
    }
    let monitor = query_edid(offset);
    let edid = monitor.as_ref().map(|m| m.geometry);
    let firmware = query_geometry(offset);
    let overscan_before = query_overscan(offset);
    let overscan_after = settle_overscan(offset, overscan_before);
    let firmware_full =
        firmware.map(|inner| mailbox::recover_display_mode(inner, overscan_before, overscan_after));
    let (fw_w, fw_h) = match firmware {
        Some((width, height)) => (width, height),
        None => (0, 0),
    };
    let (edid_w, edid_h) = match edid {
        Some((width, height)) => (width, height),
        None => (0, 0),
    };
    crate::kprintln!(
        "fb: modes firmware={}x{} edid={}x{}",
        fw_w,
        fw_h,
        edid_w,
        edid_h
    );
    // A timed-out request may still own the DMA buffer. Do not submit a
    // second timing request or a framebuffer allocation through it.
    let failed = core::cell::Cell::new(false);
    let mut exchange = |msg: &mut [u8]| {
        failed.set(failed.get() || !timing_property(offset, msg));
        !failed.get()
    };
    let clear = overscan_after == Some([0; 4]);
    let mut signal =
        mailbox::hdmi::select(&mut exchange, monitor.as_ref().filter(|_| auto && clear));
    if failed.get() {
        crate::kprintln!("fb: HDMI mailbox transport failed; UART only");
        return;
    }
    let default = DisplayRequest::default();
    let raster = signal
        .filter(|_| clear)
        .map(|s| s.geometry())
        .or(firmware_full);
    let (primary_width, primary_height, primary_source) = match raster {
        Some((width, height)) => (width, height, "firmware"),
        None => match edid {
            Some((width, height)) => (width, height, "edid"),
            None => (default.width, default.height, "fallback"),
        },
    };
    let mut selected =
        request_display(offset, primary_width, primary_height).map(|info| (info, primary_source));
    if let Some(active) = signal
        && active.changed()
        && (selected.is_none() || !active.verify(&mut exchange))
    {
        crate::kprintln!("fb: HDMI allocation or readback failed; restoring boot timing");
        signal = active.restore(&mut exchange);
        let Some(restored) = signal else {
            crate::kprintln!("fb: HDMI rollback unverified; UART only");
            return;
        };
        let (w, h) = restored.geometry();
        selected = request_display(offset, w, h).map(|info| (info, "firmware"));
    }
    if let Some(active) = signal {
        let (w, h) = active.geometry();
        let (clock, x, y, interlace) = active.timing();
        let rate = active.frame_millihz();
        crate::kprintln!(
            "fb: HDMI {}x{} clock_khz={} totals={}x{} frame_millihz={} interlaced={} switched={}",
            w,
            h,
            clock,
            x,
            y,
            rate,
            interlace,
            active.changed()
        );
    } else {
        crate::kprintln!("fb: HDMI timing unavailable; using firmware framebuffer geometry");
    }
    if signal.is_none()
        && selected.is_none()
        && let Some((width, height)) = edid
        && (width, height) != (primary_width, primary_height)
    {
        selected = request_display(offset, width, height).map(|info| (info, "edid"));
    }
    if signal.is_none()
        && selected.is_none()
        && (default.width, default.height) != (primary_width, primary_height)
        && edid != Some((default.width, default.height))
    {
        selected =
            request_display(offset, default.width, default.height).map(|info| (info, "fallback"));
    }
    let Some((info, mode_source)) = selected else {
        crate::kprintln!("fb: display request failed; UART only");
        return;
    };
    let Some(format) = PixelFormat::from_depth_order(info.depth, info.pixel_order) else {
        crate::kprintln!("fb: depth {} unsupported; UART only", info.depth);
        return;
    };
    if !format.is_32bpp_ordered() {
        crate::kprintln!("fb: depth {} unsupported; UART only", info.depth);
        return;
    }
    let Some(row_bytes) = info
        .width
        .checked_mul(u32::try_from(format.bytes_per_pixel()).unwrap_or(u32::MAX))
    else {
        crate::kprintln!("fb: display row size overflow; UART only");
        return;
    };
    if info.pitch < row_bytes {
        crate::kprintln!(
            "fb: pitch {} smaller than row bytes {}; UART only",
            info.pitch,
            row_bytes
        );
        return;
    }
    let physical = mailbox::vcbus_to_armc(info.address);
    let Some(required) = u64::from(info.pitch).checked_mul(u64::from(info.height)) else {
        crate::kprintln!("fb: display size overflow; UART only");
        return;
    };
    let end = u64::from(physical).saturating_add(required);
    if u64::from(physical) < 0x1000 || end > HHDM_RAM_END {
        crate::kprintln!("fb: display buffer outside the mapped RAM window");
        return;
    }
    let base = (HHDM_BASE.wrapping_add(u64::from(physical))) as *mut u8;
    let Some(length) = usize::try_from(required).ok() else {
        crate::kprintln!("fb: display buffer too large");
        return;
    };
    FRAMEBUFFER_PHYS.store(u64::from(physical), Ordering::Release);
    FRAMEBUFFER_LEN.store(u64::try_from(length).unwrap_or(u64::MAX), Ordering::Release);
    // SAFETY: the display buffer is inside the HHDM RAM window and the firmware has handed ownership
    // of the allocation to the ARM core.
    let pixels = unsafe { core::slice::from_raw_parts_mut(base, length) };
    pixels.fill(0);
    clean_rows(base, info.pitch, 0, info.height.saturating_sub(1));
    let Some(layout) = ConsoleLayout::new(info.width, info.height) else {
        crate::kprintln!("fb: no usable console area; UART only");
        return;
    };
    // SAFETY: the firmware allocation and mapped bounds were checked above. Init runs once
    // before ACTIVE is published and the output module owns scanout for the kernel lifetime.
    if let Err(error) = unsafe {
        output::init(
            base as usize,
            info.width,
            info.height,
            info.pitch,
            format,
            layout,
        )
    } {
        crate::kprintln!("fb: presentation rejected: {error:?}; UART only");
        return;
    }
    FRAMEBUFFER_WIDTH.store(info.width, Ordering::Release);
    FRAMEBUFFER_HEIGHT.store(info.height, Ordering::Release);
    FRAMEBUFFER_PITCH.store(info.pitch, Ordering::Release);
    FRAMEBUFFER_DEPTH.store(info.depth, Ordering::Release);
    ACTIVE.store(true, Ordering::Release);
    let order = if info.pixel_order == mailbox::PIXEL_ORDER_RGB {
        "RGB"
    } else {
        "BGR"
    };
    let pitch_exact = info.pitch == row_bytes;
    let preferred = edid == Some((info.width, info.height))
        && raster == edid
        && signal.is_none_or(|s| s.geometry() == (info.width, info.height) && !s.timing().3);
    let full_raster = overscan_after.is_none_or(|[top, bottom, left, right]| {
        top == 0 && bottom == 0 && left == 0 && right == 0
    });
    let native = info.width == info.virtual_width
        && info.height == info.virtual_height
        && info.offset_x == 0
        && info.offset_y == 0
        && info.pitch >= row_bytes
        && preferred
        && full_raster;
    crate::kprintln!(
        "fb: {}x{}x{} pitch={} base=0x{:x} bus=0x{:x} mode={}",
        info.width,
        info.height,
        info.depth,
        info.pitch,
        physical,
        info.address,
        mode_source
    );
    crate::kprintln!(
        "fb: display physical={}x{} virtual={}x{} offset={},{} row_bytes={} order={} native={}",
        info.width,
        info.height,
        info.virtual_width,
        info.virtual_height,
        info.offset_x,
        info.offset_y,
        row_bytes,
        order,
        native
    );
    match overscan_after {
        Some([top, bottom, left, right]) => crate::kprintln!(
            "fb: display source={} pitch_exact={} allocation={} fw={}x{} edid={}x{} overscan={},{},{},{}",
            mode_source,
            pitch_exact,
            info.size,
            fw_w,
            fw_h,
            edid_w,
            edid_h,
            top,
            bottom,
            left,
            right
        ),
        None => crate::kprintln!(
            "fb: display source={} pitch_exact={} allocation={} fw={}x{} edid={}x{} overscan=unknown",
            mode_source,
            pitch_exact,
            info.size,
            fw_w,
            fw_h,
            edid_w,
            edid_h
        ),
    }
    if let Some((expected_width, expected_height)) = edid
        && (info.width, info.height) != (expected_width, expected_height)
    {
        crate::kprintln!(
            "fb: framebuffer {}x{} differs from EDID {}x{}; check HDMI timing in BOOT/hdmi.txt",
            info.width,
            info.height,
            expected_width,
            expected_height
        );
    }
    crate::kprintln!(
        "fb: console {}x{} cells={}x{} font={}x{} scale={} origin={},{}",
        layout.width,
        layout.height,
        layout.columns(),
        layout.rows(),
        layout.font.width(),
        layout.font.height(),
        layout.scale,
        layout.x,
        layout.y
    );
}

/// Encode and perform one validated display request.
fn request_display(offset: u64, width: u32, height: u32) -> Option<mailbox::DisplayInfo> {
    let request = DisplayRequest {
        width,
        height,
        ..DisplayRequest::default()
    };
    let length = {
        // SAFETY: boot calls `init` once, before any other display-buffer user; the buffer is
        // owned here and reused for the display allocation request.
        let buffer = unsafe { &mut (*BUFFER.0.get()).0 };
        match mailbox::encode_request(buffer, &request) {
            Ok(length) => length,
            Err(error) => {
                crate::kprintln!("fb: encode failed: {error:?}");
                return None;
            }
        }
    };
    if let Err(message) = send_mailbox(offset, length) {
        crate::kprintln!("{message}");
        return None;
    }
    // SAFETY: the mailbox response is now invalidated and `init` owns the property buffer.
    let buffer = unsafe { &(*BUFFER.0.get()).0 };
    let Some(response) = buffer.get(..length) else {
        crate::kprintln!("fb: property length out of range");
        return None;
    };
    let info = match mailbox::decode_response(response) {
        Ok(info) => info,
        Err(error) => {
            crate::kprintln!("fb: display response rejected: {error:?}");
            return None;
        }
    };
    let Some(format) = PixelFormat::from_depth_order(info.depth, info.pixel_order) else {
        crate::kprintln!(
            "fb: display depth/order rejected: depth={} order={}",
            info.depth,
            info.pixel_order
        );
        return None;
    };
    let Some(row_bytes) = info
        .width
        .checked_mul(u32::try_from(format.bytes_per_pixel()).unwrap_or(u32::MAX))
    else {
        crate::kprintln!("fb: display row size overflow");
        return None;
    };
    if !format.is_32bpp_ordered()
        || info.width != request.width
        || info.height != request.height
        || info.virtual_width != request.width
        || info.virtual_height != request.height
        || info.offset_x != 0
        || info.offset_y != 0
        || info.depth != request.depth
        || (info.pixel_order != mailbox::PIXEL_ORDER_RGB
            && info.pixel_order != mailbox::PIXEL_ORDER_BGR)
        || info.pitch < row_bytes
    {
        crate::kprintln!(
            "fb: display mode rejected: requested {}x{}x{} order={} got physical={}x{} virtual={}x{} offset={},{} pitch={} depth={} order={}",
            request.width,
            request.height,
            request.depth,
            request.pixel_order,
            info.width,
            info.height,
            info.virtual_width,
            info.virtual_height,
            info.offset_x,
            info.offset_y,
            info.pitch,
            info.depth,
            info.pixel_order
        );
        return None;
    }
    Some(info)
}

/// Ask the firmware for the first EDID block and return its preferred detailed timing.
fn query_edid(offset: u64) -> Option<mailbox::Monitor> {
    let length = {
        // SAFETY: boot calls `init` once before any other display-buffer user.
        let buffer = unsafe { &mut (*BUFFER.0.get()).0 };
        match mailbox::encode_edid_request(buffer, 0) {
            Ok(length) => length,
            Err(error) => {
                crate::kprintln!("fb: EDID encode failed: {error:?}; continuing without EDID");
                return None;
            }
        }
    };
    if let Err(message) = send_mailbox(offset, length) {
        crate::kprintln!("fb: EDID query failed: {message}; continuing without EDID");
        return None;
    }
    // SAFETY: `send_mailbox` invalidated the property buffer after the firmware response.
    let buffer = unsafe { &(*BUFFER.0.get()).0 };
    let Some(response) = buffer.get(..length) else {
        crate::kprintln!("fb: EDID property length out of range; continuing without EDID");
        return None;
    };
    match mailbox::decode_monitor(response) {
        Ok(display) => {
            if let Some(name) = display.name() {
                crate::kprintln!("fb: EDID filter [EDID={}]", name);
            }
            if let Some(mode) = &display.progressive {
                let [w, hp, hf, hs, hb] = mode.horizontal;
                let [h, vp, vf, vs, vb] = mode.vertical;
                crate::kprintln!(
                    "fb: EDID DTD progressive preferred={} clock_hz={} refresh_millihz={} even_horizontal={}",
                    display.preferred,
                    mode.clock_hz,
                    mode.refresh_millihz(),
                    mode.even_horizontal()
                );
                crate::kprintln!(
                    "fb: EDID DTD horizontal={} {} {} {} {} vertical={} {} {} {} {}",
                    w,
                    hp,
                    hf,
                    hs,
                    hb,
                    h,
                    vp,
                    vf,
                    vs,
                    vb
                );
            }
            Some(display)
        }
        Err(error) => {
            crate::kprintln!(
                "fb: EDID preferred timing unavailable: {error:?}; continuing without EDID"
            );
            None
        }
    }
}

/// Query the firmware's actual overscan values.
fn query_overscan(offset: u64) -> Option<[u32; 4]> {
    let length = {
        // SAFETY: boot calls `init` once before any other display-buffer user.
        let buffer = unsafe { &mut (*BUFFER.0.get()).0 };
        match mailbox::encode_overscan_query(buffer) {
            Ok(length) => length,
            Err(error) => {
                crate::kprintln!("fb: overscan query encode failed: {error:?}");
                return None;
            }
        }
    };
    if let Err(message) = send_mailbox(offset, length) {
        crate::kprintln!("fb: overscan query failed: {message}");
        return None;
    }
    // SAFETY: `send_mailbox` invalidated the property buffer after the firmware response.
    let buffer = unsafe { &(*BUFFER.0.get()).0 };
    let Some(response) = buffer.get(..length) else {
        crate::kprintln!("fb: overscan response length out of range");
        return None;
    };
    match mailbox::decode_overscan_response(response, mailbox::TAG_GET_OVERSCAN) {
        Ok(values) => Some(values),
        Err(error) => {
            crate::kprintln!("fb: overscan query unavailable: {error:?}");
            None
        }
    }
}

/// Ask the firmware to clear the overscan border, returning the applied values.
fn set_overscan_zero(offset: u64) -> Option<[u32; 4]> {
    let length = {
        // SAFETY: boot calls `init` once before any other display-buffer user.
        let buffer = unsafe { &mut (*BUFFER.0.get()).0 };
        match mailbox::encode_overscan_request(buffer, [0; 4]) {
            Ok(length) => length,
            Err(error) => {
                crate::kprintln!("fb: overscan clear encode failed: {error:?}");
                return None;
            }
        }
    };
    if let Err(message) = send_mailbox(offset, length) {
        crate::kprintln!("fb: overscan clear failed: {message}");
        return None;
    }
    // SAFETY: `send_mailbox` invalidated the property buffer after the firmware response.
    let buffer = unsafe { &(*BUFFER.0.get()).0 };
    let Some(response) = buffer.get(..length) else {
        crate::kprintln!("fb: overscan clear response length out of range");
        return None;
    };
    match mailbox::decode_overscan_response(response, mailbox::TAG_SET_OVERSCAN) {
        Ok(values) => Some(values),
        Err(error) => {
            crate::kprintln!("fb: overscan clear rejected: {error:?}");
            None
        }
    }
}

/// Zero a nonzero firmware overscan border and verify the applied values.
///
/// Returns the last observed border. A fresh query confirms the set response where the firmware
/// supports `GET_OVERSCAN`; the response is used as a fallback when the query is unavailable.
fn settle_overscan(offset: u64, before: Option<[u32; 4]>) -> Option<[u32; 4]> {
    let Some(current) = before else {
        match set_overscan_zero(offset) {
            Some([0, 0, 0, 0]) => {
                crate::kprintln!("fb: overscan cleared with an unknown prior border");
                return Some([0; 4]);
            }
            Some([top, bottom, left, right]) => {
                crate::kprintln!(
                    "fb: overscan border remains {},{},{},{}",
                    top,
                    bottom,
                    left,
                    right
                );
                return Some([top, bottom, left, right]);
            }
            None => return None,
        }
    };
    if let [0, 0, 0, 0] = current {
        return Some(current);
    }
    let applied = set_overscan_zero(offset);
    let observed = query_overscan(offset).or(applied);
    match observed {
        Some([0, 0, 0, 0]) => {
            let [top, bottom, left, right] = current;
            crate::kprintln!(
                "fb: overscan {},{},{},{} -> 0,0,0,0",
                top,
                bottom,
                left,
                right
            );
            Some([0; 4])
        }
        Some([top, bottom, left, right]) => {
            let [old_top, old_bottom, old_left, old_right] = current;
            crate::kprintln!(
                "fb: overscan clear rejected: {},{},{},{} -> {},{},{},{}",
                old_top,
                old_bottom,
                old_left,
                old_right,
                top,
                bottom,
                left,
                right
            );
            Some([top, bottom, left, right])
        }
        None => {
            let [top, bottom, left, right] = current;
            crate::kprintln!(
                "fb: overscan {},{},{},{} not cleared; keeping border",
                top,
                bottom,
                left,
                right
            );
            Some(current)
        }
    }
}

/// Ask the firmware for its configured physical display geometry.
///
/// FreeBSD `bcm2835_mbox_fb_get_w_h` treats a failed query as a probe failure; here it is
/// non-fatal so the caller can fall back to 1280x720 and keep the UART console available.
fn query_geometry(offset: u64) -> Option<(u32, u32)> {
    let length = {
        // SAFETY: boot calls `init` once before any other display-buffer user.
        let buffer = unsafe { &mut (*BUFFER.0.get()).0 };
        match mailbox::encode_geometry_request(buffer) {
            Ok(length) => length,
            Err(error) => {
                crate::kprintln!("fb: geometry encode failed: {error:?}; using EDID or fallback");
                return None;
            }
        }
    };
    if let Err(message) = send_mailbox(offset, length) {
        crate::kprintln!("{message}");
        return None;
    }
    // SAFETY: `send_mailbox` invalidated the property buffer after the firmware response.
    let buffer = unsafe { &(*BUFFER.0.get()).0 };
    let Some(response) = buffer.get(..length) else {
        crate::kprintln!("fb: geometry property length out of range; using EDID or fallback");
        return None;
    };
    match mailbox::decode_geometry_response(response) {
        Ok(mode) => Some(mode),
        Err(error) => {
            crate::kprintln!("fb: geometry query unavailable: {error:?}; using EDID or fallback");
            None
        }
    }
}

fn timing_property(offset: u64, msg: &mut [u8]) -> bool {
    // SAFETY: single-threaded boot owns BUFFER until send_mailbox takes over.
    let Some(dst) = (unsafe { &mut (*BUFFER.0.get()).0 }).get_mut(..msg.len()) else {
        return false;
    };
    dst.copy_from_slice(msg);
    if send_mailbox(offset, msg.len()).is_err() {
        return false;
    }
    // SAFETY: send_mailbox invalidated the same bounded range on success.
    let buffer = unsafe { &(*BUFFER.0.get()).0 };
    if let Some(src) = buffer.get(..msg.len()) {
        msg.copy_from_slice(src);
        return true;
    }
    false
}

/// Hand the encoded property buffer at `length` bytes to mailbox channel 8.
fn send_mailbox(offset: u64, length: usize) -> Result<(), &'static str> {
    // SAFETY: the property buffer is owned by the single-threaded boot init path.
    let buffer = unsafe { &mut (*BUFFER.0.get()).0 };
    let Some(buffer_phys) = (buffer.as_ptr() as u64).checked_sub(offset) else {
        return Err("fb: property buffer has no physical address");
    };
    let Ok(buffer_phys) = u32::try_from(buffer_phys) else {
        return Err("fb: property buffer outside SDRAM");
    };
    if buffer_phys == 0 {
        return Err("fb: property buffer has no physical address");
    }
    // The firmware reads the property buffer through the VideoCore legacy master view, so the
    // address written on channel 8 is the bus alias, not the ARM physical address.
    let Some(buffer_bus) = mailbox::armc_to_vcbus(buffer_phys) else {
        return Err("fb: property buffer outside SDRAM");
    };
    clean_dcache(buffer.as_ptr() as usize, length);
    if !mailbox_call(buffer_bus) {
        return Err("fb: mailbox timeout; UART only");
    }
    invalidate_dcache(buffer.as_ptr() as usize, length);
    Ok(())
}

fn clean_region_lines(base: usize, pitch: u32, bpp: usize, region: present::DirtyRect) {
    let Some(x) = (region.x as usize).checked_mul(bpp) else {
        return;
    };
    let Some(length) = (region.width as usize).checked_mul(bpp) else {
        return;
    };
    for row in region.y..region.y.saturating_add(region.height) {
        let Some(address) = (row as usize)
            .checked_mul(pitch as usize)
            .and_then(|offset| offset.checked_add(x))
            .and_then(|offset| base.checked_add(offset))
        else {
            return;
        };
        clean_lines(address, length);
    }
}

fn clean_rows(base: *mut u8, pitch: u32, first: u32, last: u32) {
    let Ok(pitch) = usize::try_from(pitch) else {
        return;
    };
    let Some(start) = usize::try_from(first)
        .ok()
        .and_then(|row| row.checked_mul(pitch))
    else {
        return;
    };
    let Some(rows) = last
        .checked_sub(first)
        .and_then(|count| count.checked_add(1))
    else {
        return;
    };
    let Some(length) = usize::try_from(rows)
        .ok()
        .and_then(|count| count.checked_mul(pitch))
    else {
        return;
    };
    let address = (base as usize).wrapping_add(start);
    clean_dcache(address, length);
}

fn mailbox_call(address: u32) -> bool {
    let base = HHDM_BASE.wrapping_add(MAILBOX_PHYS);
    let mut space = false;
    for _ in 0..MAILBOX_POLLS {
        // SAFETY: the mailbox frame is mapped through the HHDM device window by the entry stub.
        if unsafe { read32(base.wrapping_add(MAILBOX_STATUS)) } & STATUS_FULL == 0 {
            space = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !space {
        return false;
    }
    barrier();
    // SAFETY: the status register reported room and the buffer is clean and 16-byte aligned.
    unsafe {
        write32(
            base.wrapping_add(MAILBOX_WRITE),
            (address & !0xf) | CHANNEL_PROPERTY,
        );
    }
    for _ in 0..MAILBOX_POLLS {
        // SAFETY: the mailbox frame is mapped; reading STATUS/READ is a register access.
        if unsafe { read32(base.wrapping_add(MAILBOX_STATUS)) } & STATUS_EMPTY == 0 {
            // SAFETY: the status register reported a pending response; READ is the mailbox 0 data
            // register and pops one channel message.
            let response = unsafe { read32(base.wrapping_add(MAILBOX_READ)) };
            if response & 0xf == CHANNEL_PROPERTY {
                barrier();
                return (response & !0xf) == (address & !0xf);
            }
        }
        core::hint::spin_loop();
    }
    false
}

/// Clean the data cache for `length` bytes at `address` to the point of coherency.
fn clean_dcache(address: usize, length: usize) {
    clean_lines(address, length);
    barrier();
}

fn clean_lines(address: usize, length: usize) {
    if length == 0 {
        return;
    }
    let start = address & !(CACHE_LINE - 1);
    let end = address
        .saturating_add(length)
        .saturating_add(CACHE_LINE - 1)
        & !(CACHE_LINE - 1);
    let mut current = start;
    while current < end {
        // SAFETY: `dc cvac` cleans the line containing a mapped normal-memory address; the range
        // is inside the kernel image or the validated HHDM display buffer.
        unsafe {
            core::arch::asm!("dc cvac, {address}", address = in(reg) current, options(nostack));
        }
        current = current.saturating_add(CACHE_LINE);
    }
}

/// Invalidate the data cache for `length` bytes at `address` after firmware DMA.
fn invalidate_dcache(address: usize, length: usize) {
    let start = address & !(CACHE_LINE - 1);
    let end = address
        .saturating_add(length)
        .saturating_add(CACHE_LINE - 1)
        & !(CACHE_LINE - 1);
    let mut current = start;
    while current < end {
        // SAFETY: `dc ivac` invalidates the line containing a mapped normal-memory address; the
        // property buffer is not dirty here and the firmware has finished writing it.
        unsafe {
            core::arch::asm!("dc ivac, {address}", address = in(reg) current, options(nostack));
        }
        current = current.saturating_add(CACHE_LINE);
    }
    barrier();
}

fn barrier() {
    // SAFETY: a full system barrier orders the cache maintenance against the mailbox doorbell.
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
    }
}

unsafe fn read32(address: u64) -> u32 {
    // SAFETY: the caller passes a mapped mailbox register address.
    unsafe { (address as *const u32).read_volatile() }
}

unsafe fn write32(address: u64, value: u32) {
    // SAFETY: the caller passes a mapped mailbox register address.
    unsafe { (address as *mut u32).write_volatile(value) }
}
