// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Ordered terminal updates and deferred physical painting.
//!
//! Donor: FreeBSD sys/dev/vt/vt_core.c, vtterm_post_input, vt_flush, vt_timer (BSD-2-Clause).
//! Like VT's snapshot-before-bitblt path, the parser owns cells rather than pixels and copies a
//! bounded dirty-cell snapshot while holding the terminal lock, then drops the lock before
//! composing changed cells in a bounded scratch band and committing complete scanline runs to the
//! physical framebuffer. Early boot uses bounded static cell grids before the heap exists. The
//! 25-Hz active cadence and sleeping idle worker follow VT's flush timer lifecycle.

extern crate alloc;

use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};
use raven_abi::errno::Errno;

use super::cell::{CellChange, CellSurface, PaintCell};
use super::pixel::PixelFormat;
use super::present::{self, ConsoleLayout};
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
    /// Time spent parsing into cells.
    pub parse_ns: u64,
    /// Time spent copying a stable dirty-cell snapshot.
    pub snapshot_ns: u64,
    /// Time spent rasterising cells and cleaning scanout.
    pub paint_ns: u64,
}

struct EarlyCells(UnsafeCell<[PaintCell; present::MAX_CELLS * 2]>);
// SAFETY: init has exclusive ownership while detached; STATE serializes published access.
unsafe impl Sync for EarlyCells {}
static EARLY_CELLS: EarlyCells =
    EarlyCells(UnsafeCell::new([PaintCell::EMPTY; present::MAX_CELLS * 2]));
struct StageScratch(UnsafeCell<[u8; present::MAX_SCRATCH_BYTES]>);
// SAFETY: synchronous paints hold STATE. Detach excludes active worker snapshots
// before ownership returns to init for a display change.
unsafe impl Sync for StageScratch {}
static STAGE_SCRATCH: StageScratch = StageScratch(UnsafeCell::new([0; present::MAX_SCRATCH_BYTES]));
static STATE: IrqSpinLock<Option<Console>> = IrqSpinLock::new(None);
static BATCHING: AtomicBool = AtomicBool::new(false);
static DEFERRED: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);
static READY: AtomicBool = AtomicBool::new(false);
static WAIT: WaitQueue = WaitQueue::new();
struct Images {
    changes: Vec<CellChange>,
    presented: Vec<PaintCell>,
    presented_cursor: Option<(u32, u32)>,
    baseline_valid: bool,
}
static IMAGES: IrqSpinLock<Option<Images>> = IrqSpinLock::new(None);

/// Withdraw scanout only between paints. A snapshot holds ownership until
/// the worker clears `painting` under this same lock.
pub fn detach() -> bool {
    let mut state = STATE.lock();
    if state.as_ref().is_some_and(|c| c.painting)
        || (STARTED.load(Ordering::Acquire) && !DEFERRED.load(Ordering::Acquire))
    {
        return false;
    }
    READY.store(false, Ordering::Release);
    *state = None;
    true
}

/// Initialize the single firmware console at boot or after a successful detach.
///
/// `base` must name a mapped, exclusively owned framebuffer of at least `pitch * height`
/// bytes, retained until detach.
///
/// # Safety
/// The caller must guarantee exclusive ownership and the lifetime above.
pub unsafe fn init(
    base: usize,
    width: u32,
    height: u32,
    pitch: u32,
    format: PixelFormat,
    layout: ConsoleLayout,
) -> Result<(), TextError> {
    let replacement = if DEFERRED.load(Ordering::Acquire) {
        let cells = (layout.columns() as usize)
            .checked_mul(layout.rows() as usize)
            .ok_or(TextError::ScreenTooSmall)?;
        Some(images_for(cells).map_err(|_| TextError::OutOfMemory)?)
    } else {
        None
    };
    if STATE.lock().is_some() {
        return Err(TextError::ScreenTooSmall);
    }
    let scanout_len = (pitch as usize)
        .checked_mul(height as usize)
        .ok_or(TextError::ScreenTooSmall)?;
    let bytes_per_pixel = format.bytes_per_pixel();
    let logical_row_bytes = (layout.width as usize)
        .checked_mul(bytes_per_pixel)
        .ok_or(TextError::ScreenTooSmall)?;
    let logical_len = logical_row_bytes
        .checked_mul(layout.height as usize)
        .ok_or(TextError::ScreenTooSmall)?;
    let logical_pitch = u32::try_from(logical_row_bytes).map_err(|_| TextError::ScreenTooSmall)?;
    if logical_len > scanout_len {
        return Err(TextError::ScreenTooSmall);
    }
    // SAFETY: STATE stays empty until publication below. The single initializer
    // owns the backing, and no previous console retains these slices.
    let storage = EARLY_CELLS.0.get() as *mut PaintCell;
    // SAFETY: the two slices cover disjoint halves of the static backing and live for the
    // kernel lifetime; `init` is the only owner before the console is published.
    let (active, saved) = unsafe {
        (
            core::slice::from_raw_parts_mut(storage, present::MAX_CELLS),
            core::slice::from_raw_parts_mut(storage.add(present::MAX_CELLS), present::MAX_CELLS),
        )
    };
    let mut text = {
        // SAFETY: caller supplies the validated firmware allocation; the logical view is only
        // read for geometry validation during construction and is dropped before scanout use.
        let logical_pixels =
            unsafe { core::slice::from_raw_parts_mut(base as *mut u8, logical_len) };
        let view = ScreenBuffer {
            pixels: logical_pixels,
            width: layout.width,
            height: layout.height,
            pitch: logical_pitch,
            format,
        };
        TextConsole::with_font_static(&view, layout.font, active, saved)?
    };
    let _ = text.clear_cells();
    // SAFETY: caller supplies the validated firmware allocation, exclusively owned here.
    let pixels = unsafe { core::slice::from_raw_parts_mut(base as *mut u8, scanout_len) };
    let mut target = ScreenBuffer {
        pixels,
        width,
        height,
        pitch,
        format,
    };
    // SAFETY: no active snapshot or published console can own scratch during init.
    let scratch = unsafe { &mut *STAGE_SCRATCH.0.get() };
    let changed = text.render_dirty_staged(&mut target, layout, scratch, |rect, _| {
        super::clean_region_lines(base, pitch, bytes_per_pixel, rect);
    })?;
    if changed {
        super::barrier();
    }
    if let Some(mut images) = replacement {
        images.baseline_valid = text.copy_cells(&mut images.presented);
        images.presented_cursor = text.cursor_overlay();
        let retired = IMAGES.lock().replace(images);
        drop(retired);
    }
    *STATE.lock() = Some(Console {
        base,
        width,
        height,
        pitch,
        scanout_len,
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
    if !bytes.is_empty() {
        let start = crate::time::now_ns();
        let dirty = console.text.write_cells(bytes);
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
                    console.layout.height,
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
        let layout = console.layout;
        let base = console.base;
        let pitch = console.pitch;
        let scanout_len = console.scanout_len;
        let format = console.format;
        // SAFETY: no repaint worker owns scanout until DEFERRED is set under STATE.
        let pixels = unsafe { core::slice::from_raw_parts_mut(base as *mut u8, scanout_len) };
        let mut target = ScreenBuffer {
            pixels,
            width: console.width,
            height: console.height,
            pitch,
            format,
        };
        // SAFETY: synchronous paints hold STATE before the deferred worker starts.
        let scratch = unsafe { &mut *STAGE_SCRATCH.0.get() };
        if let Ok(changed) =
            console
                .text
                .render_dirty_staged(&mut target, layout, scratch, |rect, _| {
                    super::clean_region_lines(base, pitch, format.bytes_per_pixel(), rect);
                })
        {
            if changed {
                super::barrier();
            }
            console.pending = None;
        }
    }
}

/// Start once after the boot consumers have flushed the closing separator.
pub fn start_deferred() -> Result<(), Errno> {
    let cells = {
        let state = STATE.lock();
        let Some(console) = state.as_ref() else {
            return Ok(());
        };
        usize::try_from(console.layout.columns())
            .ok()
            .and_then(|columns| {
                usize::try_from(console.layout.rows())
                    .ok()
                    .and_then(|rows| columns.checked_mul(rows))
            })
            .ok_or(Errno::ENOMEM)?
    };
    if STARTED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Ok(());
    }
    let result = (|| {
        *IMAGES.lock() = Some(images_for(cells)?);
        sched::spawn_kernel("fb-repaint", repaint_worker)?;
        Ok(())
    })();
    if result.is_err() {
        IMAGES.lock().take();
        STARTED.store(false, Ordering::Release);
    }
    result
}

fn images_for(cells: usize) -> Result<Images, Errno> {
    let mut changes = Vec::new();
    changes
        .try_reserve_exact(cells)
        .map_err(|_| Errno::ENOMEM)?;
    let mut presented = Vec::new();
    presented
        .try_reserve_exact(cells)
        .map_err(|_| Errno::ENOMEM)?;
    presented.resize(cells, PaintCell::BLANK);
    Ok(Images {
        changes,
        presented,
        presented_cursor: None,
        baseline_valid: false,
    })
}

#[derive(Clone, Copy)]
struct Frame {
    base: usize,
    width: u32,
    height: u32,
    pitch: u32,
    scanout_len: usize,
    format: PixelFormat,
    layout: ConsoleLayout,
    cursor: Option<(u32, u32)>,
    bytes: u64,
}

fn snapshot(images: &mut Images) -> Option<Frame> {
    let mut retired = None;
    let mut state = STATE.lock();
    let console = state.as_mut()?;
    if let Some(replacement) = IMAGES.lock().take() {
        retired = Some(core::mem::replace(images, replacement));
    }
    let out = &mut images.changes;
    if !console.text.presentation_ready() || BATCHING.load(Ordering::Acquire) {
        READY.store(false, Ordering::Release);
        return None;
    }
    let dirty = console.pending?;
    let start = crate::time::now_ns();
    out.clear();
    let cursor = match console.text.snapshot_dirty(out) {
        Ok(cursor) => cursor,
        Err(_) => {
            console.pending = Some(dirty);
            READY.store(true, Ordering::Release);
            return None;
        }
    };
    console.pending = None;
    console.painting = true;
    READY.store(false, Ordering::Release);
    console.stats.snapshot_ns = console
        .stats
        .snapshot_ns
        .saturating_add(crate::time::now_ns().saturating_sub(start));
    let frame = Frame {
        base: console.base,
        width: console.width,
        height: console.height,
        pitch: console.pitch,
        scanout_len: console.scanout_len,
        format: console.format,
        layout: console.layout,
        cursor,
        bytes: console.stats.bytes,
    };
    drop(state);
    drop(retired);
    Some(frame)
}

fn repaint_worker() {
    let Some(mut images) = IMAGES.lock().take() else {
        return;
    };
    {
        let mut state = STATE.lock();
        let Some(console) = state.as_mut() else {
            return;
        };
        console.stats = Stats::default();
        if console.pending.is_none() && !console.text.has_dirty_cells() {
            if !console.text.copy_cells(&mut images.presented) {
                return;
            }
            images.presented_cursor = console.text.cursor_overlay();
            images.baseline_valid = true;
        } else {
            console.text.mark_all_dirty();
            console.pending = Some(RowDamage::all_for(
                console.layout.height,
                console.layout.font.height() as u32,
            ));
            images.baseline_valid = false;
        }
        DEFERRED.store(true, Ordering::Release);
        READY.store(
            console.pending.is_some()
                && console.text.presentation_ready()
                && !BATCHING.load(Ordering::Acquire),
            Ordering::Release,
        );
    }
    loop {
        wait_for_update().unwrap_or_else(|error| panic!("fb repaint: wait failed: {error:?}"));
        let _ = sched::sleep::sleep_ns(FRAME_NS);
        let Some(frame) = snapshot(&mut images) else {
            continue;
        };
        let start = crate::time::now_ns();
        // SAFETY: after DEFERRED the repaint worker is the sole scanout owner. Parsing only
        // updates cells; the immutable snapshot and Frame remain stable while painting.
        let pixels =
            unsafe { core::slice::from_raw_parts_mut(frame.base as *mut u8, frame.scanout_len) };
        let mut target = ScreenBuffer {
            pixels,
            width: frame.width,
            height: frame.height,
            pitch: frame.pitch,
            format: frame.format,
        };
        let mut clean_changed = false;
        // SAFETY: after DEFERRED the repaint worker is the sole scratch and scanout owner.
        let scratch = unsafe { &mut *STAGE_SCRATCH.0.get() };
        let result = super::cell::render_cell_changes_staged_filtered(
            images.changes.iter().copied(),
            CellSurface {
                columns: frame.layout.columns(),
                rows: frame.layout.rows(),
                cursor: frame.cursor,
                layout: frame.layout,
            },
            images.baseline_valid.then_some(images.presented.as_slice()),
            images.presented_cursor,
            &mut target,
            scratch,
            |region, _| {
                clean_changed = true;
                super::clean_region_lines(
                    frame.base,
                    frame.pitch,
                    frame.format.bytes_per_pixel(),
                    region,
                );
            },
        );
        if result.is_ok() {
            for change in &images.changes {
                if let Some(slot) = images.presented.get_mut(change.index as usize) {
                    *slot = change.cell;
                }
            }
            images.presented_cursor = frame.cursor;
            images.baseline_valid = true;
        }
        if result.is_ok() && clean_changed {
            super::barrier();
        }
        let elapsed = crate::time::now_ns().saturating_sub(start);
        let mut state = STATE.lock();
        if let Some(console) = state.as_mut() {
            console.painting = false;
            console.stats.paint_ns = console.stats.paint_ns.saturating_add(elapsed);
            if result.is_ok() && clean_changed {
                console.stats.presents = console.stats.presents.saturating_add(1);
            }
            if result.is_err() {
                // Retry a full snapshot, including any terminal changes since this frame.
                images.baseline_valid = false;
                console.text.mark_all_dirty();
                console.pending = Some(RowDamage::all_for(
                    console.layout.height,
                    console.layout.font.height() as u32,
                ));
                READY.store(
                    console.text.presentation_ready() && !BATCHING.load(Ordering::Acquire),
                    Ordering::Release,
                );
            } else {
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
