// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Raspberry Pi 4 HDMI display-console early glue.
//!
//! The boot path follows FreeBSD `bcm2835_fb`: it first asks the VideoCore firmware for the
//! physical geometry the firmware has already configured for scanout (`GET_PHYSICAL_W_H`), then
//! requests a linear display buffer at that geometry with virtual size equal to physical size,
//! zero virtual offsets and ignored alpha over mailbox channel 8. If the geometry query is
//! unavailable it falls back to 1280x720. The buffer is mapped through the existing HHDM, and
//! every kernel log line is mirrored to it. The UART remains the primary/recovery console: a
//! missing mailbox, a malformed property response or an unmapped buffer logs one fallback line
//! and leaves serial output untouched.
//!
//! The message buffer and the display buffer are normal cacheable SDRAM. The CPU owns the buffer
//! before the mailbox write and the firmware owns the display buffer after it is handed over, so
//! the glue cleans the property buffer before the doorbell, invalidates it after the response, and
//! renders into a reserved software buffer and copies only completed, integer-scaled pixels
//! inside an inset console area. Synchronized updates survive arbitrary transport splits.
//! Changed scanout rows are cleaned before VideoCore reads them. This is a text
//! console; there is no GPU command stream, DRM or mode-set beyond the firmware property call.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::arch::HHDM_BASE;

// The crate source is shared with `crates/raven-fb`, where host tests exercise the full screen
// that the early console does not use yet.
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
use text::{DirtyRows, ScreenBuffer, TextConsole};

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

// SAFETY: the buffer is used only under the kernel log lock or during single-threaded boot; the
// HDMI console also rejects reentrant writes with an atomic guard.
unsafe impl Sync for BufferCell {}

static BUFFER: BufferCell = BufferCell(UnsafeCell::new(AlignedBuffer(
    [0; mailbox::MAX_PROPERTY_BYTES],
)));

struct Console {
    base: *mut u8,
    width: u32,
    pitch: u32,
    height: u32,
    format: PixelFormat,
    text: TextConsole,
    layout: ConsoleLayout,
    pending: Option<DirtyRows>,
}

// Reserved kernel BSS, never the small early heap or stack.
struct ShadowCell(UnsafeCell<[u8; present::BUFFER_BYTES]>);
// SAFETY: accessed only during single-threaded init or under WRITING, like STATE.
unsafe impl Sync for ShadowCell {}
static SHADOW: ShadowCell = ShadowCell(UnsafeCell::new([0; present::BUFFER_BYTES]));

struct StateCell(UnsafeCell<Option<Console>>);

// SAFETY: `write_text`/`init` are serialized by the atomic guard below; boot calls `init` once.
unsafe impl Sync for StateCell {}

static STATE: StateCell = StateCell(UnsafeCell::new(None));
static ACTIVE: AtomicBool = AtomicBool::new(false);
static WRITING: AtomicBool = AtomicBool::new(false);
static BATCHING: AtomicBool = AtomicBool::new(false);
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
/// The firmware's configured physical geometry selects the display mode, as in FreeBSD
/// `bcm2835_fb`; an unavailable geometry query falls back to the [`DisplayRequest::default`]
/// 1280x720 mode. A mailbox or buffer failure is logged once and leaves the UART-only path in
/// place.
pub fn init() {
    if ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let offset = KERNEL_OFFSET.load(Ordering::Acquire);
    if offset == 0 {
        crate::kprintln!("fb: no Pi 4 kernel offset; UART only");
        return;
    }
    let mut request = DisplayRequest::default();
    let mode_source = if let Some((width, height)) = query_geometry(offset) {
        request.width = width;
        request.height = height;
        "firmware"
    } else {
        "fallback"
    };
    let length = {
        // SAFETY: boot calls `init` once, before any other display-buffer user; the buffer is
        // owned here and reused for the display allocation request.
        let buffer = unsafe { &mut (*BUFFER.0.get()).0 };
        match mailbox::encode_request(buffer, &request) {
            Ok(length) => length,
            Err(error) => {
                crate::kprintln!("fb: encode failed: {error:?}");
                return;
            }
        }
    };
    if let Err(message) = send_mailbox(offset, length) {
        crate::kprintln!("{message}");
        return;
    }
    // SAFETY: the mailbox response is now invalidated and `init` owns the property buffer.
    let buffer = unsafe { &(*BUFFER.0.get()).0 };
    let Some(response) = buffer.get(..length) else {
        crate::kprintln!("fb: property length out of range");
        return;
    };
    let info = match mailbox::decode_response(response) {
        Ok(info) => info,
        Err(error) => {
            crate::kprintln!("fb: response rejected: {error:?}; UART only");
            return;
        }
    };
    let Some(format) = PixelFormat::from_depth(info.depth) else {
        crate::kprintln!("fb: depth {} unsupported; UART only", info.depth);
        return;
    };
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
    let shadow_length = (layout.width * layout.height * 4) as usize;
    // SAFETY: exclusive single-threaded init; layout bounds storage to BUFFER_BYTES.
    let shadow = unsafe { &mut *SHADOW.0.get() };
    let Some(pixels) = shadow.get_mut(..shadow_length) else {
        return;
    };
    let mut screen = ScreenBuffer {
        pixels,
        width: layout.width,
        height: layout.height,
        pitch: layout.width * 4,
        format,
    };
    let mut console = match TextConsole::new(&screen) {
        Ok(console) => console,
        Err(error) => {
            crate::kprintln!("fb: console geometry rejected: {error:?}");
            return;
        }
    };
    let dirty = match console.clear(&mut screen) {
        Ok(dirty) => dirty,
        Err(error) => {
            crate::kprintln!("fb: clear failed: {error:?}; UART only");
            return;
        }
    };
    // SAFETY: validated firmware allocation, exclusively owned during init.
    let pixels = unsafe { core::slice::from_raw_parts_mut(base, length) };
    let mut scanout = ScreenBuffer {
        pixels,
        width: info.width,
        height: info.height,
        pitch: info.pitch,
        format,
    };
    match present::present(&screen, &mut scanout, layout, dirty) {
        Ok(Some(rows)) => clean_rows(base, info.pitch, rows.first, rows.last),
        Ok(None) => {}
        Err(error) => {
            crate::kprintln!("fb: presentation rejected: {error:?}; UART only");
            return;
        }
    }
    // SAFETY: `init` is the only writer of this cell and runs before log mirroring starts.
    unsafe {
        STATE.0.get().write(Some(Console {
            base,
            width: info.width,
            pitch: info.pitch,
            height: info.height,
            format,
            text: console,
            layout,
            pending: None,
        }));
    }
    FRAMEBUFFER_WIDTH.store(info.width, Ordering::Release);
    FRAMEBUFFER_HEIGHT.store(info.height, Ordering::Release);
    FRAMEBUFFER_PITCH.store(info.pitch, Ordering::Release);
    FRAMEBUFFER_DEPTH.store(info.depth, Ordering::Release);
    ACTIVE.store(true, Ordering::Release);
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
        "fb: console {}x{} cells={}x{} scale={} origin={},{}",
        layout.width,
        layout.height,
        layout.columns(),
        layout.rows(),
        layout.scale,
        layout.x,
        layout.y
    );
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
                crate::kprintln!("fb: geometry encode failed: {error:?}; using fallback mode");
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
        crate::kprintln!("fb: geometry property length out of range; using fallback mode");
        return None;
    };
    match mailbox::decode_geometry_response(response) {
        Ok(mode) => Some(mode),
        Err(error) => {
            crate::kprintln!("fb: geometry query unavailable: {error:?}; using fallback mode");
            None
        }
    }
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

/// Begin one formatted boot diagnostic, under the kernel serial lock.
///
/// The boot formatter writes names and timestamps a character at a time. Its caller brackets
/// the complete diagnostic under the serial lock so those fragments require only one present.
pub fn begin_batch() {
    BATCHING.store(true, Ordering::Release);
}

/// Finish a diagnostic batch. Shell synchronized-output state is independent of this batching.
pub fn end_batch() {
    BATCHING.store(false, Ordering::Release);
    write_text(&[]);
}

/// Parse bytes into software storage, then present only a completed update.
pub fn write_text(bytes: &[u8]) {
    if !ACTIVE.load(Ordering::Acquire)
        || WRITING
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
    {
        return;
    }
    // SAFETY: `ACTIVE` and `WRITING` make this the only accessor; the state is written once by
    // `init` before `ACTIVE` becomes true.
    let state = unsafe { &mut *STATE.0.get() };
    let Some(console) = state.as_mut() else {
        WRITING.store(false, Ordering::Release);
        return;
    };
    if bytes.is_empty() && console.pending.is_none() {
        WRITING.store(false, Ordering::Release);
        return;
    }
    let Some(length) = u64::from(console.pitch)
        .checked_mul(u64::from(console.height))
        .and_then(|bytes| usize::try_from(bytes).ok())
    else {
        WRITING.store(false, Ordering::Release);
        return;
    };
    // SAFETY: WRITING gives exclusive access to both STATE and the software buffer.
    let shadow = unsafe { &mut *SHADOW.0.get() };
    let shadow_length = (console.layout.width * console.layout.height * 4) as usize;
    let Some(pixels) = shadow.get_mut(..shadow_length) else {
        WRITING.store(false, Ordering::Release);
        return;
    };
    let mut screen = ScreenBuffer {
        pixels,
        width: console.layout.width,
        height: console.layout.height,
        pitch: console.layout.width * 4,
        format: console.format,
    };
    if let Ok(dirty) = console.text.write(&mut screen, bytes) {
        let pending = console.pending.get_or_insert(dirty);
        pending.first = pending.first.min(dirty.first);
        pending.last = pending.last.max(dirty.last);
        if console.text.presentation_ready() && !BATCHING.load(Ordering::Acquire) {
            // SAFETY: validated in init, serialized by WRITING. No terminal operation ever
            // paints directly into scanout: only the finished, scaled pixels are copied here.
            let pixels = unsafe { core::slice::from_raw_parts_mut(console.base, length) };
            let mut scanout = ScreenBuffer {
                pixels,
                width: console.width,
                height: console.height,
                pitch: console.pitch,
                format: console.format,
            };
            match present::present(&screen, &mut scanout, console.layout, *pending) {
                Ok(Some(rows)) => {
                    clean_rows(console.base, console.pitch, rows.first, rows.last);
                    console.pending = None;
                }
                Ok(None) => console.pending = None,
                Err(_) => {} // Retain the dirty range for a later retry; never recurse into logs.
            }
        }
    }
    WRITING.store(false, Ordering::Release);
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
    barrier();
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
