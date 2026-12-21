// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! Process start: `__raven_libc_start`, the C8 stack parse and the fifteen ordered steps of
//! `donor-map/10` 3.12.2, costed by `donor-map/16` 3.A.9.1.
//!
//! The entry objects (`crt1.o`, `Scrt1.o`, `rcrt1.o`) call this one function with five
//! arguments (C61 4.2, RD-new 1):
//!
//! * `sp0`: the C8 stack (`CONTRACTS.md` C8);
//! * `rtld_fini`: the loader exit hook, or 0 (static and static-PIE);
//! * `iplt_start`, `iplt_end`: the static `IRELATIVE` range, or 0, 0;
//! * `entry`: the program entry (`main`) address from the crt object. Passing it explicitly
//!   keeps the shared libc free of a strong undefined `main`; a program with its own entry
//!   (the Rust PIE `_start`) never calls this function.
//!
//! The function is split into a stage 1 that owns the parsed auxiliary vector and a stage 2
//! that runs the constructors and `main`, so the auxv frame does not stay live for the life of
//! the program (musl `__libc_start_main.c:77-97`).
//!
//! No work beyond the fifteen steps happens here (`BP-1`): no allocation, no file access, no
//! environment lookup, no locale, no stdio. Everything else starts lazily.

use core::ffi::{c_int, c_void};

use core::sync::atomic::{AtomicUsize, Ordering};

use raven_libc_abi::generated::signal::{SIG_SETMASK, SIGCHLD};
use raven_libc_signal::SigSet;
use raven_libc_signal::dispositions::Disposition;
use raven_libc_signal::sigaction_abi::KernelSigAction;

/// Maximum accepted `argc`; a larger word is a malformed C8 stack.
const MAX_ARGC: usize = 4096;
/// Maximum accepted environment entries; a larger array is malformed.
const MAX_ENV: usize = 4096;

/// `AT_EXECFN`: the executed path string.
const AT_EXECFN: usize = 31;
/// `AT_PAGESZ`: the page size.
const AT_PAGESZ: usize = 6;
/// `AT_CLKTCK`: clock ticks per second.
const AT_CLKTCK: usize = 17;
/// `AT_RANDOM`: 16 random bytes.
const AT_RANDOM: usize = 25;
/// Bytes the kernel publishes for `AT_RANDOM`.
const RANDOM_BYTES: usize = 16;
/// `AT_PHDR`: the program-header table address (`PG-50` publishes it).
const AT_PHDR: usize = 3;
/// `AT_BASE`: the interpreter load bias.
const AT_BASE: usize = 7;
/// `AT_ENTRY`: the program entry point.
const AT_ENTRY: usize = 9;
/// `AT_PHENT`: the size of one program-header entry.
const AT_PHENT: usize = 4;
/// `AT_PHNUM`: the number of program headers.
const AT_PHNUM: usize = 5;
/// `AT_HWCAP`: CPU feature bits (the AArch64/RISC-V IFUNC argument and C67 `getisax`).
const AT_HWCAP: usize = 16;
/// `AT_HWCAP2`: the second CPU feature word (C67 `getisax`).
const AT_HWCAP2: usize = 26;
/// `AT_SECURE`: the kernel's setuid/setgid decision (S882, audit L-02).
const AT_SECURE: usize = 23;
/// `AT_UID`: the real user id the kernel published (the secure-state fallback).
const AT_UID: usize = 11;
/// `AT_EUID`: the effective user id the kernel published.
const AT_EUID: usize = 12;
/// `AT_GID`: the real group id the kernel published.
const AT_GID: usize = 13;
/// `AT_EGID`: the effective group id the kernel published.
const AT_EGID: usize = 14;
/// `AT_RAVEN_FDMAP`: the mapped `RFDM` inheritance block (`PG-50`).
const AT_RAVEN_FDMAP: usize = 0x7003;
/// `AT_RAVEN_FDMAP_N`: the number of entries in the inheritance block.
const AT_RAVEN_FDMAP_N: usize = 0x7004;
/// `AT_RAVEN_CWD`: the child working-directory string pointer (K165).
const AT_RAVEN_CWD: usize = 0x7005;
/// `AT_RAVEN_ABI`: the ABI revision the spawner wrote (`PG-50`).
const AT_RAVEN_ABI: usize = 0x7006;
/// `AT_RAVEN_SIGMASK`: the mapped child signal mask (S940/S970).
const AT_RAVEN_SIGMASK: usize = 0x7008;
/// `AT_RAVEN_SIGDEFAULT`: the mapped signals reset to `SIG_DFL` (`POSIX_SPAWN_SETSIGDEF`).
const AT_RAVEN_SIGDEFAULT: usize = 0x7009;
/// `AT_RAVEN_SIGIGNORE`: the mapped set of signals the parent ignored.
const AT_RAVEN_SIGIGNORE: usize = 0x700A;
/// First Raven-private key; the eight slots live at `key - 0x7000 + 56`.
const AT_RAVEN_FIRST: usize = 0x7001;
/// Last Raven-private key of the first block.
const AT_RAVEN_LAST: usize = 0x7007;
/// The Raven block starts at this slot of the 64-entry table.
const RAVEN_SLOT_BASE: usize = 56;
/// `AT_NULL`.
const AT_NULL: usize = 0;

/// `DT_*` and `PT_*` values are not used here; the static IRELATIVE range is a table of
/// `Elf64_Rela` records with `R_*_IRELATIVE` type numbers.
#[cfg(target_arch = "x86_64")]
const REL_IRELATIVE: usize = 37;
#[cfg(target_arch = "aarch64")]
const REL_IRELATIVE: usize = 1032;
#[cfg(target_arch = "riscv64")]
const REL_IRELATIVE: usize = 58;

/// `_IFUNC_ARG_HWCAP`: the AArch64/RISC-V "second argument is an `ifunc_arg_t`" bit.
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
const IFUNC_ARG_HWCAP: usize = 1 << 62;

/// The stack values stage 1 parsed.
struct StartStack {
    argc: usize,
    argv: *const *const u8,
    envp: *const *const u8,
    auxv: *const usize,
}

/// The three mapped signal sets of the spawn attribute page; zero means the key is absent.
struct SpawnSignalPage {
    sigmask: usize,
    sigdefault: usize,
    ignored: usize,
}

/// The start-stack words the secure-execution decision needs; `None` means the key is absent.
struct SecurityAux {
    secure: Option<bool>,
    uid: Option<usize>,
    euid: Option<usize>,
    gid: Option<usize>,
    egid: Option<usize>,
}

/// The page size from `AT_PAGESZ`, default 4096 (`C54` has no startup block yet; C61 RD-new).
static PAGE_SIZE: AtomicUsize = AtomicUsize::new(4096);
/// `CLK_TCK` from `AT_CLKTCK`, default 100.
static CLK_TCK: AtomicUsize = AtomicUsize::new(100);
/// The `AT_RANDOM` pointer, or 0.
static RANDOM_POINTER: AtomicUsize = AtomicUsize::new(0);
/// `AT_EXECFN` from the auxiliary vector; valid only when the matching mask bit is set.
static SAVED_EXECFN: AtomicUsize = AtomicUsize::new(0);
/// `AT_HWCAP` from the auxiliary vector.
static SAVED_HWCAP: AtomicUsize = AtomicUsize::new(0);
/// `AT_HWCAP2` from the auxiliary vector.
static SAVED_HWCAP2: AtomicUsize = AtomicUsize::new(0);
/// `AT_PHDR` from the auxiliary vector (`PG-50`).
static SAVED_PHDR: AtomicUsize = AtomicUsize::new(0);
/// `AT_PHENT` from the auxiliary vector (`PG-50`).
static SAVED_PHENT: AtomicUsize = AtomicUsize::new(0);
/// `AT_PHNUM` from the auxiliary vector (`PG-50`).
static SAVED_PHNUM: AtomicUsize = AtomicUsize::new(0);
/// `AT_BASE` from the auxiliary vector (the interpreter load bias).
static SAVED_BASE: AtomicUsize = AtomicUsize::new(0);
/// `AT_ENTRY` from the auxiliary vector.
static SAVED_ENTRY: AtomicUsize = AtomicUsize::new(0);
/// Presence bits for `AT_EXECFN`, `AT_HWCAP` and `AT_HWCAP2` (a present zero is not absent).
static SAVED_AUX_MASK: AtomicUsize = AtomicUsize::new(0);

/// The process page size recorded at start.
#[allow(dead_code)] // consumed by the platform and allocator crates as they gain startup wiring
pub(crate) fn page_size() -> usize {
    PAGE_SIZE.load(Ordering::Relaxed)
}

/// The process clock tick rate recorded at start.
#[allow(dead_code)] // consumed by the time crate as it gains startup wiring
pub(crate) fn clk_tck() -> usize {
    CLK_TCK.load(Ordering::Relaxed)
}

/// The `AT_RANDOM` pointer recorded at start, or 0.
#[allow(dead_code)] // consumed by the random and stack-protector crates
pub(crate) fn random_pointer() -> usize {
    RANDOM_POINTER.load(Ordering::Relaxed)
}

/// The program-header table address recorded at start, or 0 (`AT_PHDR`).
pub(crate) fn phdr() -> usize {
    SAVED_PHDR.load(Ordering::Relaxed)
}

/// The size of one program-header entry recorded at start, or 0 (`AT_PHENT`).
pub(crate) fn phent() -> usize {
    SAVED_PHENT.load(Ordering::Relaxed)
}

/// The program-header count recorded at start, or 0 (`AT_PHNUM`).
pub(crate) fn phnum() -> usize {
    SAVED_PHNUM.load(Ordering::Relaxed)
}

/// The interpreter load bias recorded at start, or 0 (`AT_BASE`).
pub(crate) fn base() -> usize {
    SAVED_BASE.load(Ordering::Relaxed)
}

/// The program entry point recorded at start, or 0 (`AT_ENTRY`).
pub(crate) fn entry() -> usize {
    SAVED_ENTRY.load(Ordering::Relaxed)
}

/// One saved auxiliary value for the Solaris identity calls (C67 `getexecname`/`getisax`).
///
/// The start path copies the value and a presence bit so a present zero (`AT_HWCAP` can be 0)
/// is distinct from an absent key (`PG-50`/`PG-51`).
#[cfg(feature = "personality-solaris")]
pub(crate) fn saved_aux(key: usize) -> Option<usize> {
    let mask = SAVED_AUX_MASK.load(Ordering::Relaxed);
    match key {
        AT_EXECFN if mask & 1 != 0 => Some(SAVED_EXECFN.load(Ordering::Relaxed)),
        AT_HWCAP if mask & 2 != 0 => Some(SAVED_HWCAP.load(Ordering::Relaxed)),
        AT_HWCAP2 if mask & 4 != 0 => Some(SAVED_HWCAP2.load(Ordering::Relaxed)),
        _ => None,
    }
}

/// The stack-guard seed from the kernel's `AT_RANDOM` word.
///
/// A missing pointer or an all-zero word is not a qualified seed. The start path must not
/// install either as the process guard: a predictable canary is equivalent to no canary, so
/// the caller follows the constrained failure path instead. The raw word is used unchanged;
/// the SSP consumer owns any terminator-byte convention.
fn guard_seed(random_address: usize) -> Option<usize> {
    if random_address == 0 {
        return None;
    }
    let mut bytes = [0u8; RANDOM_BYTES];
    // SAFETY: the kernel or the spawner publishes AT_RANDOM as 16 readable bytes on the
    // initial stack; the pointer is non-zero and the copy is exactly that length.
    unsafe {
        core::ptr::copy_nonoverlapping(
            random_address as *const u8,
            bytes.as_mut_ptr(),
            RANDOM_BYTES,
        );
    }
    let word = usize::from_ne_bytes(*bytes.first_chunk()?);
    (word != 0).then_some(word)
}

unsafe extern "C" {
    /// The one main-thread initialisation of C64 (`src/pthread/__raven_init_main_thread.rs`).
    fn __raven_init_main_thread(auxv: *const usize, canary: usize);

    /// `yes`/`no` owner of the environment block; C41 provides the storage.
    static mut environ: *mut *mut u8;
    /// The full program name.
    static mut __progname_full: *const u8;
    /// The basename of the program name.
    static mut __progname: *const u8;
    /// The GNU full program name.
    static mut program_invocation_name: *const u8;
    /// The GNU basename of the program name.
    static mut program_invocation_short_name: *const u8;

    /// The weak no-op constructor (absent in the modern toolchain).
    fn _init();
}

// The constructor/finaliser symbols are linker-defined; `.weak` makes a missing array empty
// instead of a link error (the `A-ld-20` convention: an absent entry is 0, never called).
// `__rl_init_hook` reads the `_init` address in assembly: a Rust comparison of a weak
// function symbol is folded to "non-null" by the optimiser.
core::arch::global_asm!(
    ".weak __preinit_array_start",
    ".weak __preinit_array_end",
    ".weak __init_array_start",
    ".weak __init_array_end",
    ".weak _init",
);

#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    ".text",
    ".globl __rl_init_hook",
    ".type __rl_init_hook,@function",
    "__rl_init_hook:",
    "mov _init@GOTPCREL(%rip),%rax",
    "ret",
    options(att_syntax),
);

#[cfg(target_arch = "aarch64")]
core::arch::global_asm!(
    ".text",
    ".globl __rl_init_hook",
    ".type __rl_init_hook,%function",
    "__rl_init_hook:",
    "adrp x0, :got:_init",
    "ldr x0, [x0, :got_lo12:_init]",
    "ret",
);

#[cfg(target_arch = "riscv64")]
core::arch::global_asm!(
    ".text",
    ".globl __rl_init_hook",
    ".type __rl_init_hook,%function",
    "__rl_init_hook:",
    "1:",
    "auipc a0, %got_pcrel_hi(_init)",
    "ld a0, %pcrel_lo(1b)(a0)",
    "ret",
);

unsafe extern "C" {
    /// The runtime address of the weak `_init`, or 0 when absent.
    fn __rl_init_hook() -> usize;
}

/// The one start function of every program.
///
/// # Safety
///
/// `sp0` must be the C8 stack pointer the kernel or `spawn` built, the two `iplt` words the
/// static `IRELATIVE` range of the link (or 0, 0), and `entry` the program's `main` address.
/// Only `crt1.o`, `Scrt1.o` and `rcrt1.o` call this, with exactly those values.
#[unsafe(no_mangle)]
#[inline(never)]
pub unsafe extern "C" fn __raven_libc_start(
    sp0: *const usize,
    rtld_fini: usize,
    iplt_start: usize,
    iplt_end: usize,
    entry: usize,
) -> ! {
    // STEP 1: parse the C8 stack; a broken argv terminator is a hard start error.
    // SAFETY: the entry object passes the C8 stack pointer; the parser bounds every read.
    let stack = match unsafe { parse_stack(sp0) } {
        Some(stack) => stack,
        None => {
            // SAFETY: DEBUG_WRITE is the kernel's diagnostic sink and the message is static.
            let _ = raven_libc_sys::sys::debug_write(b"libc: bad argv\n");
            raven_libc_sys::sys::exit(127)
        }
    };

    // STEP 2: `environ` is the environment array itself, never a copy.
    // SAFETY: the parser found the NUL-terminated environment array of the C8 stack.
    unsafe {
        environ = stack.envp as *mut *mut u8;
    }

    // STEP 3: fill the 64-slot auxiliary table on the stack; the Raven keys use the eight
    // slots at 56..64 (`key - 0x7000 + 56`).
    let mut aux = [0usize; 64];
    let mut security = SecurityAux {
        secure: None,
        uid: None,
        euid: None,
        gid: None,
        egid: None,
    };
    let mut spawn_signals = SpawnSignalPage {
        sigmask: 0,
        sigdefault: 0,
        ignored: 0,
    };
    // SAFETY: the parser found the `(key, value)` pairs and their `(0, 0)` terminator.
    let aux_present = unsafe { fill_auxv(stack.auxv, &mut aux, &mut security, &mut spawn_signals) };

    // STEP 4: the five program-name aliases point into `argv`; no string is copied.
    // SAFETY: `argv[0]` is a NUL-terminated C8 string when `argc > 0`, and `AT_EXECFN` is one
    // otherwise; the fallback is a static empty string.
    unsafe {
        set_program_names(&stack, &aux);
    }

    // STEP 5: page size, clock ticks and the random pointer, in that order.
    // The secure-execution state is captured first: the environment is adopted lazily, but no
    // `getenv`/`secure_getenv`/`getauxval` can run before the start path returns (S882 L-02).
    raven_libc_stdlib::env::capture_at_secure(raven_libc_stdlib::env::secure_from_aux(
        security.secure,
        security.uid,
        security.euid,
        security.gid,
        security.egid,
    ));
    let pagesz = if aux_value(&aux, AT_PAGESZ) == 0 {
        4096
    } else {
        aux_value(&aux, AT_PAGESZ)
    };
    PAGE_SIZE.store(pagesz, Ordering::Relaxed);
    CLK_TCK.store(
        if aux_value(&aux, AT_CLKTCK) == 0 {
            100
        } else {
            aux_value(&aux, AT_CLKTCK)
        },
        Ordering::Relaxed,
    );
    RANDOM_POINTER.store(aux_value(&aux, AT_RANDOM), Ordering::Relaxed);
    SAVED_EXECFN.store(aux_value(&aux, AT_EXECFN), Ordering::Relaxed);
    SAVED_HWCAP.store(aux_value(&aux, AT_HWCAP), Ordering::Relaxed);
    SAVED_HWCAP2.store(aux_value(&aux, AT_HWCAP2), Ordering::Relaxed);
    SAVED_PHDR.store(aux_value(&aux, AT_PHDR), Ordering::Relaxed);
    SAVED_PHENT.store(aux_value(&aux, AT_PHENT), Ordering::Relaxed);
    SAVED_PHNUM.store(aux_value(&aux, AT_PHNUM), Ordering::Relaxed);
    SAVED_BASE.store(aux_value(&aux, AT_BASE), Ordering::Relaxed);
    SAVED_ENTRY.store(aux_value(&aux, AT_ENTRY), Ordering::Relaxed);
    SAVED_AUX_MASK.store(aux_present, Ordering::Release);
    // A protected image never runs with a zero or absent guard: the start fails closed with a
    // fixed diagnostic instead of installing a predictable canary. The bootstrap PID 1 is a
    // no_std program and does not link this start path, so it cannot reach this decision.
    let canary = match guard_seed(aux_value(&aux, AT_RANDOM)) {
        Some(canary) => canary,
        None => {
            // SAFETY: DEBUG_WRITE is the kernel's diagnostic sink and the message is static.
            let _ = raven_libc_sys::sys::debug_write(b"libc: no qualified AT_RANDOM\n");
            raven_libc_sys::sys::exit(127)
        }
    };

    // STEP 6: a static non-PIE executable owns its `IRELATIVE` range; `Scrt1` and `rcrt1` pass
    // 0, 0 because the loader or the self-relocator already applied it.
    // SAFETY: the linker produced the range and `ld.lld` defines the two bounds.
    unsafe {
        apply_static_irelative(iplt_start, iplt_end, &aux);
    }

    // STEP 7: the main thread; after this call `errno` and TLS work (C64).
    // SAFETY: `auxv` is the C8 auxiliary array and `canary` its first `AT_RANDOM` word.
    unsafe {
        __raven_init_main_thread(stack.auxv, canary);
    }

    // STEP 8: the global stack-protector word (a plain store; no entropy syscall, R-17).
    // The shell owns the symbol; this is the once-per-process write of the start path.
    crate::stack_guard::set(canary);

    // STEP 9: the Raven ABI revision; absent is accepted (a static first process), a mismatch
    // is a hard error with a fixed diagnostic.
    if aux_value(&aux, raven_slot(AT_RAVEN_ABI)) != 0
        && aux_value(&aux, raven_slot(AT_RAVEN_ABI)) != raven_libc_sys::ABI_VERSION as usize
    {
        // SAFETY: DEBUG_WRITE writes the static message to the kernel diagnostic sink.
        let _ = raven_libc_sys::sys::debug_write(b"libc: bad ABI\n");
        raven_libc_sys::sys::exit(127)
    }

    // STEP 9b: record the descriptors the spawner transferred into this process. The block is
    // mapped before the first thread starts; the platform consumes it, and adopts the standard
    // descriptors, on the first fd use. Building the fd table and its allocator lazily keeps
    // them out of the static start graph.
    crate::ffi::platform::set_startup_cwd(aux_value(&aux, raven_slot(AT_RAVEN_CWD)));
    crate::ffi::platform::set_startup_fdmap(
        aux_value(&aux, raven_slot(AT_RAVEN_FDMAP)),
        aux_value(&aux, raven_slot(AT_RAVEN_FDMAP_N)),
    );

    // STEP 9c: apply the spawn attribute page after the startup fdmap and before the
    // constructors run. FreeBSD `lib/libc/gen/posix_spawn.c::process_spawnattr` sets the
    // caller/attribute mask and resets the `POSIX_SPAWN_SETSIGDEF` signals; the ignored set is
    // the parent's dispositions carried across the spawn. `execsigs` resets an inherited
    // `SIGCHLD` ignore to the default action.
    if apply_spawn_signals(&spawn_signals).is_err() {
        // SAFETY: DEBUG_WRITE is the kernel's diagnostic sink and the message is static.
        let _ = raven_libc_sys::sys::debug_write(b"libc: bad spawn signals\n");
        raven_libc_sys::sys::exit(127)
    }

    // STEP 10: the console adoption is part of the same lazy platform startup.

    // STEP 11: stdio, locale, time zone, resolver, nss, the allocator and regex are lazy:
    // nothing runs here (`BP-1`, `R-17`, `R-19`, `R-28`).

    // Steps 12-15 run in stage 2 so this frame, with the auxiliary table, is gone before the
    // program's constructors and `main`.
    // SAFETY: the C8 arrays outlive the process, `rtld_fini` is the loader's hook or 0, and
    // `entry` is the `main` address the crt object passed.
    unsafe { stage2(stack.argc, stack.argv, stack.envp, rtld_fini, entry) }
}

/// The loader-installed dependency initialiser (0 for a static executable).
static RTLD_STARTUP_INIT: AtomicUsize = AtomicUsize::new(0);

/// Install the loader's dependency-first initialiser callback.
///
/// The loader calls this before the program entry. `__raven_libc_start` runs the callback
/// after the main thread, the inherited descriptor map and the spawn signal state are
/// installed, so a dependency constructor sees the runtime it was linked against. FreeBSD
/// `objlist_call_init` runs from rtld because rtld owns the initial TCB there; Raven's libc
/// owns those child facts, so the pass is deferred to this point.
#[unsafe(no_mangle)]
pub extern "C" fn __rl_ld_set_startup_init(run: extern "C" fn()) {
    RTLD_STARTUP_INIT.store(run as usize, Ordering::Release);
}

/// Run the loader's dependency-first initialiser pass once the child state is ready.
fn run_loader_startup_inits() {
    // The loader resolves this hook by name; keep the definition in the shared image even
    // though libc itself never calls it directly.
    core::hint::black_box(__rl_ld_set_startup_init as *const ());
    let entry = RTLD_STARTUP_INIT.load(Ordering::Acquire);
    if entry == 0 {
        return;
    }
    // SAFETY: the loader stored a no-argument C function it owns for the process lifetime.
    let run: extern "C" fn() = unsafe { core::mem::transmute(entry) };
    run();
}

/// Install every strong hook of the shell, then the optional float plug-in.
///
/// `__raven_libc_start` calls this once before the constructors. Programs that bring their own
/// `_start` (the hostrun fixtures) call it directly. The hook cells are function pointers, so no
/// allocation, file access or environment lookup happens here (`BP-1`, `R-17`).
#[unsafe(no_mangle)]
pub extern "C" fn __raven_libc_init() {
    crate::hooks::install_all();
    // SAFETY: the restart hook is a static function that only reads the signal area's
    // `__eintr_valid_flag`; it stays valid for the process lifetime.
    unsafe { raven_libc_sys::cancel::install_eintr_hook(eintr_restart) };
    install_float_hook();
    // The C `stdin`/`stdout`/`stderr` data symbols must be valid before the program's
    // constructors run; attaching the static buffers does not allocate or open a file.
    crate::stdio::streams::init();
}

/// The class-R restart decision: retry after `EINTR` unless a handler was installed without
/// `SA_RESTART`.
///
/// musl's `__eintr_valid_flag` and FreeBSD's `sigact_flag_test(act, SA_RESTART)` are the same
/// decision at this boundary: a signal with only restarting handlers does not make a blocking
/// call return `EINTR`.
///
/// # Safety
///
/// Installed as a `raven_libc_sys::cancel` function pointer and called from an interrupted
/// wrapper; it only reads the signal area's static flag.
unsafe fn eintr_restart() -> raven_libc_sys::cancel::RestartAction {
    if raven_libc_signal::action::eintr_valid() {
        raven_libc_sys::cancel::RestartAction::Return
    } else {
        raven_libc_sys::cancel::RestartAction::Restart
    }
}

// The float-digit plug-in (R-13, mechanism M2) lives in `hooks/fmt_float.rs` and pulls
// `raven-libc-dtoa`. A weak reference alone lets `--gc-sections` drop the definition, which
// leaves the hook cell at its dummy and prints `*float*` for every conversion. Reference it
// strongly: the member is in the libc archive, so a program that links this start object gets
// the real digits.
unsafe extern "C" {
    fn __rl_fmt_float_impl();
}

/// Install the optional float-digit hook when the program linked its strong member.
#[inline(never)]
fn install_float_hook() {
    let entry = __rl_fmt_float_impl as *const ();
    if entry.is_null() {
        return;
    }
    // SAFETY: a non-null entry means the linker pulled `hooks/fmt_float.rs`; its
    // `__rl_fmt_float_impl` has the Rust ABI and argument layout of the hook type, and the
    // weak reference only resolves to that definition.
    let hook = unsafe {
        core::mem::transmute::<*const (), crate::stdio::vprintf::__rl_fmt_float::Hook>(entry)
    };
    // Call the cell directly: routing through a `hooks/fmt_float.rs` helper would pull that
    // optional member (and dtoa) whenever the start object is linked.
    crate::stdio::vprintf::__rl_fmt_float::install(Some(hook));
}

/// Steps 12-15: constructors, `errno`, `main`, `exit`.
///
/// # Safety
///
/// `argv` and `envp` come from the C8 stack parse and stay mapped for the process lifetime.
#[inline(never)]
unsafe fn stage2(
    argc: usize,
    argv: *const *const u8,
    envp: *const *const u8,
    rtld_fini: usize,
    entry: usize,
) -> ! {
    // STEP 12: the constructor arrays run below; the step-13 registration is made first so the
    // finaliser is the oldest exit entry and therefore runs last (10-13).
    // STEP 13: register the finaliser: the `.fini_array` runner for a static executable, or
    // the loader's exit hook when the loader passed one (G-12). The shell registers through its
    // own registry; `__cxa_atexit` remains the C ABI entry for compiler-generated objects.
    // The strong exit-handler hook of C60's weak cell is installed first: without it the cell
    // keeps its no-op dummy and `exit` would skip every registered handler.
    __raven_libc_init();
    if rtld_fini == 0 {
        // The `__rl_fini_array` callback has the C `__cxa_atexit` shape; the registry is the
        // shell's process instance and accepts a NULL object handle.
        let _ = crate::exit_registry::register_cxa(
            Some(crate::hooks::fini_array::__rl_fini_array),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
    } else {
        // SAFETY: the loader passes a `void (*)(void)`; the callback is never called with the
        // argument word, so the cast is the psABI convention of `crt1`.
        let hook: extern "C" fn(*mut c_void) = unsafe { core::mem::transmute(rtld_fini) };
        let _ = crate::exit_registry::register_cxa(
            Some(hook),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
    }
    // STEP 12 (continued): `.preinit_array`, `_init` and `.init_array`, each entry called as
    // `fn(argc, argv, envp)`; entries 0, 1 and -1 are placeholders (A-ld-20).
    // SAFETY: the linker symbols bound the arrays and every entry came from a constructor
    // section of this executable; the weak `_init` is 0 when absent.
    unsafe {
        run_constructor_arrays(argc, argv, envp);
    }

    // STEP 14: the initial `errno` value is zero.
    raven_libc_sys::errno::set_errno(0);

    // STEP 15: run the entry the crt passed and leave through the stdlib `exit`. The pointer is
    // the program's `main`; libc itself no longer references a strong `main`, so a Rust PIE that
    // never calls this start path loads without one.
    // SAFETY: the crt passes the address of a function with the C `main` signature; `argv` and
    // `envp` are the C8 arrays.
    let main: extern "C" fn(c_int, *const *const u8, *const *const u8) -> c_int =
        unsafe { core::mem::transmute(entry) };
    let code = main(argc as c_int, argv, envp);
    crate::stdlib::exit::trace(b"stage2-main=", code as usize);
    crate::stdlib::exit::exit(code)
}

/// Parse the C8 stack at `sp0`; `None` means a malformed stack.
///
/// # Safety
///
/// `sp0` must point at a readable C8 stack or be null/misaligned.
unsafe fn parse_stack(sp0: *const usize) -> Option<StartStack> {
    if sp0.is_null() || !(sp0 as usize).is_multiple_of(core::mem::align_of::<usize>()) {
        return None;
    }
    // SAFETY: `sp0` is non-null and aligned and names the first stack word.
    let argc = unsafe { *sp0 };
    if argc > MAX_ARGC {
        return None;
    }
    let argv = sp0.wrapping_add(1) as *const *const u8;
    // SAFETY: the C8 layout has `argc` argv words followed by the NULL terminator.
    if !unsafe { *argv.add(argc) }.is_null() {
        return None;
    }
    let envp = argv.wrapping_add(argc.wrapping_add(1));
    let mut count = 0usize;
    while count < MAX_ENV {
        // SAFETY: the environment array is NUL-terminated; the scan stops at that word.
        if unsafe { *envp.add(count) }.is_null() {
            break;
        }
        count = count.wrapping_add(1);
    }
    if count == MAX_ENV {
        return None;
    }
    let auxv = envp.wrapping_add(count.wrapping_add(1)) as *const usize;
    Some(StartStack {
        argc,
        argv,
        envp,
        auxv,
    })
}

/// Zero the table and copy every `(key, value)` pair the self-relocator and start need.
///
/// The secure-execution keys are recorded with their presence: a published zero (`AT_UID` 0 is
/// root, `AT_SECURE` 0 is an ordinary exec) is not the same as an absent key.
///
/// # Safety
///
/// `auxv` must be the C8 auxiliary array terminated by `(0, 0)`.
unsafe fn fill_auxv(
    auxv: *const usize,
    table: &mut [usize; 64],
    security: &mut SecurityAux,
    signals: &mut SpawnSignalPage,
) -> usize {
    let mut index = 0usize;
    let mut present = 0usize;
    loop {
        // SAFETY: the auxv array is a terminated sequence of pairs.
        let key = unsafe { *auxv.add(index) };
        if key == AT_NULL {
            break;
        }
        // SAFETY: the value word follows the key.
        let value = unsafe { *auxv.add(index.wrapping_add(1)) };
        match key {
            AT_EXECFN => present |= 1,
            AT_HWCAP => present |= 2,
            AT_HWCAP2 => present |= 4,
            AT_SECURE => security.secure = Some(value != 0),
            AT_UID => security.uid = Some(value),
            AT_EUID => security.euid = Some(value),
            AT_GID => security.gid = Some(value),
            AT_EGID => security.egid = Some(value),
            AT_RAVEN_SIGMASK => signals.sigmask = value,
            AT_RAVEN_SIGDEFAULT => signals.sigdefault = value,
            AT_RAVEN_SIGIGNORE => signals.ignored = value,
            _ => {}
        }
        if key < table.len() {
            if let Some(slot) = table.get_mut(key) {
                *slot = value;
            }
        } else if (AT_RAVEN_FIRST..=AT_RAVEN_LAST).contains(&key) {
            let slot = key.wrapping_sub(0x7000).wrapping_add(RAVEN_SLOT_BASE);
            if let Some(cell) = table.get_mut(slot) {
                *cell = value;
            }
        }
        index = index.wrapping_add(2);
    }
    present
}

/// One table value; absent keys read as 0.
fn aux_value(table: &[usize; 64], key: usize) -> usize {
    match table.get(key) {
        Some(value) => *value,
        None => 0,
    }
}

/// The table slot of a Raven key (`0x7001..=0x7007` -> 57..=63).
fn raven_slot(key: usize) -> usize {
    key.wrapping_sub(0x7000).wrapping_add(RAVEN_SLOT_BASE)
}

/// The largest signal number the kernel signal model supports (`SIGRTMAX`).
const SPAWN_SIGNAL_LIMIT: i32 = raven_libc_signal::SIGRTMAX;

const _: () = assert!(core::mem::size_of::<SigSet>() == 128);

/// Apply the spawn attribute page to the child before its constructors and `main`.
///
/// The order follows the carrier and the donor: the parent's ignored dispositions are inherited
/// first, then the caller/attribute mask replaces the child mask, then `POSIX_SPAWN_SETSIGDEF`
/// resets its signals to `SIG_DFL`. The default reset must run after the inherited ignore so an
/// explicit reset wins. FreeBSD `sys/kern/kern_exec.c::execsigs` resets an inherited `SIGCHLD`
/// ignore to the default action, so that signal is not installed from the ignored set.
fn apply_spawn_signals(page: &SpawnSignalPage) -> Result<(), ()> {
    if page.sigmask == 0 && page.sigdefault == 0 && page.ignored == 0 {
        return Ok(());
    }
    if page.ignored != 0 {
        let ignored = read_signal_set(page.ignored)?;
        for signo in 1..=SPAWN_SIGNAL_LIMIT {
            if signo == SIGCHLD {
                continue;
            }
            if ignored.is_member(signo).unwrap_or(false)
                && !install_disposition(signo, &Disposition::IGNORE)
            {
                return Err(());
            }
        }
    }
    if page.sigmask != 0 {
        let sigmask = read_signal_set(page.sigmask)?;
        let word = sigmask.app_word();
        // FreeBSD `process_spawnattr` uses the unwrapped `__sys_sigprocmask` because the thread
        // library is in an undefined state after the spawn. Keep the TCB word in step with the
        // kernel's authoritative mask without taking the wrapper's kick path.
        if raven_libc_sys::signal::sigprocmask(SIG_SETMASK, Some(word), None).is_err() {
            return Err(());
        }
        raven_libc_signal::mask::set_mask(&raven_libc_signal::SysKernel, word);
    }
    if page.sigdefault != 0 {
        let defaults = read_signal_set(page.sigdefault)?;
        for signo in 1..=SPAWN_SIGNAL_LIMIT {
            if defaults.is_member(signo).unwrap_or(false)
                && !install_disposition(signo, &Disposition::DEFAULT)
            {
                return Err(());
            }
        }
    }
    Ok(())
}

/// Copy one mapped 128-byte signal set into the libc `sigset_t` layout.
fn read_signal_set(pointer: usize) -> Result<SigSet, ()> {
    if pointer == 0 {
        return Err(());
    }
    let mut raw = [0u8; 128];
    // SAFETY: the spawner mapped one 128-byte set at `pointer` in this process before the
    // first thread started; the copy reads exactly those bytes and retains no pointer.
    unsafe {
        core::ptr::copy_nonoverlapping(pointer as *const u8, raw.as_mut_ptr(), raw.len());
    }
    let mut words = [0u64; 16];
    for (word, chunk) in words.iter_mut().zip(raw.chunks_exact(8)) {
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(chunk);
        *word = u64::from_le_bytes(bytes);
    }
    Ok(SigSet(words))
}

/// Install one `SIG_DFL`/`SIG_IGN` disposition through the raw `SIGACTION` request.
///
/// The kernel is the delivery authority; the libc table mirror is updated only after the kernel
/// accepted the same action, matching the public `sigaction` path.
fn install_disposition(signo: i32, disposition: &Disposition) -> bool {
    let action = KernelSigAction {
        handler: disposition.handler,
        mask: [0; 2],
        flags: 0,
        restorer: 0,
    };
    // SAFETY: SIGACTION copies the 40-byte request from the live `action`; `signo` is in the
    // supported range and the old-action pointer is NULL.
    let raw = unsafe {
        raven_libc_sys::arch::syscall3(
            raven_abi::syscall::SIGACTION,
            signo as usize,
            &action as *const KernelSigAction as usize,
            0,
        )
    };
    if raw < 0 {
        return false;
    }
    let _ =
        raven_libc_signal::action::sigaction(&crate::signal::DISP, signo, Some(disposition), None);
    true
}

/// Set the five program-name aliases from `argv[0]`, else `AT_EXECFN`, else `""`.
///
/// # Safety
///
/// The chosen pointer must name a NUL-terminated C8 string or be 0.
unsafe fn set_program_names(stack: &StartStack, aux: &[usize; 64]) {
    static EMPTY: [u8; 1] = [0];
    let mut name = EMPTY.as_ptr();
    if stack.argc > 0 {
        // SAFETY: `argc > 0`, so `argv[0]` is a readable C8 string pointer.
        let candidate = unsafe { *stack.argv };
        if !candidate.is_null() {
            name = candidate;
        }
    } else if aux_value(aux, AT_EXECFN) != 0 {
        name = aux_value(aux, AT_EXECFN) as *const u8;
    }
    // SAFETY: `name` is NUL-terminated by the C8 contract.
    let short = unsafe { basename(name) };
    // SAFETY: the shell owns these symbols and start runs once.
    unsafe {
        __progname_full = name;
        __progname = short;
        program_invocation_name = name;
        program_invocation_short_name = short;
    }
}

/// The basename of a NUL-terminated path (a pointer into the same string).
///
/// # Safety
///
/// `name` must point at a readable NUL-terminated string.
unsafe fn basename(name: *const u8) -> *const u8 {
    let mut last = name;
    let mut cursor = name;
    loop {
        // SAFETY: the string is NUL-terminated by the C8 contract.
        let byte = unsafe { *cursor };
        if byte == 0 {
            break;
        }
        if byte == b'/' {
            last = cursor.wrapping_add(1);
        }
        cursor = cursor.wrapping_add(1);
    }
    last
}

/// Apply the static `IRELATIVE` range of a non-PIE executable.
///
/// # Safety
///
/// `start..end` must be the `Elf64_Rela` range `ld.lld` produced for this link, or `0, 0`.
unsafe fn apply_static_irelative(start: usize, end: usize, aux: &[usize; 64]) {
    #[cfg(target_arch = "x86_64")]
    let _ = aux;
    if start == 0 || end <= start {
        return;
    }
    let mut address = start;
    while address < end {
        // SAFETY: the range is an `Elf64_Rela` array and `address` is one entry inside it.
        let r_offset = unsafe { *(address as *const usize) };
        // SAFETY: `r_info` is the second word of the entry.
        let r_info = unsafe { *((address.wrapping_add(8)) as *const usize) };
        // SAFETY: `r_addend` is the third word of the entry.
        let r_addend = unsafe { *((address.wrapping_add(16)) as *const usize) };
        if r_info & 0x7fff_ffff == REL_IRELATIVE {
            let where_ = r_offset as *mut usize;
            #[cfg(target_arch = "x86_64")]
            {
                // SAFETY: a static non-PIE link stores the absolute resolver address; the
                // x86-64 psABI calls an IRELATIVE resolver with no arguments.
                let resolver: extern "C" fn() -> usize = unsafe { core::mem::transmute(r_addend) };
                let value = resolver();
                // SAFETY: `r_offset` names a writable word of the image.
                unsafe {
                    *where_ = value;
                }
            }
            #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
            {
                #[repr(C)]
                struct IfuncArg {
                    size: u64,
                    hwcap: u64,
                    hwcap2: u64,
                    hwcap3: u64,
                    hwcap4: u64,
                }
                let hwcap = aux_value(aux, AT_HWCAP) as u64;
                let argument = IfuncArg {
                    size: core::mem::size_of::<IfuncArg>() as u64,
                    hwcap,
                    hwcap2: aux_value(aux, AT_HWCAP2) as u64,
                    hwcap3: 0,
                    hwcap4: 0,
                };
                // SAFETY: the psABI passes `(hwcap | _IFUNC_ARG_HWCAP, &ifunc_arg_t)` for a
                // static non-PIE IRELATIVE entry and the resolver is in the image.
                let resolver: extern "C" fn(usize, *const IfuncArg) -> usize =
                    unsafe { core::mem::transmute(r_addend) };
                let value = resolver(hwcap as usize | IFUNC_ARG_HWCAP, &argument);
                // SAFETY: `r_offset` names a writable word of the image.
                unsafe {
                    *where_ = value;
                }
            }
        }
        address = address.wrapping_add(24);
    }
}

/// Call `.preinit_array`, `_init` and `.init_array` in order with `(argc, argv, envp)`.
///
/// # Safety
///
/// The linker symbols bound the arrays; every entry must be a function of this executable.
unsafe fn run_constructor_arrays(argc: usize, argv: *const *const u8, envp: *const *const u8) {
    unsafe extern "C" {
        static __preinit_array_start: usize;
        static __preinit_array_end: usize;
        static __init_array_start: usize;
        static __init_array_end: usize;
    }
    let preinit_start = core::ptr::addr_of!(__preinit_array_start);
    let preinit_end = core::ptr::addr_of!(__preinit_array_end);
    // SAFETY: the linker bounds the `.preinit_array` section of this executable.
    unsafe {
        run_array(preinit_start, preinit_end, argc, argv, envp);
    }
    // FreeBSD `preinit_main` runs before `objlist_call_init`; the loader's dependency-first
    // pass follows the executable's pre-initialisers and precedes `_init`/`.init_array`.
    run_loader_startup_inits();
    // SAFETY: the assembly helper reads the weak `_init` address without the optimiser's
    // non-null assumption; a zero result means the toolchain emitted no legacy constructor.
    if unsafe { __rl_init_hook() } != 0 {
        // SAFETY: a non-zero weak `_init` is the executable's own legacy constructor.
        unsafe {
            _init();
        }
    }
    let init_start = core::ptr::addr_of!(__init_array_start);
    let init_end = core::ptr::addr_of!(__init_array_end);
    // SAFETY: the linker bounds the `.init_array` section of this executable.
    unsafe {
        run_array(init_start, init_end, argc, argv, envp);
    }
}

/// One constructor array, skipping the `0`, `1` and `-1` placeholders (`A-ld-20`).
///
/// # Safety
///
/// `start..end` must be one linker-bounded constructor array.
unsafe fn run_array(
    start: *const usize,
    end: *const usize,
    argc: usize,
    argv: *const *const u8,
    envp: *const *const u8,
) {
    let mut cursor = start;
    while cursor < end {
        // SAFETY: `cursor` is inside the array bounded by `end`.
        let entry = unsafe { *cursor };
        if entry != 0 && entry != 1 && entry != usize::MAX {
            // SAFETY: a non-placeholder entry is a `fn(argc, argv, envp)` constructor.
            let constructor: extern "C" fn(c_int, *const *const u8, *const *const u8) =
                unsafe { core::mem::transmute(entry) };
            constructor(argc as c_int, argv, envp);
        }
        cursor = cursor.wrapping_add(1);
    }
}
