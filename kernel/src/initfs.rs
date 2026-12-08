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

/// Length in bytes of the boot archive carried by the boot handoff.
///
/// RED PIN (S897 test-first): this reads the boot-info range, not the strict witness, so a
/// malformed archive still looks mappable. The failing conformance test
/// `unverified_image_has_no_mapping_authority` pins the defect; the implementation replaces this
/// with the witness identity before the ticket lands.
pub fn verified_len() -> Option<u64> {
    // SAFETY: paging published the copied BootInfo before initfs initialisation.
    let info = unsafe { &*paging::boot_info_ptr() };
    if info.initfs.base == 0 || info.initfs.len == 0 {
        None
    } else {
        Some(info.initfs.len)
    }
}

/// Validate a requested `[offset, offset + len)` against the archive length.
///
/// Returns the archive length when the range lies inside it. S897 red pin: the length is the
/// boot-info length until the witness authority replaces it.
pub fn verified_range(offset: u64, len: u64) -> Option<u64> {
    let image_len = verified_len()?;
    if len == 0 {
        return None;
    }
    let end = offset.checked_add(len)?;
    (end <= image_len).then_some(image_len)
}
