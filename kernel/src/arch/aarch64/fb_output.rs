// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Ordered terminal updates and deferred physical painting.
//!
//! Donor: FreeBSD sys/dev/vt/vt_core.c, vtterm_post_input, vt_flush, vt_timer (BSD-2-Clause).
//! Like VT's snapshot-before-bitblt path, copy a stable dirty image while holding the terminal
//! lock, then drop it before painting. Raven's parser owns pixels rather than VT cells, so its
//! snapshot is logical pixels. Both worker images are runtime allocations, not loaded BSS.
//! The 25-Hz active cadence and sleeping idle worker follow VT's flush timer lifecycle.

use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};
use raven_abi::errno::Errno;

use super::pixel::PixelFormat;
use super::present::{self, ConsoleLayout, DirtyRect};
use super::text::{RowDamage, ScreenBuffer, TextConsole, TextError};
use crate::sched::{self, wait::WaitQueue};
use crate::sync::IrqSpinLock;

const FRAME_NS: u64 = 40_000_000;

struct Console {
    base: usize,
    width: u32,
    height: u32,
    pitch: u32,
    scanout_len: usize,
    shadow_pitch: u32,
    shadow_len: usize,
    format: PixelFormat,
    layout: ConsoleLayout,
    text: TextConsole,
    pending: Option<RowDamage>,
    painting: bool,
    stats: Stats,
}

/// Stored counters only: no console output or periodic diagnostic wakeups.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    /// Nonempty terminal writes.
    pub writes: u64,
    /// Input bytes parsed.
    pub bytes: u64,
    /// Input bytes covered by the most recently completed physical update.
    pub completed_bytes: u64,
    /// Physical presentations that changed scanout.
    pub presents: u64,
    /// Time spent parsing into the software screen.
    pub parse_ns: u64,
    /// Time spent copying stable logical snapshots.
    pub snapshot_ns: u64,
    /// Time spent painting and cleaning scanout.
    pub paint_ns: u64,
}

struct Shadow(UnsafeCell<[u8; present::BUFFER_BYTES]>);
// SAFETY: STATE's lock serializes every access, including the worker's snapshot.
unsafe impl Sync for Shadow {}
static SHADOW: Shadow = Shadow(UnsafeCell::new([0; present::BUFFER_BYTES]));
static STATE: IrqSpinLock<Option<Console>> = IrqSpinLock::new(None);
static BATCHING: AtomicBool = AtomicBool::new(false);
static DEFERRED: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);
static READY: AtomicBool = AtomicBool::new(false);
static WAIT: WaitQueue = WaitQueue::new();
struct Images {
    snapshot: Vec<u8>,
    previous: Vec<u8>,
}
static IMAGES: IrqSpinLock<Option<Images>> = IrqSpinLock::new(None);

/// Initialize the single firmware console during single-threaded boot.
///
/// `base` must name a mapped, exclusively owned framebuffer of at least `pitch * height`
/// bytes, retained for the lifetime of the kernel.
///
/// # Safety
/// The caller must guarantee the allocation and lifetime above and initialize only once.
pub unsafe fn init(
    base: usize,
    width: u32,
    height: u32,
    pitch: u32,
    format: PixelFormat,
    layout: ConsoleLayout,
) -> Result<(), TextError> {
    let mut state = STATE.lock();
    let shadow_pitch = layout
        .width
        .checked_mul(4)
        .ok_or(TextError::ScreenTooSmall)?;
    let length = (shadow_pitch as usize)
        .checked_mul(layout.height as usize)
        .ok_or(TextError::ScreenTooSmall)?;
    let scanout_len = (pitch as usize)
        .checked_mul(height as usize)
        .ok_or(TextError::ScreenTooSmall)?;
    // SAFETY: STATE serializes access; no console has been published yet.
    let shadow = unsafe { &mut *SHADOW.0.get() };
    let pixels = shadow.get_mut(..length).ok_or(TextError::ScreenTooSmall)?;
    let mut screen = ScreenBuffer {
        pixels,
        width: layout.width,
        height: layout.height,
        pitch: shadow_pitch,
        format,
    };
    let mut text = TextConsole::with_font(&screen, layout.font)?;
    let dirty = text.clear(&mut screen)?;
    // SAFETY: caller supplies the validated firmware allocation, exclusively owned here.
    let pixels = unsafe { core::slice::from_raw_parts_mut(base as *mut u8, scanout_len) };
    let mut target = ScreenBuffer {
        pixels,
        width,
        height,
        pitch,
        format,
    };
    if let Some(rows) = present::present(&screen, &mut target, layout, dirty)? {
        super::clean_region(
            base,
            pitch,
            format.bytes_per_pixel(),
            DirtyRect {
                x: 0,
                y: rows.first,
                width,
                height: rows.last.saturating_sub(rows.first).saturating_add(1),
            },
        );
    }
    *state = Some(Console {
        base,
        width,
        height,
        pitch,
        scanout_len,
        shadow_pitch,
        shadow_len: length,
        format,
        layout,
        text,
        pending: None,
        painting: false,
        stats: Stats::default(),
    });
    Ok(())
}

/// Bracket a formatted diagnostic or boot batch; independent of CSI synchronized updates.
pub fn begin_batch() {
    BATCHING.store(true, Ordering::Release);
}

/// Schedule a completed batch, or flush directly before deferred painting starts.
pub fn end_batch() {
    BATCHING.store(false, Ordering::Release);
    write_text(&[]);
}

/// Parse immediately in caller order. After handoff, this never touches physical scanout.
pub fn write_text(bytes: &[u8]) {
    let mut state = STATE.lock();
    let Some(console) = state.as_mut() else {
        return;
    };
    if bytes.is_empty() && console.pending.is_none() {
        return;
    }
    // SAFETY: STATE serializes parsing and snapshots of the software image.
    let shadow = unsafe { &mut *SHADOW.0.get() };
    let length = console.shadow_len;
    let Some(pixels) = shadow.get_mut(..length) else {
        return;
    };
    let mut screen = ScreenBuffer {
        pixels,
        width: console.layout.width,
        height: console.layout.height,
        pitch: console.shadow_pitch,
        format: console.format,
    };
    if !bytes.is_empty() {
        let start = crate::time::now_ns();
        let Ok(dirty) = console.text.write_damage(&mut screen, bytes) else {
            return;
        };
        console.stats.parse_ns = console
            .stats
            .parse_ns
            .saturating_add(crate::time::now_ns().saturating_sub(start));
        console.stats.bytes = console.stats.bytes.saturating_add(bytes.len() as u64);
        console.stats.writes = console.stats.writes.saturating_add(1);
        if !dirty.bounds().is_empty() {
            console
                .pending
                .get_or_insert(RowDamage::empty_for(
                    screen.height,
                    console.layout.font.height() as u32,
                ))
                .merge(dirty);
        }
    }
    let ready = console.pending.is_some()
        && console.text.presentation_ready()
        && !BATCHING.load(Ordering::Acquire);
    if DEFERRED.load(Ordering::Acquire) {
        if console.pending.is_none() && !console.painting && console.text.presentation_ready() {
            console.stats.completed_bytes = console.stats.bytes;
        }
        READY.store(ready, Ordering::Release);
        drop(state);
        if ready {
            WAIT.wake(0, 0, 1);
        }
        return;
    }
    if ready {
        // SAFETY: no repaint worker owns scanout until DEFERRED is set under STATE.
        let pixels = unsafe {
            core::slice::from_raw_parts_mut(console.base as *mut u8, console.scanout_len)
        };
        let mut target = ScreenBuffer {
            pixels,
            width: console.width,
            height: console.height,
            pitch: console.pitch,
            format: console.format,
        };
        if let Some(dirty) = console.pending {
            match present::present(&screen, &mut target, console.layout, dirty.bounds()) {
                Ok(Some(rows)) => {
                    super::clean_region(
                        console.base,
                        console.pitch,
                        console.format.bytes_per_pixel(),
                        DirtyRect {
                            x: 0,
                            y: rows.first,
                            width: console.width,
                            height: rows.last.saturating_sub(rows.first).saturating_add(1),
                        },
                    );
                    console.pending = None;
                }
                Ok(None) => console.pending = None,
                Err(_) => {}
            }
        }
    }
}

/// Start once after the boot consumers have flushed the closing separator.
pub fn start_deferred() -> Result<(), Errno> {
    let length = {
        let state = STATE.lock();
        let Some(console) = state.as_ref() else {
            return Ok(());
        };
        console.shadow_len
    };
    if STARTED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Ok(());
    }
    let result = (|| {
        let mut snapshot = Vec::new();
        let mut previous = Vec::new();
        snapshot
            .try_reserve_exact(length)
            .map_err(|_| Errno::ENOMEM)?;
        previous
            .try_reserve_exact(length)
            .map_err(|_| Errno::ENOMEM)?;
        snapshot.resize(length, 0);
        previous.resize(length, 0);
        // Allocate console cells and alternate-screen storage outside the IRQ lock.
        let (width, height, font) = {
            let state = STATE.lock();
            let console = state.as_ref().ok_or(Errno::ENODEV)?;
            (
                console.layout.width,
                console.layout.height,
                console.layout.font,
            )
        };
        let buffers = super::text::CellStorage::allocate_with_font(font, width, height, length)
            .map_err(|_| Errno::ENOMEM)?;
        {
            let mut state = STATE.lock();
            state
                .as_mut()
                .ok_or(Errno::ENODEV)?
                .text
                .enable_cell_tracking(buffers);
        }
        *IMAGES.lock() = Some(Images { snapshot, previous });
        sched::spawn_kernel("fb-repaint", repaint_worker)?;
        Ok(())
    })();
    if result.is_err() {
        IMAGES.lock().take();
        STARTED.store(false, Ordering::Release);
    }
    result
}

#[derive(Clone, Copy)]
struct Frame {
    base: usize,
    width: u32,
    height: u32,
    pitch: u32,
    scanout_len: usize,
    shadow_pitch: u32,
    format: PixelFormat,
    layout: ConsoleLayout,
    dirty: RowDamage,
    bytes: u64,
}

fn snapshot(out: &mut [u8]) -> Option<Frame> {
    let mut state = STATE.lock();
    let console = state.as_mut()?;
    if !console.text.presentation_ready() || BATCHING.load(Ordering::Acquire) {
        READY.store(false, Ordering::Release);
        return None;
    }
    let dirty = console.pending?;
    let start = crate::time::now_ns();
    let stride = console.shadow_pitch as usize;
    // SAFETY: the snapshot holds STATE; writers cannot change SHADOW during the copy.
    let shadow = unsafe { &*SHADOW.0.get() };
    for band in dirty.ranges() {
        let first = (band.first as usize).checked_mul(stride)?;
        let end = (band.last as usize).checked_add(1)?.checked_mul(stride)?;
        out.get_mut(first..end)?
            .copy_from_slice(shadow.get(first..end)?);
    }
    console.pending = None;
    console.painting = true;
    READY.store(false, Ordering::Release);
    console.stats.snapshot_ns = console
        .stats
        .snapshot_ns
        .saturating_add(crate::time::now_ns().saturating_sub(start));
    Some(Frame {
        base: console.base,
        width: console.width,
        height: console.height,
        pitch: console.pitch,
        scanout_len: console.scanout_len,
        shadow_pitch: console.shadow_pitch,
        format: console.format,
        layout: console.layout,
        dirty,
        bytes: console.stats.bytes,
    })
}

fn repaint_worker() {
    let Some(mut images) = IMAGES.lock().take() else {
        return;
    };
    let mut valid = {
        let mut state = STATE.lock();
        let Some(console) = state.as_mut() else {
            return;
        };
        console.stats = Stats::default();
        let valid = console.pending.is_none();
        if valid {
            // No pending update: the synchronous path has already presented this exact image.
            // SAFETY: STATE excludes all software image writers.
            let shadow = unsafe { &*SHADOW.0.get() };
            if let Some(pixels) = shadow.get(..images.previous.len()) {
                images.previous.copy_from_slice(pixels);
                images.snapshot.copy_from_slice(pixels);
            } else {
                return;
            }
        } else {
            // An open synchronized update has not yet reached scanout. Wait for its close,
            // then initialize the complete displayed history from a stable snapshot.
            console.pending = Some(RowDamage::all_for(
                console.layout.height,
                console.layout.font.height() as u32,
            ));
        }
        DEFERRED.store(true, Ordering::Release);
        READY.store(
            console.pending.is_some()
                && console.text.presentation_ready()
                && !BATCHING.load(Ordering::Acquire),
            Ordering::Release,
        );
        valid
    };
    loop {
        wait_for_update().unwrap_or_else(|error| panic!("fb repaint: wait failed: {error:?}"));
        let _ = sched::sleep::sleep_ns(FRAME_NS);
        let Some(frame) = snapshot(&mut images.snapshot) else {
            continue;
        };
        let start = crate::time::now_ns();
        let source = ScreenBuffer {
            pixels: &mut images.snapshot,
            width: frame.layout.width,
            height: frame.layout.height,
            pitch: frame.shadow_pitch,
            format: frame.format,
        };
        // SAFETY: after DEFERRED the repaint worker is the sole scanout owner. Parsing only
        // accesses SHADOW; the immutable local Frame and snapshot remain stable while painting.
        let pixels =
            unsafe { core::slice::from_raw_parts_mut(frame.base as *mut u8, frame.scanout_len) };
        let mut target = ScreenBuffer {
            pixels,
            width: frame.width,
            height: frame.height,
            pitch: frame.pitch,
            format: frame.format,
        };
        let mut changed = false;
        let result = frame.dirty.ranges().try_for_each(|band| {
            present::present_cached_spans(
                &source,
                &mut images.previous,
                &mut target,
                frame.layout,
                band,
                valid,
                |region| {
                    changed = true;
                    super::clean_region_lines(
                        frame.base,
                        frame.pitch,
                        frame.format.bytes_per_pixel(),
                        region,
                    );
                },
            )
        });
        if changed {
            super::barrier();
        }
        let elapsed = crate::time::now_ns().saturating_sub(start);
        let mut state = STATE.lock();
        if let Some(console) = state.as_mut() {
            console.painting = false;
            console.stats.paint_ns = console.stats.paint_ns.saturating_add(elapsed);
            if changed {
                console.stats.presents = console.stats.presents.saturating_add(1);
            }
            if result.is_err() {
                // Retry a full snapshot, including any terminal changes since this frame.
                console.pending = Some(RowDamage::all_for(
                    console.layout.height,
                    console.layout.font.height() as u32,
                ));
                READY.store(
                    console.text.presentation_ready() && !BATCHING.load(Ordering::Acquire),
                    Ordering::Release,
                );
                valid = false;
            } else {
                valid = true;
                console.stats.completed_bytes =
                    if console.pending.is_none() && console.text.presentation_ready() {
                        console.stats.bytes
                    } else {
                        frame.bytes
                    };
            }
        }
    }
}

fn wait_for_update() -> Result<(), Errno> {
    while !READY.load(Ordering::Acquire) {
        let id = sched::current_thread().ok_or(Errno::ESRCH)?.id;
        let token = sched::begin_block()?;
        let result = WAIT.enqueue_if(0, 0, || Ok(!READY.load(Ordering::Acquire)));
        let status = match result {
            Ok(true) => {
                let status = sched::block_current();
                WAIT.remove(0, 0, id);
                if status == 0 {
                    Ok(())
                } else {
                    Err(Errno::EINTR)
                }
            }
            Ok(false) => Ok(()),
            Err(error) => Err(error),
        };
        sched::end_block(token);
        status?;
    }
    Ok(())
}

/// Read measurements without printing recursively through the console.
#[allow(dead_code)]
pub fn stats() -> Stats {
    STATE
        .lock()
        .as_ref()
        .map(|console| console.stats)
        .unwrap_or_default()
}
