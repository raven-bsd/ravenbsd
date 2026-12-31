// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Kernel mapper backend components.
//!
//! The raw retirement-capable mapper is constructed with these components and a root incarnation
//! identity. Their fields are private to this module and the only constructor is
//! `new_components`, scoped to the parent `paging` module. Sibling modules cannot instantiate
//! them or choose an identity independently.

use core::sync::atomic::{AtomicU64, Ordering};

use raven_rmm::{FrameAllocator as RmmFrameAllocator, PhysAddr, PhysMemory, TlbFlusher, VirtAddr};

use crate::kprintln;
use crate::memory::frame;

/// Page-table frames currently allocated through [`KernelFrameAllocator`] (test-only metric).
static PAGE_TABLE_FRAMES: AtomicU64 = AtomicU64::new(0);

/// Page-table frames currently allocated (K449 test-only metric).
#[allow(dead_code)] // Retained for the next diagnostic image; the sampler zeroed the column (20a6cb182).
pub fn page_table_frames() -> u64 {
    PAGE_TABLE_FRAMES.load(Ordering::Acquire)
}

/// Record page-table frames returned to the allocator after validated retirement.
pub(crate) fn note_page_table_frames_released(freed: u64) {
    let _ = PAGE_TABLE_FRAMES.fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
        Some(count.saturating_sub(freed))
    });
}

/// Record page-table frames rejected by the allocator during validated release.
pub(crate) fn note_table_release_failures(failed: u64) {
    if failed == 0 {
        return;
    }
    let first = TABLE_RELEASE_FAILURES.fetch_add(failed, Ordering::AcqRel);
    if first == 0 {
        kprintln!("paging: {failed} page-table frames rejected by allocator");
    }
}

static TABLE_RELEASE_FAILURES: AtomicU64 = AtomicU64::new(0);
/// Selftest-only physical frame whose table read is made unreadable.
static TEST_TABLE_READ_FAILURE: AtomicU64 = AtomicU64::new(0);
static TEST_TABLE_READ_OCCURRENCE: AtomicU64 = AtomicU64::new(0);
static TEST_TABLE_READ_NEXT_OCCURRENCE: AtomicU64 = AtomicU64::new(0);
static TEST_TABLE_READ_CALLS: AtomicU64 = AtomicU64::new(0);

/// Number of page-table frames the frame allocator refused to release (diagnostic).
#[allow(dead_code)]
pub fn table_release_failures() -> u64 {
    TABLE_RELEASE_FAILURES.load(Ordering::Acquire)
}

pub(crate) fn test_arm_table_read_failure_at(physical: u64, occurrence: u64) {
    TEST_TABLE_READ_CALLS.store(0, Ordering::Release);
    TEST_TABLE_READ_OCCURRENCE.store(occurrence, Ordering::Release);
    TEST_TABLE_READ_NEXT_OCCURRENCE.store(0, Ordering::Release);
    TEST_TABLE_READ_FAILURE.store(physical, Ordering::Release);
}

pub(crate) fn test_arm_table_read_failure_sequence_at(physical: u64, first: u64, second: u64) {
    TEST_TABLE_READ_CALLS.store(0, Ordering::Release);
    TEST_TABLE_READ_OCCURRENCE.store(first, Ordering::Release);
    TEST_TABLE_READ_NEXT_OCCURRENCE.store(second, Ordering::Release);
    TEST_TABLE_READ_FAILURE.store(physical, Ordering::Release);
}

pub(crate) fn test_arm_table_read_failure(physical: u64) {
    test_arm_table_read_failure_at(physical, 0);
}

pub(crate) fn test_disarm_table_read_failure() {
    TEST_TABLE_READ_FAILURE.store(0, Ordering::Release);
    TEST_TABLE_READ_OCCURRENCE.store(0, Ordering::Release);
    TEST_TABLE_READ_NEXT_OCCURRENCE.store(0, Ordering::Release);
    TEST_TABLE_READ_CALLS.store(0, Ordering::Release);
}

fn test_table_read_failed(physical: u64) -> bool {
    let target = TEST_TABLE_READ_FAILURE.load(Ordering::Acquire);
    if target == 0 || target != physical {
        return false;
    }
    let occurrence = TEST_TABLE_READ_OCCURRENCE.load(Ordering::Acquire);
    if occurrence == 0 {
        return true;
    }
    let call = TEST_TABLE_READ_CALLS
        .fetch_add(1, Ordering::AcqRel)
        .saturating_add(1);
    if call == occurrence {
        let next = TEST_TABLE_READ_NEXT_OCCURRENCE.swap(0, Ordering::AcqRel);
        if next == 0 {
            TEST_TABLE_READ_FAILURE.store(0, Ordering::Release);
            TEST_TABLE_READ_OCCURRENCE.store(0, Ordering::Release);
        } else {
            TEST_TABLE_READ_OCCURRENCE.store(next, Ordering::Release);
        }
        true
    } else {
        false
    }
}

/// A non-retiring frame allocator backed by the kernel's own frame allocator.
pub struct KernelFrameAllocator {
    _private: (),
}

/// Authority proving that a live-table detachment originates from a bound removal owner.
///
/// Fields are private to this module; only `new_owner_components`, reached through the
/// aspace-private owner capability, constructs a value.
pub struct RemovalDetachAuthority {
    _private: (),
}

/// Address-space owner frame allocator; only created through the owner capability path.
pub struct OwnerFrameAllocator {
    authority: RemovalDetachAuthority,
}

macro_rules! impl_kernel_frame_allocator {
    ($ty:ty, $detach:expr) => {
        impl RmmFrameAllocator for $ty {
            type Token = frame::TableToken;

            fn allocate(&mut self) -> Option<PhysAddr> {
                frame::alloc_zeroed_frame().map(rmm_phys)
            }

            fn allocate_table(&mut self) -> Option<(PhysAddr, Self::Token)> {
                let (physical, token) = frame::alloc_zeroed_table_frame()?;
                PAGE_TABLE_FRAMES.fetch_add(1, Ordering::AcqRel);
                Some((rmm_phys(physical), token))
            }

            fn free(&mut self, frame: PhysAddr) {
                let _ = frame::free_frame(frame_phys(frame));
            }

            fn free_unlinked(&mut self, frame: PhysAddr, token: Self::Token) {
                match frame::free_unlinked_table_frame(frame_phys(frame), token) {
                    Ok(()) => {
                        let _ = PAGE_TABLE_FRAMES.fetch_update(
                            Ordering::AcqRel,
                            Ordering::Acquire,
                            |count| count.checked_sub(1),
                        );
                    }
                    Err((error, _token)) => {
                        // Construction unwind was refused after the frame left/preserved table
                        // ownership. Preserve the exact identity and actual failure reason; only
                        // a known-allocated synthetic refusal is counted as retained ownership.
                        let _ =
                            crate::memory::table_retire::quarantine_failed_unlinked(frame, error);
                    }
                }
            }

            fn table_linked(
                &mut self,
                frame: PhysAddr,
                token: Self::Token,
            ) -> Result<Self::Token, (PhysAddr, Self::Token)> {
                frame::admit_table_frame(frame_phys(frame), token)
                    .map_err(|(physical, token)| (rmm_phys(physical), token))
            }

            fn table_unlinked(
                &mut self,
                frame: PhysAddr,
                token: Self::Token,
            ) -> Result<Self::Token, (PhysAddr, Self::Token)> {
                frame::rollback_admitted_frame(frame_phys(frame), token)
                    .map_err(|(physical, token)| (rmm_phys(physical), token))
            }

            fn table_published(&mut self, frame: PhysAddr, token: Self::Token) -> bool {
                frame::publish_admitted_frame(frame_phys(frame), token)
            }

            fn table_detached(&mut self, frame: PhysAddr) -> Option<Self::Token> {
                let detach: fn(&Self, frame::PhysAddr) -> Option<frame::TableToken> = $detach;
                detach(self, frame_phys(frame))
            }

            fn table_reattached(&mut self, frame: PhysAddr, token: Self::Token) -> bool {
                frame::mark_table_reattached(frame_phys(frame), token)
            }

            fn quarantine_table(&mut self, frame: PhysAddr) {
                let _ = crate::memory::table_retire::quarantine_exceptional_table(frame);
            }
        }
    };
}

fn detach_none(
    _allocator: &KernelFrameAllocator,
    _frame: frame::PhysAddr,
) -> Option<frame::TableToken> {
    None
}

fn detach_owner(
    allocator: &OwnerFrameAllocator,
    frame: frame::PhysAddr,
) -> Option<frame::TableToken> {
    frame::mark_table_detached_for_removal(&allocator.authority, frame)
}

impl_kernel_frame_allocator!(KernelFrameAllocator, detach_none);
impl_kernel_frame_allocator!(OwnerFrameAllocator, detach_owner);

/// Direct-map access used by the mapper.
pub struct KernelPhysMemory {
    _private: (),
}

impl PhysMemory for KernelPhysMemory {
    fn phys_to_virt(&self, phys: PhysAddr) -> *mut u8 {
        let physical = frame_phys(phys);
        if test_table_read_failed(physical.0) {
            return core::ptr::null_mut();
        }
        frame::phys_to_virt(physical)
    }
}

/// TLB invalidation for the active kernel tables.
pub struct KernelTlb {
    _private: (),
}

#[cfg(target_arch = "x86_64")]
impl TlbFlusher for KernelTlb {
    fn flush(&mut self, virt: VirtAddr) {
        // SAFETY: `invlpg` is a ring-0 instruction that only invalidates one TLB entry.
        unsafe {
            core::arch::asm!(
                "invlpg [{}]",
                in(reg) virt.data(),
                options(nostack, preserves_flags),
            );
        }
    }

    fn flush_all(&mut self) {
        // SAFETY: reloading CR3 with its current value invalidates non-global TLB entries; it does
        // not change the address space.
        unsafe {
            core::arch::asm!(
                "mov rax, cr3",
                "mov cr3, rax",
                out("rax") _,
                options(nostack, preserves_flags),
            );
        }
    }
}

#[cfg(target_arch = "aarch64")]
impl TlbFlusher for KernelTlb {
    fn flush(&mut self, virt: VirtAddr) {
        crate::arch::mmu::tlb_flush_page(virt.data());
    }

    fn flush_range(&mut self, start: VirtAddr, len: u64) {
        // One `dsb ishst`/`dsb ish` pair around the whole walk, never one barrier pair per leaf
        // (FreeBSD `pmap_invalidate_range`).
        crate::arch::mmu::tlb_flush_range(start.data(), len);
    }

    fn flush_all(&mut self) {
        crate::arch::mmu::tlb_flush_all();
    }
}

/// Construct non-retiring backend components for ordinary mapper users.
pub(super) fn new_components() -> (KernelFrameAllocator, KernelPhysMemory, KernelTlb) {
    (
        KernelFrameAllocator { _private: () },
        KernelPhysMemory { _private: () },
        KernelTlb { _private: () },
    )
}

/// Construct owner-authorized backend components for the address-space retirement path.
///
/// Only `KernelMapperBackend::new`, which requires the aspace-private owner capability, calls
/// this constructor; ordinary mappers and sibling modules use the non-retiring backend.
pub(super) fn new_owner_components() -> (OwnerFrameAllocator, KernelPhysMemory, KernelTlb) {
    (
        OwnerFrameAllocator {
            authority: RemovalDetachAuthority { _private: () },
        },
        KernelPhysMemory { _private: () },
        KernelTlb { _private: () },
    )
}

fn rmm_phys(phys: frame::PhysAddr) -> PhysAddr {
    PhysAddr(phys.0)
}

fn frame_phys(phys: PhysAddr) -> frame::PhysAddr {
    frame::PhysAddr(phys.0)
}
