// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Authentication, reservation and lifecycle of the opt-in boot module.

use alloc::alloc::{Layout as AllocLayout, alloc_zeroed, dealloc, handle_alloc_error};
use core::ffi::{c_int, c_void};
use core::sync::atomic::Ordering;

use raven_abi::errno::Errno;
use raven_bootinfo::{MemoryKind, PhysRange};
use raven_elf::Machine;
use raven_initfs::Initfs;
use raven_module::{
    ABI_V1, AllowedModule, EntryError, Image, Layout, LayoutError, LinkError, Mapping, Mappings,
    ModuleApiV1, ModuleBootFile, ModuleCredentials, ModuleFini, ModuleInit, ModuleProcessIdentity,
    ModuleThreadIds, ModuleTrust, Permission, TrustError, TrustedKey, VerifiedModule,
};
use raven_rmm::{MapError, PageFlags, PageSize, PhysAddr, VirtAddr};
use raven_usercopy::UserSlice;
use sha2::{Digest, Sha256};

use super::{HHDM_BASE, MODULE_BASE, PAGE};
use super::{callout, cpu, events, process_hooks, taskq};
use crate::boot::BootData;
use crate::cmdline::CmdLine;
use crate::memory::{frame, heap, paging};
use crate::usercopy::{copy_from_user_raw, copy_to_user_raw};

const POLICY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/boot-module-policy"));
const MAX_IMAGE: usize = 16 << 20;
const PREFIX: &[u8] = b"/boot/modules/";
const SUFFIX: &[u8] = b".rko";
const MAX_NAME: usize = 64;

static API: ModuleApiV1 = ModuleApiV1 {
    version: ABI_V1,
    size: core::mem::size_of::<ModuleApiV1>() as u32,
    allocate,
    release,
    monotonic_ns,
    realtime_ns,
    copy_from_user,
    copy_to_user,
    cpu_capacity: crate::sched::MAX_CPUS as u32,
    current_cpu: cpu::current_cpu,
    mutex_init: cpu::mutex_init,
    mutex_destroy: cpu::mutex_destroy,
    mutex_enter: cpu::mutex_enter,
    mutex_exit: cpu::mutex_exit,
    mutex_owned: cpu::mutex_owned,
    allocate_nosleep,
    allocation_failed,
    current_credentials,
    timer_hz: crate::arch::timer::HZ,
    callout_prepare: callout::prepare,
    callout_init: callout::init,
    callout_reset: callout::reset,
    callout_drain: callout::drain,
    diagnostic,
    taskq_init: taskq::init,
    taskq_dispatch: taskq::dispatch,
    taskq_destroy: taskq::destroy,
    module_watch: events::watch,
    module_unwatch: events::unwatch,
    debugger_enter: None,
    online_cpus: cpu::online_cpus,
    cpu_call: super::rendezvous::call,
    mutex_owner: cpu::mutex_owner,
    current_thread_ids,
    boot_file,
    random_seed,
    managed_memory_bytes,
    interrupt_disable: crate::sync::disable_interrupts,
    interrupt_restore: crate::sync::restore_interrupts,
    kernel_panicking: crate::log::panicking,
    current_thread_tag,
    current_register: super::registers::current_register,
    current_runtime_ns: super::vtime::current_runtime_ns,
    trace_runtime_pause: super::vtime::trace_runtime_pause,
    copy_exec_metadata: super::exec_metadata::copy_exec_metadata,
    current_syscall_errno,
    current_progeny_of,
    current_thread_sequence,
    post_trace_signal: super::signals::post,
    current_process_identity,
    process_helper_get: process_hooks::helper_get,
    process_helper_set: process_hooks::helper_set,
    process_pid: process_hooks::pid,
    process_watch: process_hooks::watch,
    process_unwatch: process_hooks::unwatch,
    kernel_stack: super::kernel_stack::walk,
    probe_usercopy: crate::usercopy::probe_copy,
    kernel_stack_word: super::kernel_stack::read_word,
    kernel_range: super::kernel_memory::range,
    kernel_read: super::kernel_memory::read,
    dtrace_device: super::dtrace_device::publish,
    syscall_name: super::syscall_probes::name,
    syscall_hook: super::syscall_probes::hook,
    sched_hook: super::sched_probes::hook,
};

unsafe extern "C" fn current_process_identity(out: *mut ModuleProcessIdentity) -> c_int {
    if out.is_null() {
        return c_int::from(Errno::EINVAL.0);
    }
    let Some(identity) =
        crate::sched::with_current_thread_nosleep(|thread| ModuleProcessIdentity {
            token: alloc::sync::Arc::as_ptr(&thread.process).cast(),
            pid: thread.process.id,
        })
    else {
        return c_int::from(Errno::ESRCH.0);
    };
    // SAFETY: the module supplies writable storage for the identity. The current thread
    // owns the process for this kernel call, including if the engine sleeps.
    unsafe { out.write(identity) };
    0
}

extern "C" fn current_thread_sequence() -> u64 {
    crate::sched::with_current_thread_nosleep(|thread| thread.id).unwrap_or(0)
}

unsafe extern "C" fn current_progeny_of(ancestor: i32, matches: *mut bool) -> c_int {
    if matches.is_null() {
        return c_int::from(Errno::EINVAL.0);
    }
    let result = if let Ok(ancestor) = u64::try_from(ancestor) {
        crate::sched::with_current_thread_nosleep(|thread| {
            crate::process::trace_is_progeny_of(thread.process.id, ancestor)
        })
        .unwrap_or(Err(Errno::ESRCH))
    } else {
        Ok(false)
    };
    match result {
        Ok(found) => {
            // SAFETY: the module supplies writable storage for the result Boolean.
            unsafe { matches.write(found) };
            0
        }
        Err(error) => c_int::from(error.0),
    }
}

pub(super) extern "C" fn current_syscall_errno() -> u32 {
    crate::sched::with_current_thread_nosleep(|thread| {
        thread.module_syscall_errno.load(Ordering::Relaxed)
    })
    .unwrap_or(0)
}

pub(crate) fn record_syscall_result(result: &Result<usize, Errno>) {
    let errno = result.as_ref().err().map_or(0, |error| u32::from(error.0));
    crate::sched::with_current_thread_nosleep(|thread| {
        thread.module_syscall_errno.store(errno, Ordering::Relaxed);
    });
}

unsafe extern "C" fn diagnostic(level: u32, body: *const u8, len: usize) {
    use crate::cmdline::LogLevel;

    if len > 256 || body.is_null() {
        return;
    }
    // SAFETY: the module supplies a readable byte buffer for the duration of this call.
    let message = unsafe { core::slice::from_raw_parts(body, len) };
    match level {
        1 => crate::log::diagnostic_bytes(LogLevel::Info, message),
        2 => crate::log::diagnostic_bytes(LogLevel::Warn, message),
        3 => panic!(
            "module: {}",
            core::str::from_utf8(message).unwrap_or("non-UTF-8 panic message")
        ),
        _ => {}
    }
}

pub(super) unsafe extern "C" fn current_credentials(out: *mut ModuleCredentials) -> c_int {
    let Some(result) = crate::sched::with_current_thread(|thread| -> Result<_, Errno> {
        // A probe can interrupt a credential update, including on this CPU. Do not wait
        // for its lock or examine a partially updated record.
        let ids = thread.process.ids.try_lock().ok_or(Errno::EAGAIN)?;
        Ok(ModuleCredentials {
            uid: ids.uid,
            euid: ids.euid,
            suid: ids.suid,
            gid: ids.gid,
            egid: ids.egid,
            sgid: ids.sgid,
        })
    }) else {
        return c_int::from(Errno::ESRCH.0);
    };
    match result {
        Ok(snapshot) => {
            // SAFETY: the module supplies writable, aligned storage for one snapshot.
            unsafe { out.write(snapshot) };
            0
        }
        Err(error) => c_int::from(error.0),
    }
}

unsafe extern "C" fn current_thread_ids(out: *mut ModuleThreadIds) -> c_int {
    if out.is_null() {
        return c_int::from(Errno::EINVAL.0);
    }
    let Some(result) = crate::sched::with_current_thread_nosleep(|thread| {
        let process = &thread.process;
        let ids = process.ids.try_lock().ok_or(Errno::EAGAIN)?;
        Ok(ModuleThreadIds {
            pid: process.id,
            ppid: ids.ppid,
            tid: u64::from(thread.tid),
        })
    }) else {
        return c_int::from(Errno::ESRCH.0);
    };
    match result {
        Ok(snapshot) => {
            // SAFETY: the module supplies writable, aligned storage for one snapshot.
            unsafe { out.write(snapshot) };
            0
        }
        Err(Errno(error)) => c_int::from(error),
    }
}

unsafe extern "C" fn boot_file(path: *const u8, length: usize, out: *mut ModuleBootFile) -> c_int {
    if path.is_null() || out.is_null() || length > isize::MAX as usize {
        return c_int::from(Errno::EINVAL.0);
    }
    // SAFETY: the module supplies a readable length-delimited path.
    let bytes = unsafe { core::slice::from_raw_parts(path, length) };
    let Ok(path) = core::str::from_utf8(bytes) else {
        return c_int::from(Errno::EINVAL.0);
    };
    if !path.starts_with("/boot/") {
        return c_int::from(Errno::EINVAL.0);
    }
    let Some(entry) = crate::initfs::lookup(path) else {
        return c_int::from(Errno::ENOENT.0);
    };
    // SAFETY: the archive is reserved and the module supplies writable output storage.
    unsafe {
        out.write(ModuleBootFile {
            data: entry.data.as_ptr(),
            size: entry.data.len(),
        });
    }
    0
}

unsafe extern "C" fn random_seed(out: *mut u8) -> c_int {
    if out.is_null() {
        return c_int::from(Errno::EINVAL.0);
    }
    let mut seed = [0; 16];
    match crate::time::entropy_read(&mut seed, false) {
        Ok(length) if length == seed.len() => {
            // SAFETY: the module supplies 16 writable bytes; this local seed does not overlap.
            unsafe { out.copy_from_nonoverlapping(seed.as_ptr(), length) };
            0
        }
        Ok(_) => c_int::from(Errno::EIO.0),
        Err(error) => c_int::from(error.0),
    }
}

extern "C" fn managed_memory_bytes() -> u64 {
    frame::stats().total_bytes
}

extern "C" fn current_thread_tag() -> *const c_void {
    crate::sched::with_current_thread_nosleep(|thread| core::ptr::from_ref(thread).cast())
        .unwrap_or(core::ptr::null())
}

unsafe extern "C" {
    fn memcpy(destination: *mut c_void, source: *const c_void, size: usize) -> *mut c_void;
    fn memmove(destination: *mut c_void, source: *const c_void, size: usize) -> *mut c_void;
    fn memset(destination: *mut c_void, value: c_int, size: usize) -> *mut c_void;
    fn memcmp(left: *const c_void, right: *const c_void, size: usize) -> c_int;
}

fn resolve_runtime_symbol_v1(symbol: &str) -> Option<u64> {
    // Only the freestanding C runtime is visible by name. OS services go
    // through the versioned callbacks.
    let address = match symbol {
        "memcpy" => memcpy as *const (),
        "memmove" => memmove as *const (),
        "memset" => memset as *const (),
        "memcmp" => memcmp as *const (),
        _ => super::runtime::resolve_string_symbol(symbol)?,
    };
    Some(address as u64)
}

extern "C" fn monotonic_ns() -> u64 {
    crate::time::now_ns()
}

extern "C" fn realtime_ns() -> u64 {
    crate::time::realtime_ns_cached()
}

extern "C" fn allocate(size: usize, alignment: usize) -> *mut c_void {
    let Ok(layout) = AllocLayout::from_size_align(size, alignment) else {
        return core::ptr::null_mut();
    };
    if layout.size() == 0 {
        return core::ptr::null_mut();
    }
    // SAFETY: the layout is valid and nonempty. The loader calls init after heap startup.
    unsafe { alloc_zeroed(layout) }.cast()
}

extern "C" fn allocate_nosleep(size: usize, alignment: usize) -> *mut c_void {
    let Ok(layout) = AllocLayout::from_size_align(size, alignment) else {
        return core::ptr::null_mut();
    };
    heap::try_alloc_zeroed(layout).map_or(core::ptr::null_mut(), |pointer| pointer.cast())
}

extern "C" fn allocation_failed(size: usize, alignment: usize) -> ! {
    let Ok(layout) = AllocLayout::from_size_align(size, alignment) else {
        panic!("invalid required module allocation: size {size}, alignment {alignment}");
    };
    handle_alloc_error(layout)
}

unsafe extern "C" fn release(address: *mut c_void, size: usize, alignment: usize) {
    let Ok(layout) = AllocLayout::from_size_align(size, alignment) else {
        return;
    };
    if !address.is_null() && layout.size() != 0 {
        // SAFETY: the module's release entry requires a live allocation with the original layout.
        unsafe {
            dealloc(address.cast(), layout);
        }
    }
}

unsafe extern "C" fn copy_from_user(
    user: *const c_void,
    kernel: *mut c_void,
    size: usize,
) -> c_int {
    if size == 0 {
        return 0;
    }
    let Ok(source) = UserSlice::new(user as u64, size as u64) else {
        return c_int::from(Errno::EFAULT.0);
    };
    // SAFETY: the signed module supplies a writable kernel buffer of exactly `size` bytes.
    unsafe { copy_from_user_raw(kernel.cast(), source, size) }
        .map_or_else(|error| c_int::from(error.0), |()| 0)
}

unsafe extern "C" fn copy_to_user(kernel: *const c_void, user: *mut c_void, size: usize) -> c_int {
    if size == 0 {
        return 0;
    }
    let Ok(destination) = UserSlice::new(user as u64, size as u64) else {
        return c_int::from(Errno::EFAULT.0);
    };
    // SAFETY: the signed module supplies `size` readable bytes safe to disclose.
    unsafe { copy_to_user_raw(destination, kernel.cast(), size) }
        .map_or_else(|error| c_int::from(error.0), |()| 0)
}

#[cfg(target_arch = "aarch64")]
const MACHINE: Machine = Machine::Aarch64;
#[cfg(target_arch = "x86_64")]
const MACHINE: Machine = Machine::X86_64;

#[derive(Debug)]
enum Error {
    Policy,
    Archive,
    Trust(TrustError),
    Dependency,
    Layout(LayoutError),
    TooLarge,
    Entry(EntryError),
    Link(LinkError),
    Map(MapError),
    Init(i32),
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Policy => f.write_str("no matching trusted boot policy"),
            Self::Archive => f.write_str("missing package in boot archive"),
            Self::Trust(error) => write!(f, "authentication: {error:?}"),
            Self::Dependency => f.write_str("boot module dependencies are unsupported"),
            Self::Layout(error) => write!(f, "ELF layout: {error:?}"),
            Self::TooLarge => f.write_str("module exceeds boot image limits"),
            Self::Entry(error) => write!(f, "entry points: {error:?}"),
            Self::Link(error) => write!(f, "relocation: {error:?}"),
            Self::Map(error) => write!(f, "mapping: {error}"),
            Self::Init(status) => write!(f, "init failed: {status}"),
        }
    }
}

/// Readable package image plus exclusively owned backing frames.
pub(crate) struct BootModule {
    verified: VerifiedModule<'static>,
    layout: Layout,
    range: PhysRange,
}

/// Authenticate before reserving frames or preparing the ELF image.
pub(crate) fn prepare(boot: &BootData) -> Option<BootModule> {
    let cmdline = CmdLine::parse(boot.cmdline);
    let name = cmdline.get("boot-module")?;
    if cmdline.get("selftest") == Some("module-mapping") {
        return None;
    }
    match prepare_module(boot, name) {
        Ok(module) => Some(module),
        Err(error) => {
            crate::kprintln!("module: refused: {error}");
            None
        }
    }
}

fn prepare_module(boot: &BootData, name: &str) -> Result<BootModule, Error> {
    // Policy record: LE32 key ID, 32-byte public key, SHA-256 digest, exact module name.
    let (key, rest) = POLICY.split_first_chunk::<4>().ok_or(Error::Policy)?;
    let (public, rest) = rest.split_first_chunk::<32>().ok_or(Error::Policy)?;
    let (digest, expected) = rest.split_first_chunk::<32>().ok_or(Error::Policy)?;
    if name.is_empty() || name.len() > MAX_NAME || name.as_bytes() != expected {
        return Err(Error::Policy);
    }
    let key = u32::from_le_bytes(*key);
    let trust = ModuleTrust {
        keys: &[TrustedKey {
            id: key,
            public: *public,
            revoked: false,
        }],
        allowed: &[AllowedModule {
            name,
            key,
            abi: ABI_V1..=ABI_V1,
            image_sha256: *digest,
        }],
        abi: ABI_V1,
        build: Sha256::digest(env!("RAVEN_BUILD_ID").as_bytes()).into(),
    };
    let bytes = boot_package(boot, name)?;
    if bytes.len() > MAX_IMAGE {
        return Err(Error::TooLarge);
    }
    let verified = trust.verify_package(bytes).map_err(Error::Trust)?;
    if verified.dependencies().next().is_some() {
        return Err(Error::Dependency);
    }
    let layout =
        Layout::measure(verified.image(), MACHINE, PAGE as usize).map_err(Error::Layout)?;
    if layout.size() > MAX_IMAGE || !MODULE_BASE.is_multiple_of(layout.alignment() as u64) {
        return Err(Error::TooLarge);
    }
    let len = layout.size() as u64;
    let base = reserve_frames(len / PAGE).ok_or(Error::Map(MapError::OutOfFrames))?;
    Ok(BootModule {
        verified,
        layout,
        range: PhysRange { base: base.0, len },
    })
}

fn reserve_frames(pages: u64) -> Option<frame::PhysAddr> {
    #[cfg(raven_pi4)]
    if let Some((base, len)) = crate::arch::aarch64::fb::framebuffer_range() {
        let start = base / PAGE;
        let end = raven_rmm::page_align_up(base.checked_add(len)?)? / PAGE;
        return frame::alloc_contiguous(pages, 1, start)
            .or_else(|| frame::alloc_contiguous_range(pages, 1, end, u64::MAX / PAGE));
    }
    frame::alloc_contiguous(pages, 1, u64::MAX / PAGE)
}

fn boot_package(boot: &BootData, name: &str) -> Result<&'static [u8], Error> {
    let range = boot.info.initfs;
    let end = range.end().ok_or(Error::Archive)?;
    let length = usize::try_from(range.len).map_err(|_| Error::Archive)?;
    if range.is_empty()
        || length > isize::MAX as usize
        || end > raven_abi::layout::x86_64::KERNEL_HEAP_BASE - HHDM_BASE
        || !boot.memory_map.iter().any(|region| {
            region.kind() == Some(MemoryKind::KernelAndModules)
                && region.base <= range.base
                && region
                    .base
                    .checked_add(region.len)
                    .is_some_and(|limit| limit >= end)
        })
    {
        return Err(Error::Archive);
    }
    // SAFETY: the loader mapped this reserved initfs range, which is not allocator-owned.
    let bytes = unsafe {
        core::slice::from_raw_parts(frame::phys_to_virt(frame::PhysAddr(range.base)), length)
    };
    let archive = Initfs::parse_unchecked(bytes).map_err(|_| Error::Archive)?;
    let mut path = [0; PREFIX.len() + MAX_NAME + SUFFIX.len()];
    let length = PREFIX
        .len()
        .saturating_add(name.len())
        .saturating_add(SUFFIX.len());
    let path = path.get_mut(..length).ok_or(Error::Archive)?;
    for (out, byte) in path
        .iter_mut()
        .zip(PREFIX.iter().chain(name.as_bytes()).chain(SUFFIX))
    {
        *out = *byte;
    }
    // get_bytes validates the single entry's CRC before signature verification.
    archive
        .get_bytes(path)
        .map(|entry| entry.data)
        .ok_or(Error::Archive)
}

impl BootModule {
    /// Physical range the new direct map must leave unmapped.
    pub(crate) fn range(&self) -> PhysRange {
        self.range
    }

    /// Link and call the authenticated image on the boot CPU after SMP bring-up.
    pub(crate) fn start(self, cmdline: CmdLine<'_>) {
        let name = self.verified.name();
        let mut mapped = false;
        match self.load(&mut mapped) {
            Ok(fini) => {
                events::publish_boot(name);
                crate::kprintln!("module: {name} init ok");
                match cmdline.get("selftest") {
                    Some("module-load") => super::selftest::defer(self, fini, true),
                    Some("module-engine") => super::selftest::defer(self, fini, false),
                    _ => {}
                }
            }
            Err(error) => {
                self.release(mapped);
                crate::kprintln!("module: refused: {error}");
            }
        }
    }

    pub(super) fn finish_selftest(self, fini: ModuleFini, fixture: bool) {
        let name = self.verified.name();
        let result = if fixture {
            let _critical = crate::sync::critical();
            super::selftest::finish(fini)
        } else {
            // SAFETY: this is the authenticated, mapped module's teardown entry.
            unsafe { fini() }
        };
        assert_eq!(result, 0, "module selftest fini");
        self.release(true);
        crate::kprintln!("module: {name} fini ok");
    }

    fn load(&self, mapped: &mut bool) -> Result<ModuleFini, Error> {
        let image =
            Image::parse(self.verified.image(), MACHINE, PAGE as usize).map_err(Error::Layout)?;
        let entries = image.entry_points().map_err(Error::Entry)?;
        let base = VirtAddr::new(MODULE_BASE).ok_or(Error::Map(MapError::NotCanonical))?;
        paging::with_kernel_mapper(|mapper| self.map_writable(mapper, base))
            .flatten()
            .map_err(Error::Map)?;
        *mapped = true;

        // SAFETY: all staging pages are exclusively owned and writable, including the gaps.
        unsafe {
            (MODULE_BASE as *mut u8).write_bytes(0, self.layout.size());
        }

        let rodata = self.layout.region(Permission::ReadOnly);
        let data = self.layout.region(Permission::ReadWrite);
        let text = self.layout.region(Permission::ReadExecute);
        let text_base = MODULE_BASE.saturating_add(text.offset as u64);
        {
            // SAFETY: no module entry point or reference to its unpublished
            // staging pages is available to other CPUs. The slices lie in
            // disjoint ranges of the mapped reservation.
            let mappings = unsafe {
                let mapping = |region: raven_module::Region| {
                    let address = MODULE_BASE.saturating_add(region.offset as u64);
                    Mapping {
                        address,
                        bytes: core::slice::from_raw_parts_mut(address as *mut u8, region.size),
                    }
                };
                Mappings {
                    rodata: mapping(rodata),
                    data: mapping(data),
                    text: mapping(text),
                }
            };
            image
                .link(mappings, resolve_runtime_symbol_v1)
                .map_err(Error::Link)?;
        }

        #[cfg(target_arch = "aarch64")]
        // SAFETY: the text staging range is still readable.
        unsafe {
            crate::arch::mmu::dcache_clean_invalidate_range(text_base, text.size as u64);
        }
        paging::with_kernel_mapper(|mapper| {
            for offset in (0..self.layout.size()).step_by(PAGE as usize) {
                if (data.offset..data.offset.saturating_add(data.size)).contains(&offset) {
                    continue;
                }
                let page = base
                    .checked_add(offset as u64)
                    .ok_or(MapError::NotCanonical)?;
                let physical = mapper.unmap(page)?;
                let flags =
                    if (text.offset..text.offset.saturating_add(text.size)).contains(&offset) {
                        PageFlags::kernel_rx()
                    } else if (rodata.offset..rodata.offset.saturating_add(rodata.size))
                        .contains(&offset)
                    {
                        PageFlags::kernel_ro()
                    } else {
                        continue; // An alignment gap has no final translation.
                    };
                mapper.map(page, physical, flags, PageSize::Size4K)?;
            }
            Ok(())
        })
        .flatten()
        .map_err(Error::Map)?;
        #[cfg(target_arch = "aarch64")]
        crate::arch::mmu::icache_invalidate_all();

        // SAFETY: the signed module declares this ABI. Entry symbol validation proved both
        // offsets are inside the executable image, which was published with RX permissions.
        let (init, fini) = unsafe {
            (
                core::mem::transmute::<usize, ModuleInit>(
                    (text_base as usize).saturating_add(entries.init),
                ),
                core::mem::transmute::<usize, ModuleFini>(
                    (text_base as usize).saturating_add(entries.fini),
                ),
            )
        };
        // A probe may read the cached clock with interrupts masked. Prime the
        // offset in boot context so the callback never maps devices or logs.
        crate::time::boot_realtime_ns();
        events::prepare_boot();
        process_hooks::prepare();
        // SAFETY: both the API and executable mapping remain live through the call.
        let status = unsafe { init(&API) };
        if status != 0 {
            return Err(Error::Init(status));
        }
        Ok(fini)
    }

    fn map_writable(
        &self,
        mapper: &mut paging::KernelMapper<'_>,
        base: VirtAddr,
    ) -> Result<(), MapError> {
        for offset in (0..self.range.len).step_by(PAGE as usize) {
            let alias = VirtAddr::new(HHDM_BASE)
                .and_then(|base| base.checked_add(self.range.base))
                .and_then(|base| base.checked_add(offset))
                .ok_or(MapError::NotCanonical)?;
            let page = base.checked_add(offset).ok_or(MapError::NotCanonical)?;
            if mapper.translate(alias).is_some() || mapper.translate(page).is_some() {
                return Err(MapError::AlreadyMapped);
            }
        }
        for offset in (0..self.range.len).step_by(PAGE as usize) {
            // The complete range was checked above, before modification.
            let page = base.checked_add(offset).expect("validated module address");
            if let Err(error) = mapper.map(
                page,
                PhysAddr(self.range.base.saturating_add(offset)),
                PageFlags::kernel_rw(),
                PageSize::Size4K,
            ) {
                mapper
                    .unmap_range(base, offset)
                    .expect("rollback staged module pages");
                return Err(error);
            }
        }
        Ok(())
    }

    fn release(&self, mapped: bool) {
        super::sched_probes::clear();
        super::syscall_probes::clear();
        process_hooks::clear();
        events::clear_boot();
        paging::with_kernel_mapper(|mapper| {
            if mapped {
                for offset in (0..self.range.len).step_by(PAGE as usize) {
                    let page =
                        VirtAddr::new(MODULE_BASE.saturating_add(offset)).expect("module address");
                    if mapper.translate(page).is_some() {
                        mapper.unmap(page).expect("remove module mapping");
                    }
                }
            }
            let direct = VirtAddr::new(HHDM_BASE.saturating_add(self.range.base))
                .expect("direct map address");
            mapper
                .map_fresh_range(
                    direct,
                    PhysAddr(self.range.base),
                    self.range.len,
                    PageFlags::kernel_rw(),
                )
                .expect("restore direct map before freeing module frames");
        })
        .expect("active kernel mapper");
        // SAFETY: the module mapping is gone and the direct map is writable again. The frames
        // are still exclusively owned here and have not yet been returned to the allocator.
        unsafe {
            frame::phys_to_virt(frame::PhysAddr(self.range.base))
                .write_bytes(0, self.range.len as usize);
        }
        for offset in (0..self.range.len).step_by(PAGE as usize) {
            frame::free_frame(frame::PhysAddr(self.range.base.saturating_add(offset)))
                .expect("return module frame");
        }
    }
}
