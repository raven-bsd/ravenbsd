// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Raspberry Pi 4 HDMI display-console early glue.
//!
//! The boot path asks VideoCore for HDMI timing separately from framebuffer geometry.
//! It reads the firmware's inner physical geometry and overscan border,
//! clears a nonzero border when the firmware permits it, and recovers the full raster before
//! requesting a linear display buffer with virtual size equal to physical size, zero virtual
//! offsets, ignored alpha and zero overscan over mailbox channel 8. Monitor EDID preferred timing
//! may be requested through SET_TIMING before allocating scanout. The buffer
//! is mapped through the existing HHDM, and every kernel log line is
//! mirrored to it. The UART remains the primary/recovery console: a missing mailbox, a malformed
//! property response or an unmapped buffer logs one fallback line and leaves serial output
//! untouched.
//!
//! The message buffer and the display buffer are normal cacheable SDRAM. The CPU owns the buffer
//! before the mailbox write and the firmware owns the display buffer after it is handed over, so
//! the glue cleans the property buffer before the doorbell, invalidates it after the response, and
//! keeps authoritative logical cells whose native Terminus bitmap pixels are rasterised 1:1
//! inside the centered whole-cell grid. Synchronized updates survive arbitrary transport
//! splits. Changed cells are composed in a bounded scratch band and committed as complete scanline
//! runs cleaned before VideoCore reads them. This is a text console; there is no GPU command
//! stream or DRM. After the boot enclosure drains,
//! `fb_output` keeps parsing ordered while a sleeping worker snapshots bounded dirty cells and
//! paints outside the terminal/IRQ lock, as in FreeBSD VT.

use crate::sync::IrqSpinLock;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::arch::HHDM_BASE;

// The crate source is shared with `crates/raven-fb`, where host tests exercise the full screen
// that the early console does not use yet.
#[path = "../../../../crates/raven-fb/src/cell.rs"]
#[allow(dead_code, clippy::arithmetic_side_effects, clippy::indexing_slicing)]
mod cell;
#[path = "../../../../crates/raven-fb/src/display.rs"]
#[allow(dead_code, clippy::arithmetic_side_effects, clippy::indexing_slicing)]
mod display;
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
use present::{ConsoleLayout, FontPreference};
#[path = "fb_output.rs"]
mod output;
pub use output::{begin_batch, end_batch, write_text};

/// Pi 4 mailbox register window (peripheral base `0xFE00_0000` + `0xB880`).
const MAILBOX_PHYS: u64 = 0xFE00_B880;
/// Mailbox 1 write register.
const MAILBOX_WRITE: u64 = 0x20;
/// Status bit: the interface cannot accept a write.
const STATUS_FULL: u32 = 0x8000_0000;
/// Property-buffer channel.
const CHANNEL_PROPERTY: u32 = 8;
/// First address outside the HHDM RAM window mapped by the Pi 4 entry stub.
const HHDM_RAM_END: u64 = 0x8000_0000;
/// AArch64 cache-line size used for maintenance (Cortex-A72 is 64 bytes).
const CACHE_LINE: usize = 64;
/// Bounded mailbox polls; a stuck firmware interface falls back to UART.
const MAILBOX_POLLS: usize = 2_000_000;

/// Firmware requires 16-byte alignment, but cache invalidation requires exclusive cache lines.
/// Padding this object to 64-byte boundaries prevents discarding adjacent dirty kernel state.
#[repr(align(64))]
struct AlignedBuffer([u8; mailbox::MAX_PROPERTY_BYTES]);

const _: () = assert!(core::mem::align_of::<AlignedBuffer>() >= CACHE_LINE);
const _: () = assert!(core::mem::size_of::<AlignedBuffer>().is_multiple_of(CACHE_LINE));

struct BufferCell(UnsafeCell<AlignedBuffer>);

// SAFETY: one boot producer hands off to one monitor thread. A timeout
// permanently retires the buffer before any further CPU access.
unsafe impl Sync for BufferCell {}

static BUFFER: BufferCell = BufferCell(UnsafeCell::new(AlignedBuffer(
    [0; mailbox::MAX_PROPERTY_BYTES],
)));

static BOOT_MONITOR: IrqSpinLock<Option<display::Monitor>> = IrqSpinLock::new(None);
static MAILBOX_FAILED: AtomicBool = AtomicBool::new(false);
static MAILBOX_BASE: AtomicU64 = AtomicU64::new(HHDM_BASE.wrapping_add(MAILBOX_PHYS));
static WATCHING: AtomicBool = AtomicBool::new(false);
static KERNEL_OFFSET: AtomicU64 = AtomicU64::new(0);
static FRAMEBUFFER_PHYS: AtomicU64 = AtomicU64::new(0);
static FRAMEBUFFER_LEN: AtomicU64 = AtomicU64::new(0);
static GEOMETRY: IrqSpinLock<Option<Geometry>> = IrqSpinLock::new(None);
static FONT: IrqSpinLock<FontPreference> = IrqSpinLock::new(FontPreference::Automatic);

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
    /// Actual selected grid in BSD winsize order, including usable pixels.
    pub winsize: raven_abi::fb::ConsoleSize,
}

/// Return the live framebuffer geometry, or `None` when the HDMI console is not active.
pub fn geometry() -> Option<Geometry> {
    *GEOMETRY.lock()
}

/// Usable text columns for the native Terminus strike and framebuffer width.
pub fn columns() -> Option<u32> {
    let [_, columns, ..] = geometry()?.winsize;
    Some(u32::from(columns))
}

/// Reserved VideoCore aperture, or just the initial buffer when the firmware
/// cannot supply an exclusive aperture.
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

/// Probe once before paging. Map the reserved VideoCore hole so a later
/// allocation may move within it without dereferencing an unmapped address.
pub fn init(memory: &[raven_bootinfo::MemoryRegion], font: Option<&str>) {
    if let Some(value) = font {
        if let Some(pref) = FontPreference::parse(value) {
            *FONT.lock() = pref;
        } else {
            crate::kprintln!("fb: invalid console_font; using automatic selection");
        }
    }
    let offset = KERNEL_OFFSET.load(Ordering::Acquire);
    if offset == 0 {
        crate::kprintln!("fb: no Pi 4 kernel offset; UART only");
        return;
    }
    if let Some((base, len)) = mailbox::hdmi::video_memory(&mut hdmi_exchange(offset))
        && !memory
            .iter()
            .any(|r| r.base < base.saturating_add(len) && r.base.saturating_add(r.len) > base)
    {
        FRAMEBUFFER_PHYS.store(base, Ordering::Release);
        FRAMEBUFFER_LEN.store(len, Ordering::Release);
    }
    let monitor = query_edid(offset);
    configure(offset, monitor, false);
    if geometry().is_some() {
        *BOOT_MONITOR.lock() = monitor;
    }
}

/// The boot producer hands the mailbox over to one sleeping probe thread.
pub fn start_deferred() -> Result<(), raven_abi::errno::Errno> {
    output::start_deferred()?;
    if MAILBOX_FAILED.load(Ordering::Acquire) || WATCHING.swap(true, Ordering::AcqRel) {
        return Ok(());
    }
    // The early peripheral HHDM does not survive the TTBR switch.
    if let Ok(base) = crate::memory::mmio::map_mmio(MAILBOX_PHYS, 0x40) {
        MAILBOX_BASE.store(base as u64, Ordering::Release);
        if crate::sched::spawn_kernel("fb-monitor", watch_display).is_err() {
            crate::kprintln!("fb: display monitoring unavailable");
        }
    }
    Ok(())
}

fn watch_display() {
    let offset = KERNEL_OFFSET.load(Ordering::Acquire);
    let mut changes = display::Changes::new(*BOOT_MONITOR.lock());
    loop {
        let _ = crate::sched::sleep::sleep_ns(1_000_000_000);
        let monitor = query_edid(offset);
        if MAILBOX_FAILED.load(Ordering::Acquire) {
            return;
        }
        if !changes.observe(monitor) {
            continue;
        }
        while !output::detach() {
            let _ = crate::sched::sleep::sleep_ns(40_000_000);
        }
        *GEOMETRY.lock() = None;
        if monitor.is_some() {
            configure(offset, monitor, true);
            // A stable unsupported sink must not trigger repeated mode sets.
            if geometry().is_some() && output::start_deferred().is_err() {
                crate::kprintln!("fb: using synchronous output after display change");
            }
        }
    }
}

fn hdmi_exchange(offset: u64) -> impl FnMut(&mut [u8]) -> bool {
    mailbox::hdmi::traced(
        move |msg| timing_property(offset, msg),
        |line| {
            crate::kprintln!("fb: HDMI {line}");
        },
    )
}

fn configure(offset: u64, monitor: Option<display::Monitor>, runtime: bool) {
    let edid = monitor
        .as_ref()
        .map(|m| m.geometry)
        .filter(|g| *g != (0, 0));
    if let Some(m) = &monitor {
        log_monitor(m);
    }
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
    let mut exchange = hdmi_exchange(offset);
    let clear = overscan_after == Some([0; 4]);
    if !clear {
        crate::kprintln!("fb: HDMI mode switch disabled: zero overscan unconfirmed");
    }
    let mut signal = mailbox::hdmi::select(&mut exchange, monitor.as_ref().filter(|_| clear));
    if MAILBOX_FAILED.load(Ordering::Acquire) {
        crate::kprintln!("fb: HDMI mailbox transport failed; UART only");
        return;
    }
    let raster = signal
        .filter(|_| clear)
        .map(|s| s.geometry())
        .or(firmware_full);
    let Some((primary_width, primary_height)) = raster else {
        crate::kprintln!("fb: no usable display geometry; UART only");
        return;
    };
    let primary_source = if signal.is_some_and(|s| s.changed()) {
        "edid"
    } else {
        "firmware"
    };
    let mut selected =
        request_display(offset, primary_width, primary_height).map(|info| (info, primary_source));
    if let Some(active) = signal.filter(|s| s.changed()) {
        signal = selected
            .as_ref()
            .and_then(|_| active.after_allocation(&mut exchange));
        if MAILBOX_FAILED.load(Ordering::Acquire) {
            crate::kprintln!("fb: HDMI post-allocation transport failed; UART only");
            return;
        }
        if signal.is_none() && !active.verified() {
            crate::kprintln!("fb: HDMI provisional mode failed; retrying firmware framebuffer");
            selected = firmware_full
                .and_then(|(w, h)| request_display(offset, w, h).map(|info| (info, "firmware")));
        } else if signal.is_none() {
            crate::kprintln!("fb: HDMI allocation or readback failed; restoring boot timing");
            signal = active.restore(&mut exchange);
            let Some(restored) = signal else {
                crate::kprintln!("fb: HDMI rollback unverified; UART only");
                return;
            };
            let (w, h) = restored.geometry();
            selected = request_display(offset, w, h).map(|info| (info, "firmware"));
        }
    }
    if let Some(active) = signal.filter(|s| s.verified()) {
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
    } else if signal.is_some() {
        crate::kprintln!("fb: HDMI timing requested; signal readback unavailable");
    } else {
        crate::kprintln!("fb: HDMI timing unavailable; using firmware framebuffer geometry");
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
    if !framebuffer_range().is_some_and(|(start, len)| {
        u64::from(physical) >= start && end <= start.saturating_add(len)
    }) {
        if runtime {
            crate::kprintln!("fb: new scanout outside mapped VideoCore region; UART only");
            return;
        }
        FRAMEBUFFER_PHYS.store(u64::from(physical), Ordering::Release);
        FRAMEBUFFER_LEN.store(required, Ordering::Release);
    }
    // SAFETY: the display buffer is inside the HHDM RAM window and the firmware has handed ownership
    // of the allocation to the ARM core.
    let pixels = unsafe { core::slice::from_raw_parts_mut(base, length) };
    pixels.fill(0);
    clean_rows(base, info.pitch, 0, info.height.saturating_sub(1));
    let mm = monitor.as_ref().and_then(display::Monitor::physical_mm);
    let preference = *FONT.lock();
    let Some(layout) = ConsoleLayout::select(info.width, info.height, mm, preference) else {
        crate::kprintln!("fb: no usable console area; UART only");
        return;
    };
    // SAFETY: bounds checked above. Boot or successful detach guarantees
    // no previous console or painter owns the scanout or static cells.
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
    *GEOMETRY.lock() = Some(Geometry {
        width: info.width,
        height: info.height,
        pitch: info.pitch,
        depth: info.depth,
        winsize: layout.winsize(),
    });
    let order = if info.pixel_order == mailbox::PIXEL_ORDER_RGB {
        "RGB"
    } else {
        "BGR"
    };
    let pitch_exact = info.pitch == row_bytes;
    let preferred = monitor.is_some_and(|m| m.preferred && m.progressive.is_some())
        && edid == Some((info.width, info.height))
        && raster == edid
        && signal.is_some_and(|s| {
            s.verified() && s.geometry() == (info.width, info.height) && !s.timing().3
        });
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
            "fb: framebuffer {}x{} differs from EDID {}x{}",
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
    if MAILBOX_FAILED.load(Ordering::Acquire) {
        return None;
    }
    let request = DisplayRequest {
        width,
        height,
        ..DisplayRequest::default()
    };
    let length = {
        // SAFETY: exclusive mailbox owner, either boot or the monitor worker.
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

/// Poll silently: a missing display is normal. Copy each block before reuse.
fn query_edid(offset: u64) -> Option<mailbox::Monitor> {
    let read = |index| -> Option<[u8; 128]> {
        let mut msg = [0; mailbox::MAX_PROPERTY_BYTES];
        let len = mailbox::encode_edid_request(&mut msg, index).ok()?;
        let data = msg.get_mut(..len)?;
        if !timing_property(offset, data) {
            return None;
        }
        mailbox::decode_block(data, index).ok()?.try_into().ok()
    };
    let mut display = display::Monitor::parse(&read(0)?)?;
    if display.extensions() != 0
        && let Some(ext) = read(1)
    {
        display.add_cta(&ext);
    }
    Some(display)
}

fn log_monitor(display: &display::Monitor) {
    if let Some(name) = display.name() {
        crate::kprintln!("fb: EDID monitor {}", name);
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
}

/// Query the firmware's actual overscan values.
fn query_overscan(offset: u64) -> Option<[u32; 4]> {
    if MAILBOX_FAILED.load(Ordering::Acquire) {
        return None;
    }
    let length = {
        // SAFETY: boot or the monitor worker exclusively owns the mailbox.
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
    if MAILBOX_FAILED.load(Ordering::Acquire) {
        return None;
    }
    let length = {
        // SAFETY: boot or the monitor worker exclusively owns the mailbox.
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
/// non-fatal so the caller can keep the UART console available.
fn query_geometry(offset: u64) -> Option<(u32, u32)> {
    if MAILBOX_FAILED.load(Ordering::Acquire) {
        return None;
    }
    let length = {
        // SAFETY: boot or the monitor worker exclusively owns the mailbox.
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
    if MAILBOX_FAILED.load(Ordering::Acquire) {
        return false;
    }
    // SAFETY: boot or the monitor worker exclusively owns the mailbox.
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
    // SAFETY: boot or the monitor worker exclusively owns the mailbox.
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
        MAILBOX_FAILED.store(true, Ordering::Release);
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
    let base = MAILBOX_BASE.load(Ordering::Acquire);
    let mut space = false;
    for _ in 0..MAILBOX_POLLS {
        // SAFETY: mapped by the entry stub or the runtime MMIO mapping.
        if unsafe { read32(base.wrapping_add(raven_pi4::mailbox::WRITE_STATUS as u64)) }
            & STATUS_FULL
            == 0
        {
            space = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !space {
        return false;
    }
    barrier();
    let word = (address & !0xf) | CHANNEL_PROPERTY;
    // SAFETY: the status register reported room and the buffer is clean and 16-byte aligned.
    unsafe {
        write32(base.wrapping_add(MAILBOX_WRITE), word);
    }
    let read = |reg: usize| {
        // SAFETY: receive reads only STATUS, PEEK and READ in the mapped window.
        Some(unsafe { read32(base.wrapping_add(reg as u64)) })
    };
    let received = if WATCHING.load(Ordering::Acquire) {
        // Only fb-monitor issues requests after handover. EDID can take
        // tens of milliseconds. Leave the CPU available to IRQ workers
        // while the firmware owns the buffer. No framebuffer lock is held.
        // One immediate check plus at most 500 one-millisecond sleeps.
        raven_pi4::mailbox::receive_with_wait(word, 501, read, || {
            let _ = crate::sched::sleep::sleep_ns(1_000_000);
        })
    } else {
        // Early boot has no scheduler.
        raven_pi4::mailbox::receive(word, MAILBOX_POLLS, read)
    };
    barrier();
    received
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
