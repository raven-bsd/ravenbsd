// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The exported loader symbols and the target entry glue.
//!
//! `_rtld_main` parses the C8 stack, self-relocates the loader, registers the already-mapped
//! main program and the loader itself, loads the `DT_NEEDED` closure, applies relocations and
//! hands control to `AT_ENTRY`. The `dl*` bodies forward to the one process-wide [`Loader`].

use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use raven_libc_elf::{MemView, ObjId, ObjView};

use crate::dlfcn::{RTLD_DEFAULT, RTLD_DI_LINKMAP, RTLD_NEXT};
use crate::errbuf::ErrorProvider;
use crate::initfini::{CallbackLock, call_without_lock};
use crate::loadobj::{LoadedObject, Loader, MAX_DAGS, MAX_DEPS, MAX_OBJECTS, Name};
use crate::main_flow::register_main;
use crate::mapper::Mapped;
use crate::raw::applier::LiveApplier;
use crate::raw::mapper_real::RealPlatform;
use crate::raw::memview::LiveMem;
use crate::raw::{selfreloc, sys};
use crate::table::RtldTable;

/// The concrete target loader.
type TargetLoader = Loader<RealPlatform, LiveMem, LiveApplier>;

/// The loader's storage; it lives for the process lifetime and is written once at start.
struct LoaderCell(UnsafeCell<MaybeUninit<TargetLoader>>);

// SAFETY: only the single start path writes the cell and every later access is serialised by
// `LOADER_LOCK`.
unsafe impl Sync for LoaderCell {}

static CELL: LoaderCell = LoaderCell(UnsafeCell::new(MaybeUninit::uninit()));
static READY: AtomicBool = AtomicBool::new(false);
static LOADER_LOCK: AtomicBool = AtomicBool::new(false);
/// Guards the one-time startup initialiser pass owned by libc's start path.
static STARTUP_INIT_STARTED: AtomicBool = AtomicBool::new(false);
/// The libc `malloc` entry resolved after relocation; the per-thread `dlerror` slot uses it.
static DLERROR_MALLOC: AtomicUsize = AtomicUsize::new(0);
/// The libc `free` entry used by the thread-exit slot destructor.
static DLERROR_FREE: AtomicUsize = AtomicUsize::new(0);
/// The libc `__cxa_thread_atexit` entry used to release a thread's slot at exit.
static DLERROR_ATEXIT: AtomicUsize = AtomicUsize::new(0);

/// `AT_PHDR`.
const AT_PHDR: usize = 3;
/// `AT_PHENT`.
const AT_PHENT: usize = 4;
/// `AT_PHNUM`.
const AT_PHNUM: usize = 5;
/// `AT_BASE`.
const AT_BASE: usize = 7;
/// `AT_ENTRY`.
const AT_ENTRY: usize = 9;
/// `AT_UID`.
const AT_UID: usize = 11;
/// `AT_EUID`.
const AT_EUID: usize = 12;
/// `AT_GID`.
const AT_GID: usize = 13;
/// `AT_EGID`.
const AT_EGID: usize = 14;
/// `AT_SECURE`: the kernel's setuid/setgid decision.
const AT_SECURE: usize = 23;
/// `AT_EXECFN`.
const AT_EXECFN: usize = 31;
/// Initfs archive offset of the libc image (K139).
const AT_RAVEN_LIBC: usize = 0x7007;
/// The first `PT_LOAD` virtual address of the loader (`--image-base=0x1000`).
const SELF_IMAGE_BASE: usize = 0x1000;
/// The user address-space end.
const USER_END: usize = 0x0000_7FFF_FFFF_F000;

/// The start-stack values the loader needs.
struct StartAux<'a> {
    phdr: u64,
    phnum: u16,
    base: usize,
    entry: usize,
    exec_name: &'a [u8],
    libc_offset: u64,
    library_path: &'a [u8],
    debug: raven_libc_elf::debug::DebugWords,
    /// The secure-exec trust decision, made before any object is loaded.
    trust: bool,
}

fn fail(message: &[u8]) -> ! {
    sys::debug_write(message);
    sys::exit(127)
}

/// Read a NUL-terminated string from the start stack, bounded.
unsafe fn stack_string(mut address: usize) -> &'static [u8] {
    if address == 0 {
        return b"";
    }
    let mut length = 0usize;
    while length < 4096 {
        // SAFETY: the start stack is mapped and NUL-terminated at a small bound.
        if unsafe { *(address as *const u8) } == 0 {
            break;
        }
        address = address.wrapping_add(1);
        length = length.wrapping_add(1);
    }
    // SAFETY: the bytes were just scanned; the slice ends before the NUL.
    unsafe { core::slice::from_raw_parts((address - length) as *const u8, length) }
}

/// Parse the C8 stack and the auxiliary vector.
unsafe fn parse_start(sp: usize) -> Option<StartAux<'static>> {
    if sp == 0 || !sp.is_multiple_of(8) {
        return None;
    }
    // SAFETY: the kernel entered with the C8 stack pointer.
    let argc = unsafe { *(sp as *const usize) };
    if argc > 4096 {
        return None;
    }
    let argv = sp.checked_add(8)?;
    let envp = argv.checked_add((argc.saturating_add(1)).checked_mul(8)?)?;
    let mut cursor = envp;
    let mut env_count = 0usize;
    while env_count < 4096 {
        // SAFETY: the environment array is NUL-terminated.
        if unsafe { *(cursor as *const usize) } == 0 {
            break;
        }
        cursor = cursor.checked_add(8)?;
        env_count = env_count.saturating_add(1);
    }
    if env_count == 4096 {
        return None;
    }
    let mut aux = cursor.checked_add(8)?;
    let mut phdr = 0u64;
    let mut phent = 0usize;
    let mut phnum = 0usize;
    let mut base = 0usize;
    let mut entry = 0usize;
    let mut execfn = 0usize;
    let mut libc_offset = 0u64;
    let mut secure = None;
    let mut uid = None;
    let mut euid = None;
    let mut gid = None;
    let mut egid = None;
    let mut pairs = 0usize;
    loop {
        if pairs >= 128 {
            return None;
        }
        // SAFETY: the auxiliary vector is a terminated sequence of pairs.
        let key = unsafe { *(aux as *const usize) };
        // SAFETY: the value word follows the key.
        let value = unsafe { *((aux + 8) as *const usize) };
        if key == 0 {
            break;
        }
        match key {
            AT_PHDR => phdr = value as u64,
            AT_PHENT => phent = value,
            AT_PHNUM => phnum = value,
            AT_BASE => base = value,
            AT_ENTRY => entry = value,
            AT_EXECFN => execfn = value,
            AT_UID => uid = u32::try_from(value).ok(),
            AT_EUID => euid = u32::try_from(value).ok(),
            AT_GID => gid = u32::try_from(value).ok(),
            AT_EGID => egid = u32::try_from(value).ok(),
            AT_SECURE => secure = Some(value != 0),
            AT_RAVEN_LIBC => libc_offset = value as u64,
            _ => {}
        }
        aux = aux.checked_add(16)?;
        pairs = pairs.saturating_add(1);
    }
    if phdr == 0 || phent != 56 || phnum == 0 || phnum > 128 || base == 0 || entry == 0 {
        return None;
    }
    let _ = phent;
    let argv0 = if argc > 0 {
        // SAFETY: `argc > 0` means the first argv word is present.
        unsafe { *(argv as *const usize) }
    } else {
        0
    };
    let name_pointer = if execfn != 0 { execfn } else { argv0 };
    // SAFETY: the chosen pointer is a NUL-terminated start-stack string.
    let exec_name = unsafe { stack_string(name_pointer) };
    // SAFETY: `envp` points at the NUL-terminated environment array measured above and the
    // start stack lives for the process lifetime.
    let trust = crate::main_flow::trust_from_aux(secure, uid, euid, gid, egid);
    let env = |name| {
        if !trust {
            return &[][..];
        }
        // SAFETY: the C8 environment was bounded above and remains mapped at startup.
        unsafe { crate::main_flow::env_value(envp as *const *const u8, name) }.unwrap_or(b"")
    };
    Some(StartAux {
        phdr,
        phnum: u16::try_from(phnum).ok()?,
        base,
        entry,
        exec_name,
        libc_offset,
        library_path: env(b"LD_LIBRARY_PATH"),
        debug: crate::main_flow::parse_ld_debug(env(b"LD_DEBUG"), trust),
        trust,
    })
}

fn loader() -> &'static mut TargetLoader {
    // SAFETY: the start path wrote the cell before publishing `READY`; the pointer stays valid.
    unsafe { (*CELL.0.get()).assume_init_mut() }
}

/// The process loader lock, released around every application callback.
struct LoaderSpinLock;

impl CallbackLock for LoaderSpinLock {
    fn acquire(&self) {
        while LOADER_LOCK
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
    }

    fn release(&self) {
        LOADER_LOCK.store(false, Ordering::Release);
    }
}

static LOADER_SPIN: LoaderSpinLock = LoaderSpinLock;

fn with_loader<R>(body: impl FnOnce(&mut TargetLoader) -> R) -> Option<R> {
    if !READY.load(Ordering::Acquire) {
        return None;
    }
    LOADER_SPIN.acquire();
    let value = body(loader());
    LOADER_SPIN.release();
    Some(value)
}

/// Call one relocated `DT_INIT`/`DT_FINI`/`DT_INIT_ARRAY`/`DT_FINI_ARRAY` entry.
fn call_app(address: u64) {
    let Ok(address) = usize::try_from(address) else {
        return;
    };
    if address == 0 {
        return;
    }
    // SAFETY: the caller decoded the address from a validated, relocated object; the C ABI
    // entry takes no arguments.
    let function: extern "C" fn() = unsafe { core::mem::transmute(address) };
    function();
}

/// Run one object's initialisers unless another thread already owns the run, and never return
/// while a concurrent initialiser is still in progress.
///
/// The loader lock is dropped around every application call (FreeBSD
/// `objlist_call_init`/`lock_release`). The per-object state distinguishes a recursive
/// `dlopen` from a concurrent one: the owner re-enters without waiting, another thread waits
/// because the handle would otherwise expose a half-initialised object.
fn ensure_init(id: ObjId, thread: usize) {
    if !READY.load(Ordering::Acquire) {
        return;
    }
    loop {
        let Some((action, calls)) = with_loader(|loader| {
            let action = loader.init_action(id, thread);
            let calls = if action == crate::loadobj::InitAction::Run {
                let calls = loader.init_calls(id);
                // FreeBSD `objlist_call_init` marks `init_done` before the call so a recursive
                // `dlopen` cannot run the initialisers twice.
                loader.mark_init_done(id);
                loader.hold_object(id);
                Some(calls)
            } else {
                None
            };
            (action, calls)
        }) else {
            return;
        };
        match action {
            crate::loadobj::InitAction::Run => {
                for address in calls.into_iter().flatten() {
                    call_app(address);
                }
                with_loader(|loader| {
                    loader.finish_init(id);
                    loader.unhold_object(id);
                });
                return;
            }
            crate::loadobj::InitAction::Wait => core::hint::spin_loop(),
            crate::loadobj::InitAction::Reentered
            | crate::loadobj::InitAction::Done
            | crate::loadobj::InitAction::NotLoaded => return,
        }
    }
}

#[inline(never)]
fn init_loader() -> &'static mut TargetLoader {
    // SAFETY: start runs once; no other access exists before `READY` is published.
    let cell = unsafe { &mut *CELL.0.get() };
    cell.write(Loader::new(RealPlatform, LiveMem, LiveApplier));
    READY.store(true, Ordering::Release);
    // SAFETY: the cell was just initialised.
    unsafe { cell.assume_init_mut() }
}

fn object_span(view: &ObjView, base: u64) -> u64 {
    view.segments
        .iter()
        .map(|segment| segment.vaddr.saturating_add(segment.memsz))
        .max()
        .unwrap_or(base)
        .saturating_sub(base)
}

/// Rewrite the address-valued `DT_*` entries of the main object to absolute addresses.
///
/// `dl_iterate_phdr` consumers (including the C73 dynamic case) read `DT_STRTAB` and
/// `DT_NEEDED` out of the mapped dynamic section and add only the string offset; the loader
/// keeps its own copy in [`ObjView`], so this only changes the on-image view.
fn absolutize_dynamic(loader: &TargetLoader, id: ObjId) {
    let Some(object) = loader.object(id) else {
        return;
    };
    let dynamic = object.view.dynamic;
    let bias = object.view.bias;
    for index in 0..256usize {
        let Some(offset) = index.checked_mul(16) else {
            break;
        };
        let Some(address) = dynamic.checked_add(u64::try_from(offset).unwrap_or(u64::MAX)) else {
            break;
        };
        let Some(bytes) = loader.mem.read(address, 16) else {
            break;
        };
        let Ok(entry) = raven_libc_elf::Dyn::parse(bytes) else {
            break;
        };
        if entry.tag == 0 {
            break;
        }
        let is_address = matches!(
            entry.tag,
            3 | 4
                | 5
                | 6
                | 7
                | 12
                | 13
                | 17
                | 0x24
                | 0x25
                | 0x26
                | 0x32
                | 0x6ffffef5
                | 0x6ffffff0
                | 0x6ffffffc
                | 0x6ffffffe
        );
        if is_address && let Some(place) = address.checked_add(8) {
            // SAFETY: the dynamic section is in a writable PT_LOAD and `address` came from
            // the mapped view.
            unsafe {
                (place as *mut u64).write_unaligned(bias.wrapping_add(entry.val));
            }
        }
    }
}

fn register_loader_object(loader: &mut TargetLoader, base: usize) -> Option<ObjId> {
    let header = base.checked_add(SELF_IMAGE_BASE)?;
    // SAFETY: the loader's first load segment is mapped.
    let bytes = unsafe { core::slice::from_raw_parts(header as *const u8, 64) };
    let ehdr = raven_libc_elf::Ehdr::parse(bytes).ok()?;
    let phdr_vaddr = u64::try_from(SELF_IMAGE_BASE)
        .ok()?
        .checked_add(ehdr.e_phoff)?;
    let view = ObjView::digest(
        &loader.mem,
        phdr_vaddr,
        ehdr.e_phnum,
        u64::try_from(base).ok()?,
    )
    .ok()?;
    let bias = u64::try_from(base).ok()?;
    let span = object_span(&view, bias);
    let mut object = LoadedObject {
        rpath: view.rpath,
        runpath: view.runpath,
        view,
        mapped: Mapped {
            base: bias,
            span,
            bias,
        },
        names: [Name::empty(); crate::loadobj::MAX_NAMES],
        name_count: 0,
        deps: [ObjId(u32::MAX); MAX_DEPS],
        dep_count: 0,
        dldags: [ObjId(u32::MAX); MAX_DAGS],
        dldag_count: 0,
        refcount: 1,
        nodelete: true,
        tls_offset: 0,
        tls_size: 0,
        tls_initialized: true,
        relocated: true,
        ifunc_done: true,
        fini_done: true,
        init_done: true,
        holdcount: 0,
        dl_open: false,
        main: false,
    };
    object.add_name(b"ld-elf.so.1");
    let id = loader.insert(object)?;
    loader.scope.rtld = Some(id);
    Some(id)
}

/// The `_rtld_start` target helper; the assembly stub passes the C8 stack pointer.
#[unsafe(no_mangle)]
pub extern "C" fn _rtld_main(sp: usize) -> ! {
    // SAFETY: the entry stub passes the kernel-built C8 stack.
    let aux = match unsafe { parse_start(sp) } {
        Some(aux) => aux,
        None => fail(b"ld-elf.so.1: bad start stack\n"),
    };
    if selfreloc::relocate_self(aux.base).is_err() {
        fail(b"ld-elf.so.1: self-relocation failed\n");
    }
    crate::raw::memview::set_limit(USER_END);
    let loader = init_loader();
    // The trust decision precedes every object load, constructor and environment search path.
    loader.trust = aux.trust;
    loader.debug = aux.debug;
    if register_loader_object(loader, aux.base).is_none() {
        fail(b"ld-elf.so.1: cannot register the loader\n");
    }
    let main = match register_main(loader, aux.phdr, aux.phnum, aux.exec_name) {
        Ok(id) => id,
        Err(_) => fail(b"ld-elf.so.1: cannot register the main program\n"),
    };
    if !crate::main_flow::bootstrap_libc(aux.libc_offset, |offset| {
        crate::raw::libc::map_premapped(loader, offset)
    }) {
        fail(b"ld-elf.so.1: cannot map bootstrap libc\n");
    }
    // FreeBSD `rtld-elf/rtld.c` reads `LD_LIBRARY_PATH` before the dependency closure; the
    // search list must exist before the first `DT_NEEDED` name is resolved.
    if loader.trust {
        for directory in aux.library_path.split(|byte| *byte == b':') {
            if !directory.is_empty() {
                let _ = loader.add_library_path(directory);
            }
        }
    }
    absolutize_dynamic(loader, main);
    if let Err(error) = loader.load_needed_objects(main) {
        sys::debug_write(b"ld-elf.so.1: ");
        sys::debug_write(error.text().as_bytes());
        if !loader.error.as_bytes().is_empty() {
            sys::debug_write(b": ");
            sys::debug_write(loader.error.as_bytes());
        }
        sys::debug_write(b"\n");
        sys::exit(127);
    }
    if loader.assign_tls_offsets().is_err() {
        fail(b"ld-elf.so.1: TLS layout failed\n");
    }
    for index in 0..MAX_OBJECTS {
        let Ok(id) = u32::try_from(index) else {
            continue;
        };
        let id = ObjId(id);
        let Some(object) = loader.object(id) else {
            continue;
        };
        crate::raw::memview::set_tls_offset(id, object.tls_offset);
    }
    if let Err(error) = loader.relocate_all() {
        sys::debug_write(b"ld-elf.so.1: ");
        sys::debug_write(error.text().as_bytes());
        if !loader.error.as_bytes().is_empty() {
            sys::debug_write(b": ");
            sys::debug_write(loader.error.as_bytes());
        }
        sys::debug_write(b"\n");
        sys::exit(127)
    }
    if !loader.install_table(&TABLE) {
        fail(b"ld-elf.so.1: cannot install the dl table\n");
    }
    if !loader.install_tls_resolver(__tls_get_addr as *const () as usize) {
        sys::debug_write(b"ld-elf.so.1: libc TLS resolver hook missing; using the libc DTV\n");
    }
    // FreeBSD `dlerror_dflt_init`: the static fallback serves before a TCB exists; the
    // per-thread provider takes over as soon as `Pthread.dlerror_buf` can be addressed.
    let malloc = loader.dlsym(None, b"malloc", 0).unwrap_or(0);
    let free = loader.dlsym(None, b"free", 0).unwrap_or(0);
    let atexit = loader.dlsym(None, b"__cxa_thread_atexit", 0).unwrap_or(0);
    set_dlerror_malloc(malloc);
    set_dlerror_cleanup(free, atexit);
    // SAFETY: this loader's callbacks provide disjoint thread-local message/seen
    // slots (or NULL before TLS), and loader error access is serialized.
    unsafe {
        loader.error.install_provider(ErrorProvider {
            loc: dlerror_loc,
            seen: dlerror_seen,
        });
    }
    record_tls_modules(loader);
    // A bare TCB so `%fs:0` is valid before the loader queries libc for the startup hook and
    // before libc's start path runs; the libc initialiser overwrites it with the real TCB.
    init_bootstrap_tls();
    // FreeBSD `objlist_call_init` runs the dependency-first list from rtld because rtld owns
    // the initial TCB there. Raven's libc start owns the main thread, the inherited fd map and
    // the spawn signal state, so the loader installs the pass into that path instead; libc
    // calls `__rl_ld_run_startup_init` once those are ready.
    if !install_startup_init(loader) {
        fail(b"ld-elf.so.1: cannot install the startup initialiser hook\n");
    }
    // SAFETY: `sp` is the untouched C8 stack and `entry` is `AT_ENTRY` from the kernel.
    unsafe { crate::raw::arch::entry::enter(sp, aux.entry, 0) }
}

/// Install the dependency-first initialiser callback into libc's start path.
fn install_startup_init(loader: &mut TargetLoader) -> bool {
    let Some(address) = loader.dlsym(None, b"__rl_ld_set_startup_init", 0) else {
        return false;
    };
    if address == 0 {
        return false;
    }
    // SAFETY: libc exports `void __rl_ld_set_startup_init(void (*)(void))`; the address came
    // from the relocated libc symbol table and the callback is a loader-owned C function.
    let install: extern "C" fn(extern "C" fn()) = unsafe { core::mem::transmute(address) };
    install(__rl_ld_run_startup_init);
    true
}

/// Run the initial objects' dependency-first constructors from libc's start path.
///
/// The loader calls this once, after `__raven_libc_start` installed the main thread, recorded
/// the inherited fd map and applied the spawn signal state. The main program's own arrays stay
/// with libc start; only dependencies and preloaded objects are run here.
#[unsafe(no_mangle)]
pub extern "C" fn __rl_ld_run_startup_init() {
    if !READY.load(Ordering::Acquire) {
        return;
    }
    if STARTUP_INIT_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let thread = thread_pointer();
    let Some(order) = with_loader(|loader| loader.initial_order()) else {
        return;
    };
    for id in order.into_iter().flatten() {
        let skip = with_loader(|loader| Some(id) == loader.scope.rtld || id == loader.scope.main)
            .unwrap_or(true);
        if skip {
            continue;
        }
        ensure_init(id, thread);
    }
}

/// One dynamic TLS module template (`dlopen`ed objects are allocated lazily).
struct TlsModule {
    image: AtomicUsize,
    filesz: AtomicUsize,
    memsz: AtomicUsize,
    align: AtomicUsize,
    present: AtomicBool,
}

impl TlsModule {
    const fn new() -> Self {
        Self {
            image: AtomicUsize::new(0),
            filesz: AtomicUsize::new(0),
            memsz: AtomicUsize::new(0),
            align: AtomicUsize::new(1),
            present: AtomicBool::new(false),
        }
    }
}

static TLS_MODULES: [TlsModule; MAX_OBJECTS] = [const { TlsModule::new() }; MAX_OBJECTS];
static TLS_LOCK: AtomicBool = AtomicBool::new(false);
/// One page as the kernel maps it.
const PAGE: usize = 4096;
/// Magic in the word before a loader-allocated TLS block or DTV (the release check).
const TLS_MAGIC: usize = 0x524c_544c_5300_0001;
/// A loader mapping keeps `{ magic, base, total }` in the three words before the object.
const TLS_HEADER_WORDS: usize = 3;
const TLS_HEADER_BYTES: usize = TLS_HEADER_WORDS * core::mem::size_of::<usize>();

fn record_tls_modules(loader: &TargetLoader) {
    for index in 0..MAX_OBJECTS {
        let Ok(id) = u32::try_from(index) else {
            continue;
        };
        let Some(object) = loader.object(ObjId(id)) else {
            continue;
        };
        let Some(tls) = object.view.tls else {
            continue;
        };
        let module = id.saturating_add(1) as usize;
        if let Some(slot) = TLS_MODULES.get(module.wrapping_sub(1)) {
            slot.image.store(tls.vaddr as usize, Ordering::Release);
            slot.filesz
                .store(usize::try_from(tls.filesz).unwrap_or(0), Ordering::Release);
            slot.memsz
                .store(usize::try_from(tls.memsz).unwrap_or(0), Ordering::Release);
            slot.align.store(
                usize::try_from(tls.align).unwrap_or(1).max(1),
                Ordering::Release,
            );
            slot.present.store(true, Ordering::Release);
        }
    }
}

fn align_up(value: usize, align: usize) -> usize {
    let mask = align.max(1).wrapping_sub(1);
    value.wrapping_add(mask) & !mask
}

fn map_anon(len: usize) -> usize {
    let len = len
        .checked_add(4095)
        .map(|value| value & !4095)
        .unwrap_or(0);
    if len == 0 {
        return 0;
    }
    // SAFETY: MAP with the anonymous-object marker and the hint zero asks the kernel for a
    // private range.
    let result = unsafe { sys::syscall6(sys::MAP, 0, u32::MAX as usize, 0, 0, len, 0b11) };
    if result < 0 { 0 } else { result as usize }
}

fn page_round(value: usize) -> usize {
    value
        .checked_add(PAGE - 1)
        .map(|sum| sum & !(PAGE - 1))
        .unwrap_or(0)
}

/// Write the release header before `object` and return the aligned object address.
fn with_header(mapping: usize, align: usize, size: usize, total: usize) -> Option<usize> {
    let object = align_up(mapping.checked_add(TLS_HEADER_BYTES)?, align);
    let header = object.checked_sub(TLS_HEADER_BYTES)?;
    if total == 0
        || total & (PAGE - 1) != 0
        || object < mapping
        || object.checked_add(size)? > mapping.checked_add(total)?
    {
        return None;
    }
    // SAFETY: the mapping has at least `total` bytes and the header is inside it.
    unsafe {
        (header as *mut usize).write(TLS_MAGIC);
        ((header + 8) as *mut usize).write(mapping);
        ((header + 16) as *mut usize).write(total);
    }
    Some(object)
}

fn unmap_anon(mapping: usize, total: usize) {
    if mapping == 0 || total == 0 {
        return;
    }
    // SAFETY: the range is the exact private mapping `map_anon` returned.
    let _ = unsafe { sys::syscall2(sys::UNMAP, mapping, total) };
}

/// Install a minimal TCB/DTV so `%fs:` is valid before libc's start path runs.
fn init_bootstrap_tls() {
    let mapping = map_anon(4096);
    let dtv = map_anon(16);
    if mapping == 0 || dtv == 0 {
        return;
    }
    // Keep the TCB in the middle of its page so both variant layouts have a writable DTV slot:
    // variant II (`x86-64`) reads `tp + 8`, variant I (`aarch64`) reads `tp - 8`.
    let tcb = mapping.wrapping_add(2048);
    // SAFETY: the mapping is private and writable; both DTV slots are inside it. The bootstrap
    // DTV has no module entries, only word 0.
    unsafe {
        (tcb as *mut usize).write(tcb);
        *(dtv as *mut usize) = 0;
        *((tcb.wrapping_sub(8)) as *mut usize) = dtv;
        *((tcb.wrapping_add(8)) as *mut usize) = dtv;
    }
    // SAFETY: THREAD_SET_TLS with `Handle::NONE` targets the calling thread.
    let _ = unsafe { sys::syscall2(sys::THREAD_SET_TLS, u32::MAX as usize, tcb) };
}

/// The address of the current thread's DTV pointer word.
fn dtv_slot(thread_pointer: usize) -> usize {
    #[cfg(any(target_arch = "x86_64", target_arch = "riscv64"))]
    {
        thread_pointer.wrapping_add(8)
    }
    #[cfg(target_arch = "aarch64")]
    {
        thread_pointer.wrapping_sub(8)
    }
}

fn allocate_tls_block(module: usize) -> Option<usize> {
    let slot = TLS_MODULES.get(module.checked_sub(1)?)?;
    if !slot.present.load(Ordering::Acquire) {
        return None;
    }
    let filesz = slot.filesz.load(Ordering::Acquire);
    let memsz = slot.memsz.load(Ordering::Acquire);
    let align = slot.align.load(Ordering::Acquire).max(1);
    let size = align_up(memsz, align);
    let total = page_round(size.checked_add(align)?.checked_add(TLS_HEADER_BYTES)?);
    let mapping = map_anon(total);
    if mapping == 0 {
        return None;
    }
    let block = match with_header(mapping, align, size, total) {
        Some(block) => block,
        None => {
            unmap_anon(mapping, total);
            return None;
        }
    };
    if filesz != 0 {
        // SAFETY: the module image is mapped for `filesz` bytes and the block is writable.
        unsafe {
            core::ptr::copy_nonoverlapping(
                slot.image.load(Ordering::Acquire) as *const u8,
                block as *mut u8,
                filesz.min(memsz),
            );
        }
    }
    Some(block)
}

/// Install the full-capacity DTV for the calling thread.
///
/// FreeBSD reallocates the DTV when the module generation changes and frees the previous one.
/// Raven keeps every loaded object in one fixed loader table, so a single full-capacity DTV per
/// thread is enough: after the first dynamic access the words are reused in place, and the only
/// replaced pointer is libc's initial DTV, which lives inside the thread's own TLS mapping and is
/// released with that mapping. This is the donor's generation rule expressed without a
/// per-generation allocation.
fn ensure_dtv(thread_pointer: usize) -> usize {
    let slot = dtv_slot(thread_pointer) as *mut usize;
    // SAFETY: `slot` is the current thread's live `dtv` field.
    let old = unsafe { *slot };
    if old != 0 {
        // SAFETY: a published DTV points at word 0 of a live array.
        if unsafe { *(old as *const usize) } == TLS_MODULES.len() {
            return old;
        }
    }
    let count = TLS_MODULES.len();
    let words = count
        .checked_add(1)
        .and_then(|words| words.checked_mul(8))
        .unwrap_or(0);
    if words == 0 {
        return 0;
    }
    let total = page_round(words.checked_add(TLS_HEADER_BYTES).unwrap_or(0));
    let mapping = map_anon(total);
    if mapping == 0 {
        return 0;
    }
    let Some(new) = with_header(mapping, 8, words, total) else {
        unmap_anon(mapping, total);
        return 0;
    };
    // SAFETY: the new array has `count + 1` zeroed words and its header.
    unsafe {
        core::ptr::write_bytes(new as *mut u8, 0, words);
        if old != 0 {
            // SAFETY: the old DTV has at least its own word 0 and the static entries.
            let old_count = *(old as *const usize);
            core::ptr::copy_nonoverlapping(old as *const usize, new as *mut usize, old_count + 1);
        }
        *(new as *mut usize) = count;
        *slot = new;
    }
    new
}

/// The current thread's TLS base (`%fs:0`, `TPIDR_EL0` or `tp`).
pub(crate) fn thread_pointer() -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        let value: usize;
        // SAFETY: `%fs:0` is the current thread's TCB pointer.
        unsafe {
            core::arch::asm!(
                "mov {value}, qword ptr fs:[0]",
                value = out(reg) value,
                options(nostack, preserves_flags)
            );
        }
        value
    }
    #[cfg(target_arch = "aarch64")]
    {
        let value: usize;
        // SAFETY: `TPIDR_EL0` is the current thread's TLS base.
        unsafe {
            core::arch::asm!("mrs {}, tpidr_el0", out(reg) value, options(nostack));
        }
        value
    }
    #[cfg(target_arch = "riscv64")]
    {
        let value: usize;
        // SAFETY: the thread pointer register is the TLS base.
        unsafe {
            core::arch::asm!("mv {}, tp", out(reg) value, options(nostack));
        }
        value
    }
}

/// One per-thread `dlerror` slot behind the existing `Pthread.dlerror_buf` pointer.
#[repr(C)]
struct DlErrorSlot {
    /// `0` pending, non-zero already taken (FreeBSD `dlerror_seen`).
    seen: i32,
    /// The 512-byte NUL-terminated message.
    bytes: [u8; crate::errbuf::MESSAGE_MAX],
}

/// Store the libc `malloc` entry used for a thread's first error slot.
pub fn set_dlerror_malloc(address: usize) {
    DLERROR_MALLOC.store(address, Ordering::Release);
}

/// Store the libc `free` and `__cxa_thread_atexit` entries used by the slot destructor.
pub fn set_dlerror_cleanup(free: usize, atexit: usize) {
    DLERROR_FREE.store(free, Ordering::Release);
    DLERROR_ATEXIT.store(atexit, Ordering::Release);
}

/// Release a thread's `dlerror` slot at thread exit.
extern "C" fn free_dlerror_slot(slot: *mut core::ffi::c_void) {
    let entry = DLERROR_FREE.load(Ordering::Acquire);
    if entry == 0 || slot.is_null() {
        return;
    }
    type Free = unsafe extern "C" fn(*mut core::ffi::c_void);
    // SAFETY: the loader resolved `free` from the relocated libc before installing the
    // provider; the pointer is the slot allocation from `malloc`.
    let free: Free = unsafe { core::mem::transmute(entry) };
    // SAFETY: the slot is owned by the exiting thread and this is its one destructor call.
    unsafe { free(slot) };
}

/// The calling thread's slot, allocated on first use.
unsafe fn dlerror_slot() -> *mut DlErrorSlot {
    let tp = thread_pointer();
    if tp == 0 {
        return core::ptr::null_mut();
    }
    let pthread = raven_libc_tls::tcb::tp_to_pthread(tp) as *mut raven_libc_tls::tcb::Pthread;
    if pthread.is_null() {
        return core::ptr::null_mut();
    }
    // The loader's bootstrap TCB is a two-word mapping installed before libc's start path;
    // it has no thread identity. The real `Pthread` sets `tid` before user code runs, so a
    // zero id keeps the static startup fallback. The loader and libc have separate copies of
    // the `raven-libc-tls` statics, so this is the shared TCB fact, not a process flag.
    // SAFETY: `tp` is either the bootstrap mapping or a live thread's TCB.
    if unsafe { (*pthread).tid.load(Ordering::Acquire) } == 0 {
        return core::ptr::null_mut();
    }
    // SAFETY: `tp` belongs to the calling thread and `tp_to_pthread` returns its live TCB.
    let existing = unsafe { (*pthread).dlerror_buf } as *mut DlErrorSlot;
    if !existing.is_null() {
        return existing;
    }
    let entry = DLERROR_MALLOC.load(Ordering::Acquire);
    if entry == 0 {
        return core::ptr::null_mut();
    }
    type Malloc = unsafe extern "C" fn(usize) -> *mut u8;
    // SAFETY: the loader resolved `malloc` from the relocated libc before installing the
    // provider; the C ABI is `void *malloc(size_t)`.
    let allocate: Malloc = unsafe { core::mem::transmute(entry) };
    // SAFETY: the entry is the libc allocation function, called from the loader under the
    // loader lock.
    let slot = unsafe { allocate(core::mem::size_of::<DlErrorSlot>()) } as *mut DlErrorSlot;
    if slot.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: `malloc` returned a writable region of that size; the slot is published only in
    // this thread's TCB and stays alive for the thread's lifetime.
    unsafe {
        core::ptr::write_bytes(slot.cast::<u8>(), 0, core::mem::size_of::<DlErrorSlot>());
        (*slot).seen = 1;
        (*pthread).dlerror_buf = slot as usize;
    }
    let atexit = DLERROR_ATEXIT.load(Ordering::Acquire);
    if atexit != 0 {
        type CxaThreadAtexit = extern "C" fn(
            Option<extern "C" fn(*mut core::ffi::c_void)>,
            *mut core::ffi::c_void,
            *mut core::ffi::c_void,
        ) -> i32;
        // SAFETY: the loader resolved the libc `__cxa_thread_atexit` entry before installing
        // the provider; the function registers a destructor for the calling thread.
        let register: CxaThreadAtexit = unsafe { core::mem::transmute(atexit) };
        // SAFETY: the slot is this thread's allocation and the destructor frees it once.
        let _ = register(Some(free_dlerror_slot), slot.cast(), core::ptr::null_mut());
    }
    slot
}

unsafe extern "C" fn dlerror_loc() -> *mut u8 {
    // SAFETY: the slot belongs to the calling thread.
    let slot = unsafe { dlerror_slot() };
    if slot.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: the slot is live for the thread's lifetime.
    unsafe { (*slot).bytes.as_mut_ptr() }
}

unsafe extern "C" fn dlerror_seen() -> *mut i32 {
    // SAFETY: the slot belongs to the calling thread.
    let slot = unsafe { dlerror_slot() };
    if slot.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: the slot is live for the thread's lifetime.
    unsafe { core::ptr::addr_of_mut!((*slot).seen) }
}

/// `__tls_get_addr`.
///
/// # Safety
/// A non-null `index` must point to a readable, aligned TLS descriptor
/// containing the module number and byte offset for this thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __tls_get_addr(index: *mut usize) -> *mut u8 {
    if index.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: the TLS descriptor holds `{ module, offset }`.
    let module = unsafe { *index };
    // SAFETY: the offset is the second word.
    let offset = unsafe { *index.add(1) };
    if module == 0 || module > TLS_MODULES.len() {
        return core::ptr::null_mut();
    }
    let tp = thread_pointer();
    if tp == 0 {
        return core::ptr::null_mut();
    }
    // SAFETY: `dtv_slot(tp)` is the live DTV field of the current thread.
    let dtv = unsafe { *(dtv_slot(tp) as *const usize) };
    if dtv != 0 {
        // SAFETY: word 0 is the count and `module` is bounded by the table.
        let count = unsafe { *(dtv as *const usize) };
        if module <= count {
            // SAFETY: the DTV has `count` entries after word 0.
            let entry = unsafe { *((dtv as *const usize).add(module)) };
            if entry != 0 {
                return entry.wrapping_add(offset) as *mut u8;
            }
        }
    }
    while TLS_LOCK
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
    // Re-check under the lock: another thread may have grown this DTV.
    let dtv = ensure_dtv(tp);
    let mut result = core::ptr::null_mut();
    if dtv != 0 {
        // SAFETY: word 0 of a published DTV is its module count and `module` is bounded by the
        // loader table.
        let count = unsafe { *(dtv as *const usize) };
        if module <= count {
            // SAFETY: the DTV has `count` entries after word 0.
            let entry = unsafe { *((dtv as *const usize).add(module)) };
            if entry != 0 {
                result = entry.wrapping_add(offset) as *mut u8;
            } else if let Some(block) = allocate_tls_block(module) {
                // SAFETY: `module` is inside the full-capacity DTV.
                unsafe { *((dtv as *mut usize).add(module)) = block };
                result = block.wrapping_add(offset) as *mut u8;
            }
        }
    }
    TLS_LOCK.store(false, Ordering::Release);
    result
}

fn handle_id(handle: *mut u8) -> Option<ObjId> {
    let value = handle as usize;
    if value == 0 {
        None
    } else if value == usize::MAX {
        Some(RTLD_NEXT)
    } else {
        u32::try_from(value.wrapping_sub(1)).ok().map(ObjId)
    }
}

fn encode_handle(id: ObjId) -> *mut u8 {
    (usize::try_from(id.0)
        .unwrap_or(usize::MAX - 1)
        .wrapping_add(1)) as *mut u8
}

fn name_bytes<'a>(name: *const u8) -> Option<&'a [u8]> {
    if name.is_null() {
        return None;
    }
    let mut length = 0usize;
    while length < 4096 {
        // SAFETY: the caller passes a NUL-terminated C string.
        if unsafe { *name.add(length) } == 0 {
            // SAFETY: the bytes were scanned; the slice ends before the NUL.
            return Some(unsafe { core::slice::from_raw_parts(name, length) });
        }
        length = length.saturating_add(1);
    }
    None
}

/// `dlopen`.
#[unsafe(no_mangle)]
pub extern "C" fn dlopen(name: *const u8, flags: i32) -> *mut u8 {
    let outcome = if name.is_null() {
        // FreeBSD `dlopen_object`: a NULL name selects the main program.
        with_loader(|loader| loader.dlopen_main(flags))
    } else {
        let Some(name) = name_bytes(name) else {
            return core::ptr::null_mut();
        };
        with_loader(|loader| loader.dlopen_new(name, flags))
    };
    match outcome {
        Some(Ok(outcome)) => {
            with_loader(|loader| record_tls_modules(loader));
            let thread = thread_pointer();
            // FreeBSD `dlopen_object` builds the init list under the lock and
            // `objlist_call_init` runs it with the lock released.
            for id in outcome.init.into_iter().flatten() {
                ensure_init(id, thread);
            }
            // An already-loaded object can be inside another thread's initialiser. Its handle
            // must not be published before that initialiser completes; the owning thread's
            // recursive open returns without waiting (`Reentered`). The main object's arrays
            // belong to libc start, so `dlopen(NULL)` never runs them here.
            let main = with_loader(|loader| loader.scope.main == outcome.id).unwrap_or(false);
            if !main {
                ensure_init(outcome.id, thread);
            }
            encode_handle(outcome.id)
        }
        _ => core::ptr::null_mut(),
    }
}

/// `dlclose`.
#[unsafe(no_mangle)]
pub extern "C" fn dlclose(handle: *mut u8) -> i32 {
    let Some(id) = handle_id(handle) else {
        return -1;
    };
    if !READY.load(Ordering::Acquire) {
        return -1;
    }
    LOADER_SPIN.acquire();
    let Some(plan) = loader().dlclose_prepare(id) else {
        LOADER_SPIN.release();
        return -1;
    };
    if plan.run_fini {
        let calls = loader().fini_calls(id);
        loader().mark_fini_done(id);
        loader().hold_object(id);
        for address in calls {
            call_without_lock(&LOADER_SPIN, || call_app(address));
        }
        loader().unhold_object(id);
    }
    loader().dlclose_finish(plan);
    LOADER_SPIN.release();
    0
}

/// `dlsym`.
#[unsafe(no_mangle)]
pub extern "C" fn dlsym(handle: *mut u8, name: *const u8, caller: usize) -> *mut u8 {
    let Some(name) = name_bytes(name) else {
        return core::ptr::null_mut();
    };
    let handle = if handle as usize == 0 {
        Some(RTLD_DEFAULT)
    } else {
        handle_id(handle)
    };
    with_loader(|loader| {
        loader
            .dlsym(handle, name, caller)
            .map_or(core::ptr::null_mut(), |value| value as *mut u8)
    })
    .unwrap_or(core::ptr::null_mut())
}

/// `dlvsym`.
#[unsafe(no_mangle)]
pub extern "C" fn dlvsym(
    handle: *mut u8,
    name: *const u8,
    version: *const u8,
    _caller: usize,
) -> *mut u8 {
    let Some(name) = name_bytes(name) else {
        return core::ptr::null_mut();
    };
    let Some(version) = name_bytes(version) else {
        return core::ptr::null_mut();
    };
    let handle = if handle as usize == 0 {
        Some(RTLD_DEFAULT)
    } else {
        handle_id(handle)
    };
    with_loader(|loader| {
        loader
            .dlvsym(handle, name, version)
            .map_or(core::ptr::null_mut(), |value| value as *mut u8)
    })
    .unwrap_or(core::ptr::null_mut())
}

/// `dlerror`.
#[unsafe(no_mangle)]
pub extern "C" fn dlerror() -> *const u8 {
    with_loader(|loader| {
        loader
            .dlerror()
            .map_or(core::ptr::null(), |bytes| bytes.as_ptr())
    })
    .unwrap_or(core::ptr::null())
}

/// `dladdr`.
#[unsafe(no_mangle)]
pub extern "C" fn dladdr(address: usize, info: *mut u8) -> i32 {
    if info.is_null() {
        return 0;
    }
    let Some(id) = with_loader(|loader| loader.dladdr(address)).flatten() else {
        return 0;
    };
    let Some((base, name)) = with_loader(|loader| {
        loader.object(id).map(|object| {
            (
                object.mapped.base as usize,
                object
                    .names
                    .first()
                    .map_or(core::ptr::null(), |name| name.as_bytes().as_ptr()),
            )
        })
    })
    .flatten() else {
        return 0;
    };
    // `Dl_info` is `{ fname, fbase, sname, saddr }`.
    // SAFETY: the caller supplies a writable `Dl_info` as four pointer-sized words.
    unsafe {
        let words = info as *mut usize;
        *words = name as usize;
        *words.add(1) = base;
        *words.add(2) = 0;
        *words.add(3) = 0;
    }
    1
}

/// `dlinfo`.
#[unsafe(no_mangle)]
pub extern "C" fn dlinfo(handle: *mut u8, request: i32, argument: *mut u8) -> i32 {
    with_loader(|loader| {
        let id = if handle as usize == 0 {
            loader.scope.main
        } else {
            match handle_id(handle) {
                Some(id) if id != RTLD_NEXT => id,
                _ => {
                    loader.error.set(format_args!("dlinfo: invalid handle"));
                    return -1;
                }
            }
        };
        if request != RTLD_DI_LINKMAP {
            loader.error.set(format_args!("dlinfo: invalid request"));
            return -1;
        }
        if argument.is_null() {
            loader.error.set(format_args!("dlinfo: invalid argument"));
            return -1;
        }
        let Some(map) = loader.linkmap_for(id) else {
            loader.error.set(format_args!("dlinfo: invalid handle"));
            return -1;
        };
        // SAFETY: RTLD_DI_LINKMAP's argument is a writable `struct link_map *` slot; the
        // pointer addresses the loader's live link-map table for the process lifetime.
        unsafe { argument.cast::<*mut crate::rdebug::LinkMap>().write(map) };
        0
    })
    .unwrap_or(-1)
}

/// `dl_iterate_phdr`.
#[unsafe(no_mangle)]
pub extern "C" fn dl_iterate_phdr(
    callback: Option<extern "C" fn(*mut u8, usize, *mut u8) -> i32>,
    data: *mut u8,
) -> i32 {
    let Some(callback) = callback else {
        return 0;
    };
    if !READY.load(Ordering::Acquire) {
        return 0;
    }
    LOADER_SPIN.acquire();
    let ids = loader().iterate_ids();
    let mut result = 0;
    for id in ids.into_iter().flatten() {
        // FreeBSD `dl_iterate_phdr`: hold the object, release the binding lock, call the
        // callback and reacquire the lock before moving to the next object.
        let Some(info) = loader().dl_phdr_info(id) else {
            continue;
        };
        loader().hold_object(id);
        let mut copy = info;
        let status = call_without_lock(&LOADER_SPIN, || {
            callback(
                &mut copy as *mut crate::phdr::DlPhdrInfo as *mut u8,
                core::mem::size_of::<crate::phdr::DlPhdrInfo>(),
                data,
            )
        });
        loader().unhold_object(id);
        if status != 0 {
            result = status;
            break;
        }
    }
    LOADER_SPIN.release();
    result
}

/// `_rtld_error_str`.
#[unsafe(no_mangle)]
pub extern "C" fn _rtld_error_str() -> *const u8 {
    with_loader(|loader| loader.error.as_bytes().as_ptr()).unwrap_or(core::ptr::null())
}

/// `_rtld_allocate_tls`.
#[unsafe(no_mangle)]
pub extern "C" fn _rtld_allocate_tls(old: *mut u8, _new_size: usize) -> *mut u8 {
    old
}

/// `_rtld_free_tls`.
///
/// Raven's `pthread_exit`/`pthread_join` own the dynamic TLS block lifetime: the thread teardown
/// reads the DTV from the TCB and releases every side mapping (FreeBSD `rtld.c::free_tls`). This
/// legacy entry cannot identify a caller's static TLS range, so it must not walk an arbitrary
/// pointer; it reports success and leaves the teardown to the thread that owns the mapping.
#[unsafe(no_mangle)]
pub extern "C" fn _rtld_free_tls(_ptr: *mut u8, _size: usize) -> i32 {
    0
}

/// `_rtld_get_stack_prot`.
#[unsafe(no_mangle)]
pub extern "C" fn _rtld_get_stack_prot() -> usize {
    0
}

/// `_rtld_set_dlerror_slot`.
#[unsafe(no_mangle)]
pub extern "C" fn _rtld_set_dlerror_slot(_slot: *mut u8) {}

/// `r_debug_state`.
#[unsafe(no_mangle)]
pub extern "C" fn r_debug_state() {}

/// `_r_debug_postinit`.
#[unsafe(no_mangle)]
pub extern "C" fn _r_debug_postinit() {}

/// `_rtld_version`.
#[unsafe(no_mangle)]
pub static _rtld_version: u32 = 1;

/// The installed forwarding table.
static TABLE: RtldTable = RtldTable {
    version: RtldTable::VERSION,
    size: RtldTable::SIZE,
    dlopen,
    dlclose,
    dlsym,
    dlvsym,
    dlerror,
    dladdr,
    dlinfo,
    dl_iterate_phdr,
};

/// The Raven private install hook (a libc export, not a loader export).
pub const INSTALL: &[u8] = b"__rl_dl_install";

/// Keep the unused public constants reachable for the export-set gate.
pub const RTLD_DEFAULT_ID: ObjId = RTLD_DEFAULT;
