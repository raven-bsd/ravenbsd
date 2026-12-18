// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Boot initfs access.
//!
//! The loader places the initfs in memory that stays `KernelAndModules`; paging keeps it mapped
//! through the HHDM. The image is parsed and fully validated once, then looked up without
//! allocation or a second payload scan.

use core::cell::UnsafeCell;

use raven_initfs::{Entry, VerifiedInitfs};

use crate::memory::{frame, paging};

struct InitfsCell(UnsafeCell<Option<VerifiedInitfs<'static>>>);

// SAFETY: the cell is written once during single-CPU boot and read-only afterwards.
unsafe impl Sync for InitfsCell {}

static INITFS: InitfsCell = InitfsCell(UnsafeCell::new(None));

/// Parse and validate the initfs image from the copied BootInfo.
///
/// The loader passes the image through unvalidated, so this is the single full CRC pass. A
/// malformed image or a bad handoff leaves the cell empty; the raw BootInfo range never becomes
/// a trusted view.
pub fn init() {
    // SAFETY: paging published the copied BootInfo before initfs initialisation.
    let info = unsafe { &*paging::boot_info_ptr() };
    if info.initfs.base == 0 || info.initfs.len == 0 {
        return;
    }
    let Some(length) = usize::try_from(info.initfs.len).ok() else {
        return;
    };
    let pointer = frame::phys_to_virt(frame::PhysAddr(info.initfs.base));
    if pointer.is_null() {
        return;
    }
    // SAFETY: the range is the loader-provided initfs copy, remains mapped as KernelAndModules,
    // and the length was validated by the boot handoff.
    let bytes = unsafe { core::slice::from_raw_parts(pointer, length) };
    if let Ok(verified) = VerifiedInitfs::parse(bytes) {
        // SAFETY: the cell is written once during boot before any lookup.
        unsafe {
            INITFS.0.get().write(Some(verified));
        }
    }
}

/// Look up a path in the verified initfs; `None` when the image is missing or malformed.
pub fn lookup(path: &str) -> Option<Entry<'static>> {
    // SAFETY: the cell is written once during boot and only read afterwards.
    unsafe { (*INITFS.0.get()).and_then(|initfs| initfs.get(path)) }
}

/// Reproducible image build time, for boards without a hardware wall clock.
#[cfg(all(target_arch = "aarch64", raven_pi4))]
pub fn image_epoch() -> Option<u64> {
    // SAFETY: the verified initfs is immutable after single-CPU setup.
    unsafe { (*INITFS.0.get()).map(|initfs| initfs.image_epoch()) }
}

/// Length in bytes of the strictly validated boot archive.
///
/// The verified witness is the mapping authority: a subrange is accepted only when the complete
/// strict parse covered its bytes. A malformed image or a failed handoff leaves no witness, so
/// every initfs mapping is refused instead of exposing unverified bytes to a user address space.
pub fn verified_len() -> Option<u64> {
    // SAFETY: the cell is written once during single-CPU boot and only read afterwards.
    unsafe { (*INITFS.0.get()).map(|initfs| initfs.identity().len) }
}

/// Validate a requested `[offset, offset + len)` against the verified archive.
///
/// Returns the verified archive length when the range lies wholly inside the payload the strict
/// boot parse covered. An absent witness or a zero-length request is refused.
pub fn verified_range(offset: u64, len: u64) -> Option<u64> {
    let image_len = verified_len()?;
    if len == 0 {
        return None;
    }
    let end = offset.checked_add(len)?;
    (end <= image_len).then_some(image_len)
}
