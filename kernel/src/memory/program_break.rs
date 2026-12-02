// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Process break ("heap end") bookkeeping.
//!
//! Ported from NetBSD `sys/uvm/uvm_unix.c` `sys_obreak` (revision
//! `36eddebcc36cb0775aa2962005b9c05419a6ff01`) and the `brk(2)` contract:
//!
//! * the break is rounded up to a page boundary for allocation, but the byte-exact address is
//!   kept because `sbrk` query and increment operate on it;
//! * a change that crosses no page boundary changes no mapping;
//! * growth maps fresh zero-filled writable pages, shrink releases whole pages;
//! * the heap is bounded by `RLIMIT_DATA` measured from the initial break;
//! * the break may not be set below its initial position (brk.2), which the kernel enforces
//!   because this mechanism has no libc `__minbrk` clamp in front of it;
//! * a failed growth leaves the break unchanged: the caller maps the planned range first and
//!   only then commits, mirroring `sys_obreak`, which updates `vm_dsize` only after `uvm_map`
//!   returned success.
//!
//! The first call on an image whose initial break is unknown (a userspace spawner maps its own
//! image) establishes the base instead of growing, exactly like Illumos `brk_internal`
//! (`if (p->p_brkbase == 0) p->p_brkbase = nva;`).

use raven_abi::errno::Errno;
#[cfg(target_arch = "aarch64")]
use raven_abi::layout::aarch64::USER_END;
#[cfg(target_arch = "x86_64")]
use raven_abi::layout::x86_64::USER_END;
use raven_vma::PAGE_SIZE;

/// The mapping work one accepted break change needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BreakAction {
    /// The break crosses no page boundary, or the call established the initial break.
    None,
    /// Map a fresh zero-filled, writable range.
    Grow {
        /// First page to map.
        start: u64,
        /// Length in bytes, a positive page multiple.
        len: u64,
    },
    /// Release a mapped range.
    Shrink {
        /// First page to release.
        start: u64,
        /// Length in bytes, a positive page multiple.
        len: u64,
    },
}

/// One validated break change.
///
/// The change is inert until [`ProgramBreak::commit`]; the caller applies
/// [`BreakAction`] to the address space in between and commits only on success.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BreakChange {
    requested: u64,
    previous: u64,
    establish: bool,
    action: BreakAction,
}

#[allow(
    dead_code,
    reason = "the break-change accessors are consumed by the address-space adapter and the \
              future break syscall; the conformance tests read all of them"
)]
impl BreakChange {
    /// The byte-exact break the caller asked for.
    pub const fn requested(self) -> u64 {
        self.requested
    }

    /// The break before this change.
    pub const fn previous(self) -> u64 {
        self.previous
    }

    /// True when this call only establishes the initial break of a spawned image.
    pub const fn establishes(self) -> bool {
        self.establish
    }

    /// The mapping work to perform.
    pub const fn action(self) -> BreakAction {
        self.action
    }
}

/// Per-process break state: the initial base and the byte-exact current break.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProgramBreak {
    base: u64,
    current: u64,
}

impl ProgramBreak {
    /// A break whose initial position is unknown; the first accepted call establishes it.
    pub const fn empty() -> Self {
        Self {
            base: 0,
            current: 0,
        }
    }

    /// A fresh image: the base is the page containing `image_end`.
    pub const fn new(image_end: u64) -> Self {
        let base = round_page(image_end);
        Self {
            base,
            current: base,
        }
    }

    /// The initial break (zero while unestablished).
    #[allow(
        dead_code,
        reason = "query between the conformance tests, the x86-64 selftest and the future syscall"
    )]
    pub const fn base(self) -> u64 {
        self.base
    }

    /// The byte-exact current break.
    pub const fn current(self) -> u64 {
        self.current
    }

    /// The page-rounded end of the mapped heap.
    #[allow(
        dead_code,
        reason = "query between the conformance tests, the x86-64 selftest and the future syscall"
    )]
    pub const fn mapped_end(self) -> u64 {
        round_page(self.current)
    }

    /// Validate `requested` and describe the mapping work without changing any state.
    ///
    /// `data_limit` is the caller's `RLIMIT_DATA` soft limit; the donor bounds the total data
    /// segment (`nbreak - vm_daddr`) and grants an infinite limit as `u64::MAX`.
    pub fn plan(self, requested: u64, data_limit: u64) -> Result<BreakChange, Errno> {
        let end = checked_round_page(requested).ok_or(Errno::ENOMEM)?;
        if end == 0 {
            // NetBSD `sys_obreak`: `if (nbreak == 0 ...) return (ENOMEM);`.
            return Err(Errno::ENOMEM);
        }
        if end > USER_END {
            return Err(Errno::ENOMEM);
        }
        if self.base == 0 {
            // Illumos `brk_internal`: the first call on an image lays down `p_brkbase`.
            return Ok(BreakChange {
                requested,
                previous: self.current,
                establish: true,
                action: BreakAction::None,
            });
        }
        if requested < self.base {
            // brk.2: "the break may not be set to an address below its initial position".
            // The comparison is byte-exact: `base - 1` rounds up to `base`, so comparing the
            // rounded end would silently accept an address below the initial break.
            return Err(Errno::EINVAL);
        }
        let old_end = checked_round_page(self.current).ok_or(Errno::ENOMEM)?;
        if end > old_end {
            let total = end.checked_sub(self.base).ok_or(Errno::ENOMEM)?;
            if total > data_limit {
                return Err(Errno::ENOMEM);
            }
        }
        let action = if end > old_end {
            BreakAction::Grow {
                start: old_end,
                len: end.checked_sub(old_end).ok_or(Errno::ENOMEM)?,
            }
        } else if end < old_end {
            BreakAction::Shrink {
                start: end,
                len: old_end.checked_sub(end).ok_or(Errno::ENOMEM)?,
            }
        } else {
            BreakAction::None
        };
        Ok(BreakChange {
            requested,
            previous: self.current,
            establish: false,
            action,
        })
    }

    /// Apply a change whose mapping work succeeded.
    pub fn commit(&mut self, change: BreakChange) {
        if change.establish {
            self.base = round_page(change.requested);
        }
        self.current = change.requested;
    }

    /// Reset the break for a replaced image (`PROC_EXEC`).
    pub fn reset(&mut self, image_end: u64) {
        *self = Self::new(image_end);
    }
}

/// Round `value` up to the next page boundary, or `None` on overflow.
pub const fn checked_round_page(value: u64) -> Option<u64> {
    match value.checked_add(PAGE_SIZE - 1) {
        Some(bumped) => Some(bumped & !(PAGE_SIZE - 1)),
        None => None,
    }
}

/// Round `value` up to the next page boundary; saturates on overflow.
const fn round_page(value: u64) -> u64 {
    value.saturating_add(PAGE_SIZE - 1) & !(PAGE_SIZE - 1)
}

#[cfg(test)]
#[path = "program_break_ut.rs"]
mod tests;
