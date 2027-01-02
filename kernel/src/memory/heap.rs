// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Kernel heap.
//!
//! A size-class allocator (`raven-kmem`) over a `raven-vmem` arena spanning the architecture's
//! `KERNEL_HEAP_BASE`. The initial 4 MiB are mapped from fresh frames; allocation failures grow
//! the heap by 1 MiB and import the newly mapped range into the arena before retrying. The
//! arena and allocator hold only fixed inline metadata, so allocation never recurses into the
//! global allocator. The allocator never panics: it returns null and the stable runtime raises
//! its allocation-error panic.

use core::alloc::{GlobalAlloc, Layout};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use spin::Mutex;

/// Failed allocation size and caller addresses (K434 owner diagnostic).
static FAIL_SIZE: AtomicUsize = AtomicUsize::new(0);
static FAIL_ALIGN: AtomicUsize = AtomicUsize::new(0);
static FAIL_RA0: AtomicUsize = AtomicUsize::new(0);
static FAIL_RA1: AtomicUsize = AtomicUsize::new(0);
/// Failed allocation caller frame chain (K434 object-site diagnostic).
const FAIL_BT_DEPTH: usize = 6;
static FAIL_BT: [AtomicUsize; FAIL_BT_DEPTH] = [
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
];

/// Failed allocation `(size, align, caller_return_addresses)`; size 0 when none.
pub fn fail_info() -> (usize, usize, usize, usize) {
    (
        FAIL_SIZE.load(Ordering::Acquire),
        FAIL_ALIGN.load(Ordering::Acquire),
        FAIL_RA0.load(Ordering::Acquire),
        FAIL_RA1.load(Ordering::Acquire),
    )
}

/// Caller return addresses captured when the last allocation failed.
pub fn fail_backtrace() -> [usize; FAIL_BT_DEPTH] {
    [
        FAIL_BT[0].load(Ordering::Acquire),
        FAIL_BT[1].load(Ordering::Acquire),
        FAIL_BT[2].load(Ordering::Acquire),
        FAIL_BT[3].load(Ordering::Acquire),
        FAIL_BT[4].load(Ordering::Acquire),
        FAIL_BT[5].load(Ordering::Acquire),
    ]
}

/// This call's return address and caller frame pointer, read only on the failure path.
#[cfg(target_arch = "x86_64")]
fn report_location() -> (usize, usize) {
    let mut ra0 = 0usize;
    let mut ra1 = 0usize;
    // SAFETY: the allocator is built with a frame pointer; `[rbp + 8]` is this call's return
    // address and `[rbp]` the caller's frame pointer. Both are register loads with no memory
    // side effects.
    unsafe {
        core::arch::asm!(
            "mov {}, [rbp + 8]",
            out(reg) ra0,
            options(nomem, nostack, preserves_flags)
        );
        core::arch::asm!(
            "mov {}, [rbp]",
            out(reg) ra1,
            options(nomem, nostack, preserves_flags)
        );
    }
    (ra0, ra1)
}

#[cfg(not(target_arch = "x86_64"))]
fn report_location() -> (usize, usize) {
    (0, 0)
}

fn record_fail(size: usize, align: usize) {
    let (ra0, ra1) = report_location();
    FAIL_SIZE.store(size, Ordering::Release);
    FAIL_ALIGN.store(align, Ordering::Release);
    FAIL_RA0.store(ra0, Ordering::Release);
    FAIL_RA1.store(ra1, Ordering::Release);
    #[cfg(target_arch = "x86_64")]
    {
        // `ra1` is the saved frame pointer of the allocation shim. Walk the caller chain so the
        // panic handler can name the object site that requested the failed size. The bounds keep
        // a corrupted frame from driving the walk into unmapped memory on the panic path.
        let mut frame = ra1;
        let mut depth = 0usize;
        while depth < FAIL_BT_DEPTH && frame != 0 {
            // SAFETY: frame is a kernel-stack frame pointer published by the compiler; the
            // monotonic bound below rejects an invalid next frame before it is dereferenced.
            let next = unsafe { core::ptr::read_volatile(frame as *const usize) };
            // SAFETY: [frame + 8] is the return address slot of the frame at `frame`.
            let ret = unsafe { core::ptr::read_volatile(frame.saturating_add(8) as *const usize) };
            if let Some(slot) = FAIL_BT.get(depth) {
                slot.store(ret, Ordering::Release);
            }
            if next <= frame || next.saturating_sub(frame) > 0x1_0000 {
                break;
            }
            frame = next;
            depth = depth.saturating_add(1);
        }
    }
}

#[cfg(target_arch = "aarch64")]
use raven_abi::layout::aarch64::{KERNEL_HEAP_BASE, KERNEL_HEAP_END};
#[cfg(target_arch = "x86_64")]
use raven_abi::layout::x86_64::{KERNEL_HEAP_BASE, KERNEL_HEAP_END};
use raven_kmem::{KmemGeneric, SIZE_CLASSES, class_align, classify};
use raven_vmem::VmemGeneric;

use crate::kprintln;
use crate::log::SpinMutex;
use crate::memory::paging;

/// Initial heap size.
const INITIAL_HEAP_SIZE: u64 = 4 * 1024 * 1024;
/// Growth step.
const GROW_SIZE: u64 = 1024 * 1024;
/// Last heap-growth failure: 0 none, 1 limit, 2 map, 3 import exhausted, 4 import no tags.
static GROW_FAIL: AtomicUsize = AtomicUsize::new(0);
/// Highest mapped heap size reached, in bytes.
static HEAP_HIGH_WATER: AtomicUsize = AtomicUsize::new(0);
/// Times the x86 diagnostic frame/return-address read ran in the allocation path.
static FAST_REPORT_READS: AtomicUsize = AtomicUsize::new(0);
/// Times `grow` was entered with the outer heap lock held.
static GROW_LOCKED: AtomicUsize = AtomicUsize::new(0);
/// Times `grow` ran.
static GROW_CALLS: AtomicUsize = AtomicUsize::new(0);
/// Serializes growth without holding the outer heap lock across the mapping.
static GROW_LOCK: Mutex<()> = Mutex::new(());
/// Failed frees and the layout of the last rejected block (K434 diagnostic).
static FREE_FAILS: AtomicUsize = AtomicUsize::new(0);
static FREE_FAIL_SIZE: AtomicUsize = AtomicUsize::new(0);
static FREE_FAIL_ALIGN: AtomicUsize = AtomicUsize::new(0);
static FREE_FAIL_PTR: AtomicUsize = AtomicUsize::new(0);
/// Selftest-only allocation counting window for post-mutation ownership assertions.
static TEST_ALLOC_COUNTING: AtomicBool = AtomicBool::new(false);
static TEST_ALLOC_TARGET_CPU: AtomicUsize = AtomicUsize::new(usize::MAX);
static TEST_ALLOC_COUNT: AtomicU64 = AtomicU64::new(0);
/// Selftest-only no-spare-allocation mode for the heap-growth rejection regression.
static TEST_NO_SPARE_ALLOCATION_CPU: AtomicUsize = AtomicUsize::new(usize::MAX);
static TEST_NO_SPARE_ALLOCATION_ATTEMPTS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn test_arm_allocation_count() {
    TEST_ALLOC_COUNT.store(0, Ordering::Release);
    TEST_ALLOC_TARGET_CPU.store(crate::sched::smp::percpu::this_cpu(), Ordering::Release);
    TEST_ALLOC_COUNTING.store(true, Ordering::Release);
}

pub(crate) fn test_disarm_allocation_count() -> u64 {
    TEST_ALLOC_COUNTING.store(false, Ordering::Release);
    TEST_ALLOC_COUNT.load(Ordering::Acquire)
}

/// Selftest: make every heap allocation attempt on this CPU fail without consulting the
/// magazines, arena or growth path, and count the attempts.
pub(crate) fn test_arm_no_spare_allocation() {
    TEST_NO_SPARE_ALLOCATION_ATTEMPTS.store(0, Ordering::Release);
    TEST_NO_SPARE_ALLOCATION_CPU.store(crate::sched::smp::percpu::this_cpu(), Ordering::Release);
}

pub(crate) fn test_disarm_no_spare_allocation() -> u64 {
    TEST_NO_SPARE_ALLOCATION_CPU.store(usize::MAX, Ordering::Release);
    TEST_NO_SPARE_ALLOCATION_ATTEMPTS.load(Ordering::Acquire)
}

fn test_no_spare_allocation() -> bool {
    TEST_NO_SPARE_ALLOCATION_CPU.load(Ordering::Acquire) == crate::sched::smp::percpu::this_cpu()
}

/// Run a heap-growth-path selftest under the real growth lock and the allocation-free rejection
/// policy used while the heap is being mapped.
pub(crate) fn test_with_growth_lock<R>(operation: impl FnOnce() -> R) -> R {
    let _growth = GROW_LOCK.lock();
    let _scope = crate::memory::table_retire::allocation_free_rejections();
    operation()
}
/// The MMIO bump window starts here inside the heap region.
pub const MMIO_WINDOW_OFFSET: u64 = 0x1000_0000_0000;
/// Heap growth stops before the MMIO window.
const HEAP_LIMIT: u64 = KERNEL_HEAP_BASE.saturating_add(MMIO_WINDOW_OFFSET);

/// Boundary tags in the arena (roughly two per 4 KiB slab, so this bounds the total heap).
const TAGS: usize = 8192;
/// Slabs per size class (bounds the live objects each class can serve).
const MAX_SLABS: usize = 256;

struct State {
    heap: KmemGeneric<MAX_SLABS, TAGS>,
    mapped: u64,
}

static HEAP: Mutex<Option<State>> = Mutex::new(None);

/// Objects one CPU's object magazine keeps per size class.
const OBJECT_ROUNDS: usize = 16;
/// One magazine per general size class per CPU.
const OBJECT_CLASSES: usize = SIZE_CLASSES.len();
/// Per-CPU object magazines: one per possible CPU.
const NCPUS: usize = crate::sched::smp::MAX_CPUS;

/// A per-CPU cache of objects returned to their size class.
///
/// A warmed small object is popped from this magazine without the central `HEAP` lock; only a
/// class overflow drains a bounded batch back to the allocator (FreeBSD
/// `uma_zalloc_arg`/`cache_alloc_item`/`cache_free`). Each class has its own bounded list because
/// an object from one class must not be handed out for another.
struct ObjectCache {
    objects: [[u64; OBJECT_ROUNDS]; OBJECT_CLASSES],
    len: [usize; OBJECT_CLASSES],
    hits: u64,
    misses: u64,
    frees: u64,
    drains: u64,
}

impl ObjectCache {
    const fn new() -> Self {
        Self {
            objects: [[0; OBJECT_ROUNDS]; OBJECT_CLASSES],
            len: [0; OBJECT_CLASSES],
            hits: 0,
            misses: 0,
            frees: 0,
            drains: 0,
        }
    }

    fn pop(&mut self, class: usize) -> Option<u64> {
        let length = self.len.get(class).copied()?;
        if length == 0 {
            return None;
        }
        let index = length.saturating_sub(1);
        let address = self.objects.get(class)?.get(index).copied()?;
        if let Some(slot) = self.len.get_mut(class) {
            *slot = index;
        }
        Some(address)
    }

    fn push(&mut self, class: usize, address: u64) -> bool {
        let length = self.len.get(class).copied().unwrap_or(OBJECT_ROUNDS);
        if length >= OBJECT_ROUNDS {
            return false;
        }
        let Some(slot) = self
            .objects
            .get_mut(class)
            .and_then(|list| list.get_mut(length))
        else {
            return false;
        };
        *slot = address;
        if let Some(counter) = self.len.get_mut(class) {
            *counter = length.saturating_add(1);
        }
        true
    }

    fn stranded(&self) -> usize {
        self.len.iter().sum()
    }
}

/// Object magazines, one per possible CPU. Interrupts are not disabled, matching the frame
/// magazine: every access is the current CPU's own list under its own spin lock.
static OBJECTS: [SpinMutex<ObjectCache>; NCPUS] =
    [const { SpinMutex::new(ObjectCache::new()) }; NCPUS];

/// Snapshot of one CPU's object magazine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ObjectCacheStats {
    /// Objects served by the local magazine without the central heap lock.
    pub hits: u64,
    /// Objects that had to fall back to the central heap lock.
    pub misses: u64,
    /// Objects pushed into the local magazine.
    pub frees: u64,
    /// Times a class overflow drained a bounded batch to the central allocator.
    pub drains: u64,
    /// Objects currently held in the magazine.
    pub stranded: usize,
}

/// Drain every object in `cache` back to the central allocator under one `HEAP` acquisition.
fn drain_objects(cache: &mut ObjectCache) -> usize {
    let mut moved = 0usize;
    {
        let mut guard = HEAP.lock();
        let Some(state) = guard.as_mut() else {
            return 0;
        };
        for class in 0..OBJECT_CLASSES {
            let Some(&size) = SIZE_CLASSES.get(class) else {
                continue;
            };
            let align = class_align(size);
            while let Some(address) = cache.pop(class) {
                if state.heap.free(address, size, align).is_ok() {
                    moved = moved.saturating_add(1);
                } else {
                    FREE_FAILS.fetch_add(1, Ordering::AcqRel);
                    FREE_FAIL_SIZE.store(size, Ordering::Release);
                    FREE_FAIL_ALIGN.store(align, Ordering::Release);
                    FREE_FAIL_PTR.store(address as usize, Ordering::Release);
                }
            }
        }
    }
    cache.drains = cache.drains.saturating_add(1);
    moved
}

/// Try to serve `layout` from the current CPU's object magazine.
fn object_alloc(layout: Layout) -> Option<*mut u8> {
    let class = classify(layout.size(), layout.align())?;
    let cpu = crate::sched::smp::percpu::this_cpu();
    let magazine = OBJECTS.get(cpu)?;
    let mut cache = magazine.lock();
    match cache.pop(class) {
        Some(address) => {
            cache.hits = cache.hits.saturating_add(1);
            Some(address as *mut u8)
        }
        None => {
            cache.misses = cache.misses.saturating_add(1);
            None
        }
    }
}

/// Return a class-sized object to the current CPU's magazine, draining the class on overflow.
fn object_free(pointer: usize, layout: Layout) -> bool {
    let Some(class) = classify(layout.size(), layout.align()) else {
        return false;
    };
    let cpu = crate::sched::smp::percpu::this_cpu();
    let Some(magazine) = OBJECTS.get(cpu) else {
        return false;
    };
    let mut cache = magazine.lock();
    if !cache.push(class, pointer as u64) {
        drain_objects(&mut cache);
        if !cache.push(class, pointer as u64) {
            return false;
        }
    }
    cache.frees = cache.frees.saturating_add(1);
    true
}

/// Snapshot the object magazine of one CPU.
pub fn object_cpu_stats(cpu: usize) -> Option<ObjectCacheStats> {
    let magazine = OBJECTS.get(cpu)?;
    let cache = magazine.lock();
    Some(ObjectCacheStats {
        hits: cache.hits,
        misses: cache.misses,
        frees: cache.frees,
        drains: cache.drains,
        stranded: cache.stranded(),
    })
}

/// Return every stranded object to the central allocator, returning how many moved.
///
/// This is the pressure path: a bounded per-class drain that leaves the magazines empty.
pub fn drain_object_cache() -> usize {
    let mut moved = 0usize;
    for magazine in &OBJECTS {
        let mut cache = magazine.lock();
        if cache.stranded() == 0 {
            continue;
        }
        moved = moved.saturating_add(drain_objects(&mut cache));
    }
    moved
}

/// Cycles from the boot-stable counter, used only to measure the growth tail.
#[cfg(target_arch = "x86_64")]
fn read_cycles() -> u64 {
    // SAFETY: RDTSC is readable at ring 0 and has no memory operand.
    unsafe { core::arch::x86_64::_rdtsc() }
}

#[cfg(target_arch = "aarch64")]
fn read_cycles() -> u64 {
    let value: u64;
    // SAFETY: CNTPCT_EL0 is readable at EL1; ISB orders the read against prior table writes.
    unsafe {
        core::arch::asm!("isb", "mrs {}, cntpct_el0", out(reg) value,
            options(nomem, nostack, preserves_flags));
    }
    value
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn read_cycles() -> u64 {
    0
}

/// The global kernel allocator.
pub struct Allocator;

#[global_allocator]
static GLOBAL: Allocator = Allocator;

/// Try the mapped heap once without waiting for its lock or growing it.
#[cfg(feature = "boot-modules")]
pub(crate) fn try_alloc_zeroed(layout: Layout) -> Option<*mut u8> {
    if crate::process::exec::refuse_allocation() {
        return None;
    }
    let address = HEAP
        .try_lock()?
        .as_mut()?
        .heap
        .alloc(layout.size(), layout.align())
        .ok()?;
    let pointer = address as *mut u8;
    // SAFETY: this allocation is exclusive to the caller. The heap lock has been released.
    unsafe { pointer.write_bytes(0, layout.size()) };
    Some(pointer)
}

/// Map the initial heap and install the allocator.
pub fn init() -> Result<(), paging::PagingError> {
    if HEAP.lock().is_some() {
        return Ok(());
    }
    paging::map_heap_range(0, INITIAL_HEAP_SIZE)?;
    // The arena and the size-class allocator hold only inline storage, so construction cannot
    // fail for the valid, non-empty kernel heap range.
    let arena = VmemGeneric::<TAGS>::new(KERNEL_HEAP_BASE, INITIAL_HEAP_SIZE)
        .expect("kernel heap range is valid");
    let heap = KmemGeneric::new(arena).expect("kmem construction is infallible");
    *HEAP.lock() = Some(State {
        heap,
        mapped: INITIAL_HEAP_SIZE,
    });
    HEAP_HIGH_WATER.fetch_max(INITIAL_HEAP_SIZE as usize, Ordering::AcqRel);
    kprintln!("heap: {} KiB", INITIAL_HEAP_SIZE >> 10);
    let (calls, frames, wait, hold) = crate::memory::frame::batch_stats();
    let mapping = raven_rmm::mapping_stats();
    crate::kdebug!(
        "heap-batch: mapped={} high-water={} calls={} frames={} lock-wait={} lock-hold={} \
         fresh={} single={} protect={} remove={} page-flush={} range-flush={}",
        INITIAL_HEAP_SIZE,
        high_water(),
        calls,
        frames,
        wait,
        hold,
        mapping.fresh_leaves,
        mapping.single_leaves,
        mapping.protected_leaves,
        mapping.removed_leaves,
        mapping.page_invalidations,
        mapping.range_invalidations,
    );
    if trace_s917() {
        // Deterministic kernel-heap growth and small-object churn for the S917 qtest. The guest
        // cannot force a kernel allocation large enough otherwise; this runs only when the
        // diagnostic token is on the command line.
        selftest();
        let (fast_reads, grow_locked, grow_calls) = s917_stats();
        kprintln!(
            "s917: heap-growth ok grow-calls={} outer-locked={} fast-reads={}",
            grow_calls,
            grow_locked,
            fast_reads
        );
    }
    Ok(())
}

/// Highest mapped heap size in bytes.
pub fn high_water() -> usize {
    HEAP_HIGH_WATER.load(Ordering::Acquire)
}

/// Heap statistics as `(used, free)` bytes at the arena level.
pub fn stats() -> (usize, usize) {
    let guard = HEAP.lock();
    match guard.as_ref() {
        Some(state) => (
            state.heap.arena().total_allocated() as usize,
            state.heap.arena().total_free() as usize,
        ),
        None => (0, 0),
    }
}

/// Statistics for one general size-class slot (S36b diagnostic).
pub fn class_stats(index: usize) -> Option<raven_kmem::CacheStats> {
    let guard = HEAP.lock();
    guard.as_ref()?.heap.general_stats(index)
}

/// Last heap-growth failure reason code.
pub fn grow_fail() -> usize {
    GROW_FAIL.load(Ordering::Acquire)
}

/// S917 growth and diagnostic-read counters `(fast_reads, grow_locked, grow_calls)`.
pub fn s917_stats() -> (usize, usize, usize) {
    (
        FAST_REPORT_READS.load(Ordering::Acquire),
        GROW_LOCKED.load(Ordering::Acquire),
        GROW_CALLS.load(Ordering::Acquire),
    )
}

/// True when the S917 heap/frame diagnostics are enabled.
fn trace_s917() -> bool {
    static STATE: AtomicUsize = AtomicUsize::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let enabled = crate::memory::paging::cmdline()
                .split_ascii_whitespace()
                .any(|token| token == "s917-heapcheck");
            STATE.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
            enabled
        }
    }
}

/// Global kmem counters `(alloc_fail, large_live, in_use_objects)`.
pub fn kmem_counters() -> Option<(u64, u64, u64)> {
    let guard = HEAP.lock();
    let stats = guard.as_ref()?.heap.stats();
    Some((
        stats.alloc_fail,
        stats.large_live,
        u64::try_from(stats.in_use).unwrap_or(0),
    ))
}

/// Failed frees `(count, last_size, last_align, last_pointer)`.
pub fn free_fail_info() -> (usize, usize, usize, usize) {
    (
        FREE_FAILS.load(Ordering::Acquire),
        FREE_FAIL_SIZE.load(Ordering::Acquire),
        FREE_FAIL_ALIGN.load(Ordering::Acquire),
        FREE_FAIL_PTR.load(Ordering::Acquire),
    )
}

/// Allocated-segment histogram by size: `<=1K, <=2K, <=4K, <=8K, <=16K, <=64K, <=1M, >1M`.
pub fn segment_histogram() -> Option<([u64; 8], [u64; 8])> {
    let guard = HEAP.lock();
    let arena = guard.as_ref()?.heap.arena();
    let mut counts = [0u64; 8];
    let mut bytes = [0u64; 8];
    for segment in arena.segments().filter(|segment| !segment.is_free()) {
        let size = segment.size();
        let index = if size <= 1024 {
            0
        } else if size <= 2048 {
            1
        } else if size <= 4096 {
            2
        } else if size <= 8192 {
            3
        } else if size <= 16 * 1024 {
            4
        } else if size <= 64 * 1024 {
            5
        } else if size <= 1024 * 1024 {
            6
        } else {
            7
        };
        if let Some(slot) = counts.get_mut(index) {
            *slot = slot.saturating_add(1);
        }
        if let Some(slot) = bytes.get_mut(index) {
            *slot = slot.saturating_add(size);
        }
    }
    Some((counts, bytes))
}

/// Arena counters `(spans, free_bytes, largest_free, alloc_fail, used_bytes)`.
pub fn arena_stats() -> Option<(usize, u64, u64, u64, u64)> {
    let guard = HEAP.lock();
    let stats = guard.as_ref()?.heap.arena().stats();
    Some((
        stats.spans,
        stats.free_bytes,
        stats.largest_free,
        stats.alloc_fail,
        stats.used_bytes,
    ))
}

/// True when the S929 cache probe is enabled.
fn trace_s929() -> bool {
    static STATE: AtomicUsize = AtomicUsize::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let enabled = crate::memory::paging::cmdline()
                .split_ascii_whitespace()
                .any(|token| token == "s929-heapcache");
            STATE.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
            enabled
        }
    }
}

/// Objects warmed on CPU 0 and freed on CPU 1 by the cache probe.
const PROBE_WARM: usize = 16;
/// Objects churned to force the bounded magazine drain.
const PROBE_PRESSURE: usize = 33;

/// Results shared by the probe threads. Only the boot processor prints them.
struct ProbeResults {
    stage: AtomicU32,
    failed: AtomicU32,
    warmed: AtomicU32,
    cross_freed: AtomicU32,
    realloc_hits: AtomicU32,
    realloc_misses: AtomicU32,
    press_drains: AtomicU32,
    press_stranded: AtomicU32,
    drained: AtomicU32,
    drain_left: AtomicU32,
    frame_batch: AtomicU32,
    frame_batch_local: AtomicU32,
    frame_batch_global: AtomicU32,
    frame_batch_zeroed: AtomicU32,
    frame_contiguous_ok: AtomicU32,
    frame_stranded_before: AtomicU32,
    frame_drained: AtomicU32,
    frame_stranded_after: AtomicU32,
    frame_freed: AtomicU32,
}

impl ProbeResults {
    const fn new() -> Self {
        Self {
            stage: AtomicU32::new(0),
            failed: AtomicU32::new(0),
            warmed: AtomicU32::new(0),
            cross_freed: AtomicU32::new(0),
            realloc_hits: AtomicU32::new(0),
            realloc_misses: AtomicU32::new(0),
            press_drains: AtomicU32::new(0),
            press_stranded: AtomicU32::new(0),
            drained: AtomicU32::new(0),
            drain_left: AtomicU32::new(0),
            frame_batch: AtomicU32::new(0),
            frame_batch_local: AtomicU32::new(0),
            frame_batch_global: AtomicU32::new(0),
            frame_batch_zeroed: AtomicU32::new(0),
            frame_contiguous_ok: AtomicU32::new(0),
            frame_stranded_before: AtomicU32::new(0),
            frame_drained: AtomicU32::new(0),
            frame_stranded_after: AtomicU32::new(0),
            frame_freed: AtomicU32::new(0),
        }
    }
}

static PROBE: ProbeResults = ProbeResults::new();
/// Pointers warmed on CPU 0 and freed by CPU 1.
static PROBE_POINTERS: [AtomicUsize; PROBE_WARM] = [const { AtomicUsize::new(0) }; PROBE_WARM];

/// The probe object layout: one 64-byte size class, naturally aligned.
fn probe_layout() -> Option<Layout> {
    Layout::from_size_align(64, 8).ok()
}

/// Reserve object pointers from the allocator used by the probe.
fn probe_alloc(layout: Layout) -> usize {
    // SAFETY: `layout` is the fixed, valid probe layout and the returned pointer is null-checked
    // by the caller before use.
    unsafe { alloc::alloc::alloc(layout) as usize }
}

/// Release one object pointer owned by the probe.
fn probe_dealloc(address: usize, layout: Layout) {
    if address == 0 {
        return;
    }
    // SAFETY: `address` came from `probe_alloc` with this exact layout and is released once.
    unsafe {
        alloc::alloc::dealloc(address as *mut u8, layout);
    }
}

/// Start the two-CPU cache probe and enter the scheduler.
fn run_cache_probe() -> ! {
    let cpus = crate::sched::smp::online_cpus();
    if cpus < 2 {
        kprintln!("s929: cache failed cpus={cpus} needs-smp-2");
        crate::boot::exit_qemu(0x11);
    }
    if crate::sched::spawn_kernel_on(0, "s929-object-warm", probe_warm).is_err()
        || crate::sched::spawn_kernel_on(1, "s929-object-cross", probe_cross).is_err()
        || crate::sched::spawn_kernel("s929-cache-monitor", probe_monitor).is_err()
    {
        kprintln!("s929: cache failed spawn");
        crate::boot::exit_qemu(0x11);
    }
    crate::sched::start()
}

/// Warm one object cache on CPU 0 and hand the objects to CPU 1.
fn probe_warm() {
    let Some(layout) = probe_layout() else {
        PROBE.failed.store(1, Ordering::Release);
        PROBE.stage.store(1, Ordering::Release);
        while PROBE.stage.load(Ordering::Acquire) != 2 {
            crate::sched::yield_now();
        }
        crate::sched::exit_thread(0)
    };
    let mut index = 0usize;
    while index < PROBE_WARM {
        let address = probe_alloc(layout);
        if address == 0 {
            PROBE.failed.store(1, Ordering::Release);
            break;
        }
        if let Some(slot) = PROBE_POINTERS.get(index) {
            slot.store(address, Ordering::Release);
        }
        index = index.saturating_add(1);
    }
    PROBE.warmed.store(index as u32, Ordering::Release);
    PROBE.stage.store(1, Ordering::Release);
    while PROBE.stage.load(Ordering::Acquire) != 2 {
        crate::sched::yield_now();
    }
    crate::sched::exit_thread(0)
}

/// Free CPU 0's objects on CPU 1, reallocate them, drain the magazine and probe the frame cache.
fn probe_cross() {
    let Some(layout) = probe_layout() else {
        PROBE.failed.store(1, Ordering::Release);
        PROBE.stage.store(2, Ordering::Release);
        crate::sched::exit_thread(0)
    };
    while PROBE.stage.load(Ordering::Acquire) == 0 {
        crate::sched::yield_now();
    }
    if PROBE.stage.load(Ordering::Acquire) != 1 {
        PROBE.failed.store(1, Ordering::Release);
        PROBE.stage.store(2, Ordering::Release);
        crate::sched::exit_thread(0)
    }

    // Keep this CPU for the whole sequence so the per-CPU magazine is unambiguous.
    crate::sched::smp::percpu::preempt_inc();

    let before_free = object_cpu_stats(1).unwrap_or_default();
    let mut index = 0usize;
    while index < PROBE_WARM {
        if let Some(slot) = PROBE_POINTERS.get(index) {
            probe_dealloc(slot.load(Ordering::Acquire), layout);
        }
        index = index.saturating_add(1);
    }
    let after_free = object_cpu_stats(1).unwrap_or_default();
    PROBE.cross_freed.store(
        u32::try_from(after_free.frees.saturating_sub(before_free.frees)).unwrap_or(0),
        Ordering::Release,
    );

    let before_realloc = after_free;
    let mut reallocated = [0usize; PROBE_WARM];
    index = 0;
    while index < PROBE_WARM {
        let address = probe_alloc(layout);
        if address == 0 {
            PROBE.failed.store(1, Ordering::Release);
            break;
        }
        if let Some(slot) = reallocated.get_mut(index) {
            *slot = address;
        }
        index = index.saturating_add(1);
    }
    let after_realloc = object_cpu_stats(1).unwrap_or_default();
    PROBE.realloc_hits.store(
        u32::try_from(after_realloc.hits.saturating_sub(before_realloc.hits)).unwrap_or(0),
        Ordering::Release,
    );
    PROBE.realloc_misses.store(
        u32::try_from(after_realloc.misses.saturating_sub(before_realloc.misses)).unwrap_or(0),
        Ordering::Release,
    );

    // Every reallocated pointer must be one of the freed objects and each must appear once.
    let mut index = 0usize;
    while index < PROBE_WARM {
        let address = reallocated.get(index).copied().unwrap_or(0);
        let mut found = false;
        let mut probe_index = 0usize;
        while probe_index < PROBE_WARM {
            if let Some(slot) = PROBE_POINTERS.get(probe_index)
                && slot.load(Ordering::Acquire) == address
            {
                found = true;
            }
            probe_index = probe_index.saturating_add(1);
        }
        let mut earlier = 0usize;
        while earlier < index {
            if reallocated.get(earlier).copied() == Some(address) {
                found = false;
            }
            earlier = earlier.saturating_add(1);
        }
        if !found {
            PROBE.failed.store(1, Ordering::Release);
        }
        index = index.saturating_add(1);
    }

    // Drive the class over its bound so the overflow path drains a bounded batch.
    let before_pressure = object_cpu_stats(1).unwrap_or_default();
    let mut pressure = [0usize; PROBE_PRESSURE];
    index = 0;
    while index < PROBE_PRESSURE {
        let address = probe_alloc(layout);
        if address == 0 {
            PROBE.failed.store(1, Ordering::Release);
            break;
        }
        if let Some(slot) = pressure.get_mut(index) {
            *slot = address;
        }
        index = index.saturating_add(1);
    }
    let mut freed = 0usize;
    while freed < index {
        if let Some(slot) = pressure.get(freed) {
            probe_dealloc(*slot, layout);
        }
        freed = freed.saturating_add(1);
    }
    let after_pressure = object_cpu_stats(1).unwrap_or_default();
    PROBE.press_drains.store(
        u32::try_from(after_pressure.drains.saturating_sub(before_pressure.drains)).unwrap_or(0),
        Ordering::Release,
    );
    PROBE.press_stranded.store(
        u32::try_from(after_pressure.stranded).unwrap_or(0),
        Ordering::Release,
    );

    // Release the reallocated objects and prove the explicit drain empties the magazine.
    index = 0;
    while index < PROBE_WARM {
        probe_dealloc(reallocated.get(index).copied().unwrap_or(0), layout);
        index = index.saturating_add(1);
    }
    let drained = drain_object_cache();
    let after_drain = object_cpu_stats(1).unwrap_or_default();
    PROBE.drained.store(
        u32::try_from(drained).unwrap_or(u32::MAX),
        Ordering::Release,
    );
    PROBE.drain_left.store(
        u32::try_from(after_drain.stranded).unwrap_or(0),
        Ordering::Release,
    );

    let frame = crate::memory::frame::cache_probe();
    PROBE.frame_batch.store(
        u32::try_from(frame.batch_frames).unwrap_or(0),
        Ordering::Release,
    );
    PROBE.frame_batch_local.store(
        u32::try_from(frame.batch_local).unwrap_or(0),
        Ordering::Release,
    );
    PROBE.frame_batch_global.store(
        u32::try_from(frame.batch_global).unwrap_or(0),
        Ordering::Release,
    );
    PROBE
        .frame_batch_zeroed
        .store(u32::from(frame.batch_zeroed), Ordering::Release);
    PROBE
        .frame_contiguous_ok
        .store(u32::from(frame.contiguous_ok), Ordering::Release);
    PROBE.frame_stranded_before.store(
        u32::try_from(frame.stranded_before).unwrap_or(0),
        Ordering::Release,
    );
    PROBE.frame_drained.store(
        u32::try_from(frame.drained).unwrap_or(u32::MAX),
        Ordering::Release,
    );
    PROBE.frame_stranded_after.store(
        u32::try_from(frame.stranded_after).unwrap_or(0),
        Ordering::Release,
    );
    PROBE
        .frame_freed
        .store(u32::try_from(frame.freed).unwrap_or(0), Ordering::Release);

    crate::sched::smp::percpu::preempt_dec();
    PROBE.stage.store(2, Ordering::Release);
    crate::sched::exit_thread(0)
}

/// Print and validate the cache probe results on the boot processor.
fn probe_monitor() {
    let start = crate::time::now_ns();
    while PROBE.stage.load(Ordering::Acquire) != 2 {
        if crate::time::now_ns().saturating_sub(start) > 20_000_000_000 {
            PROBE.failed.store(1, Ordering::Release);
            break;
        }
        crate::sched::sleep::sleep_ns(1_000_000);
    }
    let failed =
        PROBE.failed.load(Ordering::Acquire) != 0 || PROBE.stage.load(Ordering::Acquire) != 2;
    kprintln!(
        "s929: object warm={} cross-free={} realloc-hits={} realloc-misses={}",
        PROBE.warmed.load(Ordering::Acquire),
        PROBE.cross_freed.load(Ordering::Acquire),
        PROBE.realloc_hits.load(Ordering::Acquire),
        PROBE.realloc_misses.load(Ordering::Acquire),
    );
    kprintln!(
        "s929: object pressure drains={} stranded={}",
        PROBE.press_drains.load(Ordering::Acquire),
        PROBE.press_stranded.load(Ordering::Acquire),
    );
    kprintln!(
        "s929: object drain drained={} stranded={}",
        PROBE.drained.load(Ordering::Acquire),
        PROBE.drain_left.load(Ordering::Acquire),
    );
    kprintln!(
        "s929: frame batch frames={} local={} global={} zeroed={}",
        PROBE.frame_batch.load(Ordering::Acquire),
        PROBE.frame_batch_local.load(Ordering::Acquire),
        PROBE.frame_batch_global.load(Ordering::Acquire),
        PROBE.frame_batch_zeroed.load(Ordering::Acquire),
    );
    kprintln!(
        "s929: frame contiguous ok={} stranded-before={} drained={} stranded-after={} freed={}",
        PROBE.frame_contiguous_ok.load(Ordering::Acquire),
        PROBE.frame_stranded_before.load(Ordering::Acquire),
        PROBE.frame_drained.load(Ordering::Acquire),
        PROBE.frame_stranded_after.load(Ordering::Acquire),
        PROBE.frame_freed.load(Ordering::Acquire),
    );
    if failed {
        kprintln!("s929: cache failed");
        crate::boot::exit_qemu(0x11);
    }
    kprintln!("s929: cache ok");
    crate::boot::exit_qemu(0x10);
}

/// Run the `selftest=heap` workload.
pub fn selftest() {
    if trace_s929() {
        run_cache_probe();
    }
    {
        let boxes: alloc::vec::Vec<alloc::boxed::Box<[u8; 4096]>> = (0..200)
            .map(|_| alloc::boxed::Box::new([0u8; 4096]))
            .collect();
        drop(boxes);

        let vector: alloc::vec::Vec<u8> = alloc::vec![0u8; 8 * 1024 * 1024];
        drop(vector);

        let mut map: alloc::collections::BTreeMap<u64, u64> = alloc::collections::BTreeMap::new();
        for value in 0..10_000u64 {
            map.insert(value, value.wrapping_mul(3));
        }
        drop(map);
    }
    let (used, free) = stats();
    kprintln!("selftest: heap ok used={} free={}", used, free);
}

/// Result of one growth attempt.
enum GrowOutcome {
    /// The retried allocation succeeded at this address after a growth.
    Allocated(u64),
    /// The increment was imported; the allocator should retry the request.
    Grew,
    /// The range could not be mapped or imported.
    Failed,
}

/// Grow the heap by [`GROW_SIZE`] with the outer heap lock released across the mapping and log.
///
/// `GROW_LOCK` serializes the growth tail so concurrent allocators map one increment at a time;
/// the outer heap lock only covers the state reads, the arena import and the final allocation.
fn grow(size: usize, align: usize) -> GrowOutcome {
    GROW_CALLS.fetch_add(1, Ordering::AcqRel);
    if HEAP.is_locked() {
        GROW_LOCKED.fetch_add(1, Ordering::AcqRel);
    }
    let wait_start = read_cycles();
    let _growth = GROW_LOCK.lock();
    let wait_cycles = read_cycles().saturating_sub(wait_start);

    // Another allocator may have grown the heap while this one waited for the growth lock.
    {
        let mut guard = HEAP.lock();
        let Some(state) = guard.as_mut() else {
            return GrowOutcome::Failed;
        };
        if let Ok(address) = state.heap.alloc(size, align) {
            return GrowOutcome::Allocated(address);
        }
    }

    let offset = {
        let guard = HEAP.lock();
        let Some(state) = guard.as_ref() else {
            return GrowOutcome::Failed;
        };
        state.mapped
    };
    let Some(next) = offset.checked_add(GROW_SIZE) else {
        GROW_FAIL.store(1, Ordering::Release);
        return GrowOutcome::Failed;
    };
    if KERNEL_HEAP_BASE.saturating_add(next) > HEAP_LIMIT {
        GROW_FAIL.store(1, Ordering::Release);
        return GrowOutcome::Failed;
    }
    let map_start = read_cycles();
    if paging::map_heap_range(offset, GROW_SIZE).is_err() {
        GROW_FAIL.store(2, Ordering::Release);
        return GrowOutcome::Failed;
    }
    let map_cycles = read_cycles().saturating_sub(map_start);

    let import = {
        let mut guard = HEAP.lock();
        let Some(state) = guard.as_mut() else {
            drop(guard);
            let _ = paging::unmap_heap_range(offset, GROW_SIZE);
            return GrowOutcome::Failed;
        };
        state
            .heap
            .arena_mut()
            .import(KERNEL_HEAP_BASE.saturating_add(offset), GROW_SIZE)
    };
    if let Err(error) = import {
        // The range is already mapped. Return it before reporting the failure so a later growth
        // attempt can map the same offset again instead of failing with AlreadyMapped.
        let _ = paging::unmap_heap_range(offset, GROW_SIZE);
        GROW_FAIL.store(
            if error == raven_vmem::VmemError::NoTags {
                4
            } else {
                3
            },
            Ordering::Release,
        );
        return GrowOutcome::Failed;
    }

    let address = {
        let mut guard = HEAP.lock();
        let Some(state) = guard.as_mut() else {
            return GrowOutcome::Failed;
        };
        state.mapped = next;
        state.heap.alloc(size, align).ok()
    };
    HEAP_HIGH_WATER.fetch_max(next as usize, Ordering::AcqRel);
    GROW_FAIL.store(0, Ordering::Release);
    let high_water = high_water();
    let (calls, frames, wait, hold) = crate::memory::frame::batch_stats();
    crate::kdebug!(
        "heap-grow: mapped={next} high-water={high_water} calls={calls} frames={frames} \
         lock-wait={wait} lock-hold={hold}"
    );
    if trace_s917() {
        let (fast_reads, grow_locked, grow_calls) = s917_stats();
        kprintln!(
            "s917: grow outer-locked={} fast-reads={} grow-calls={} map-cycles={} wait-cycles={}",
            grow_locked,
            fast_reads,
            grow_calls,
            map_cycles,
            wait_cycles
        );
    }
    match address {
        Some(address) => GrowOutcome::Allocated(address),
        None => GrowOutcome::Grew,
    }
}

// SAFETY: `alloc` returns null on failure and only hands out memory from the locked allocator;
// `dealloc` returns exactly pointers produced by `alloc` to the same allocator. All access to the
// non-Sync allocator is serialized by the spin mutex, and the allocator's own metadata is inline,
// so no allocation re-enters this lock.
/// Allocate through the central allocator, growing the heap on exhaustion.
unsafe fn central_alloc(layout: Layout) -> *mut u8 {
    loop {
        {
            let mut guard = HEAP.lock();
            let Some(state) = guard.as_mut() else {
                drop(guard);
                record_fail(layout.size(), layout.align());
                return ptr::null_mut();
            };
            if let Ok(address) = state.heap.alloc(layout.size(), layout.align()) {
                return address as *mut u8;
            }
        }
        match grow(layout.size(), layout.align()) {
            GrowOutcome::Allocated(address) => return address as *mut u8,

            GrowOutcome::Grew => continue,
            GrowOutcome::Failed => {
                record_fail(layout.size(), layout.align());
                return ptr::null_mut();
            }
        }
    }
}

/// Release through the central allocator.
unsafe fn central_dealloc(pointer: *mut u8, layout: Layout) {
    let mut guard = HEAP.lock();
    if let Some(state) = guard.as_mut()
        && state
            .heap
            .free(pointer as usize as u64, layout.size(), layout.align())
            .is_err()
    {
        FREE_FAILS.fetch_add(1, Ordering::AcqRel);
        FREE_FAIL_SIZE.store(layout.size(), Ordering::Release);
        FREE_FAIL_ALIGN.store(layout.align(), Ordering::Release);
        FREE_FAIL_PTR.store(pointer as usize, Ordering::Release);
    }
}

// SAFETY: `alloc` returns null on failure and only hands out memory from the locked allocator or
// the current CPU's own magazine; `dealloc` returns exactly pointers produced by `alloc` to the
// same allocator. All central access is serialized by the spin mutex, the magazine is per-CPU and
// serialized by its own lock, and the allocator's own metadata is inline, so no allocation
// re-enters this lock.
unsafe impl GlobalAlloc for Allocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if TEST_ALLOC_COUNTING.load(Ordering::Acquire)
            && layout.size() != 0
            && TEST_ALLOC_TARGET_CPU.load(Ordering::Acquire)
                == crate::sched::smp::percpu::this_cpu()
        {
            TEST_ALLOC_COUNT.fetch_add(1, Ordering::AcqRel);
        }
        if crate::process::exec::refuse_allocation() {
            return core::ptr::null_mut();
        }
        if layout.size() == 0 {
            // A zero-size allocation still needs a non-null, aligned address, and the success
            // path performs no diagnostic frame read.
            return layout.align() as *mut u8;
        }
        if test_no_spare_allocation() {
            TEST_NO_SPARE_ALLOCATION_ATTEMPTS.fetch_add(1, Ordering::AcqRel);
            return core::ptr::null_mut();
        }
        if let Some(pointer) = object_alloc(layout) {
            return pointer;
        }
        // SAFETY: the trait contract is upheld by `central_alloc` and the caller's layout.
        unsafe { central_alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        if pointer.is_null() || layout.size() == 0 {
            return;
        }
        if object_free(pointer as usize, layout) {
            return;
        }
        // SAFETY: `pointer` came from this allocator with the same layout.
        unsafe { central_dealloc(pointer, layout) }
    }
}

const _: () = {
    assert!(INITIAL_HEAP_SIZE == 4 * 1024 * 1024);
    assert!(GROW_SIZE == 1024 * 1024);
    assert!(MMIO_WINDOW_OFFSET == 0x1000_0000_0000);
    assert!(KERNEL_HEAP_BASE < HEAP_LIMIT);
    assert!(HEAP_LIMIT <= KERNEL_HEAP_END);
};

#[cfg(test)]
#[path = "heap_ut.rs"]
mod tests;
