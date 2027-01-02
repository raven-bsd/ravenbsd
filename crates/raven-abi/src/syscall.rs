// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Native syscall numbers and argument conventions (ABI v1, milestone M1 set).
//!
//! Register conventions (`architecture/01-kernel.md` section 3):
//! x86-64 `syscall`: number `rax`, args `rdi rsi rdx r10 r8 r9`, result `rax`;
//! aarch64 `svc #0`: number `x8`, args `x0..x5`, result `x0`;
//! riscv64 `ecall`: number `a7`, args `a0..a5`, result `a0`.
//! A result `>= 0` is success; `-errno` is failure (see [`crate::errno`]).
//!
//! Number ranges: `0x01..` basics, `0x20..` threads/futex, `0x30..` process control,
//! `0x40..` memory, `0x50..` handles, `0x60..` scheme IPC (reserved), `0x70..` driver access
//! (reserved), `0x80..` signals (reserved), `0x100..` pager and future (reserved).

macro_rules! syscalls {
    ($($(#[$doc:meta])* $name:ident = $val:expr;)*) => {
        /// A native syscall number. Variant names mirror the documented `SYS_*` names.
        #[allow(non_camel_case_types)]
        #[repr(usize)]
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        pub enum Syscall {
            $($(#[$doc])* $name = $val,)*
        }

        impl Syscall {
            /// All defined syscalls, in declaration order.
            pub const ALL: &'static [Syscall] = &[$(Syscall::$name,)*];

            /// Identifier used by the native syscall table.
            pub const fn name(self) -> &'static str {
                match self {
                    $(Self::$name => stringify!($name),)*
                }
            }

            /// Convert a raw number from user space.
            pub const fn from_usize(n: usize) -> Option<Syscall> {
                match n {
                    $($val => Some(Syscall::$name),)*
                    _ => None,
                }
            }
        }
    };
}

syscalls! {
    /// `exit(code: i32) -> !` terminates the calling process (all its threads).
    EXIT = 0x01;
    /// `yield() -> 0` gives up the CPU.
    YIELD = 0x02;
    /// `debug_write(ptr: *const u8, len: usize) -> bytes_written` writes to the debug console.
    /// Requires the `ADMIN` right on the caller's process handle in later versions; open in M1.
    DEBUG_WRITE = 0x03;
    /// `clock_get(clock_id: u32, out: *mut Timespec) -> 0`. See [`crate::types::clock`].
    CLOCK_GET = 0x04;
    /// `nanosleep(ns: u64) -> 0` sleeps at least `ns` nanoseconds (may return `-EINTR` later).
    NANOSLEEP = 0x05;
    /// `uname(out: *mut Uname) -> 0` fills the system identification record.
    UNAME = 0x06;
    /// `debug_read(buf: *mut u8, len: usize, timeout_ns: u64) -> isize` reads bytes typed on the debug console (serial input).
    /// Blocks until at least one byte is available or `timeout_ns` (0 = wait forever) expires (returns 0 on timeout); returns
    /// the number of bytes stored (at most `len`). Open in this version; will need `ADMIN` like `DEBUG_WRITE`. Ticket S27.
    DEBUG_READ = 0x07;

    /// `thread_create(proc: Handle, entry: usize, stack_top: usize, arg: usize, flags: usize) -> Handle`
    /// creates a thread in `proc` starting at `entry` with the stack pointer at `stack_top`;
    /// `arg` is passed in the first argument register (`rdi`/`x0`/`a0`).
    THREAD_CREATE = 0x20;
    /// `thread_exit(code: i32) -> !` terminates the calling thread.
    THREAD_EXIT = 0x21;
    /// `futex(addr: *const u32, op: u32, val: u32, arg4: u64, addr2: usize, val3: usize) -> isize`.
    /// `op` is [`crate::types::futex::WAIT`] (sleep while `*addr == val`; `-EAGAIN` if it differs,
    /// `-ETIMEDOUT` on timeout; `arg4` is the relative timeout in nanoseconds, 0 = no timeout),
    /// [`crate::types::futex::WAKE`] (wake up to `val` waiters, returns the number woken) or
    /// [`crate::types::futex::REQUEUE`] (wake up to `val` waiters at `addr`, move up to `arg4` of
    /// the rest to `addr2`, and return the number woken plus requeued; `val3` is unused).
    FUTEX = 0x22;

    /// `proc_create(flags: usize) -> Handle` creates an empty process (no threads) and returns a
    /// handle with all rights. Flag bit 0 (`types::personality::CREATE_LINUX`) selects the Linux
    /// personality; every other bit is rejected.
    PROC_CREATE = 0x30;
    /// `proc_wait(proc: Handle, out_code: *mut i32) -> 0` blocks until the process has exited and stores its exit code.
    PROC_WAIT = 0x31;
    /// `proc_terminate(proc: Handle, code: i32) -> 0` terminates `proc` and all its threads; requires
    /// `Rights::SIGNAL` on the process handle. The exit code is stored for `PROC_WAIT`. `EBADF` for an
    /// invalid/stale handle, `EPERM` without `SIGNAL`, `ESRCH` when the process is already terminal.
    /// Terminating self is allowed and behaves like `exit(code)`. See contract C16.
    PROC_TERMINATE = 0x32;
    /// `proc_namespace(proc: Handle, op: u32, name: &str) -> 0` updates scheme visibility; `proc` is
    /// `SELF_PROC` or a process handle with `ADMIN`. Child prefixes must be inside the caller's namespace (`ADMIN` root may
    /// grant any valid prefix). `ADD_EXACT` requires a wildcard caller. `REQUIRE_EXACT` takes a
    /// served request handle and checks a direct consumer grant. See `types::namespace` and C17.
    PROC_NAMESPACE = 0x33;

    /// `map(proc: Handle, memobj: Handle, offset: usize, addr: usize, len: usize, flags: usize) -> addr`
    /// maps `len` bytes (page multiple) of `memobj` (or fresh zeroed memory when `memobj ==
    /// Handle::NONE`) at `addr` (hint, or exact with `MAP_FIXED`) in `proc`. `flags` encodes
    /// `prot | (map_flags << 8)`, see [`crate::types::prot`] and [`crate::types::map`].
    MAP = 0x40;
    /// `unmap(proc: Handle, addr: usize, len: usize) -> 0`.
    UNMAP = 0x41;
    /// `protect(proc: Handle, addr: usize, len: usize, prot: usize) -> 0`.
    PROTECT = 0x42;

    /// `memobj_create(len: usize, flags: usize) -> Handle` creates a memory object of `len` bytes
    /// (page multiple) with rights `READ | WRITE | MAP | DUP | TRANSFER`. `flags` bit
    /// `types::memobj::PAGER` makes the caller the pager: no frames are allocated, the returned
    /// handle is the pager key, and page faults are served through `PAGER_SUPPLY`. `flags` 0 keeps
    /// the anonymous zero-filled eager object. Map it with [`Syscall::MAP`] (`map::SHARED` shares
    /// the frames, otherwise copy-on-write).
    MEMOBJ_CREATE = 0x43;
    /// `pager_supply(object: Handle, offset: usize, data: &[u8]) -> 0` supplies one page to a
    /// pager-backed memory object created with `memobj_create(..., memobj::PAGER)`. The caller must
    /// be the object's pager; `offset` is page-aligned and inside the object, `data` is 1..=PAGE
    /// bytes. The kernel copies it into a fresh frame, marks the page present and wakes waiters.
    /// Contract C18.
    PAGER_SUPPLY = 0x100;

    /// `handle_close(h: Handle) -> 0`.
    HANDLE_CLOSE = 0x50;
    /// `handle_dup(h: Handle, rights_mask: u32) -> Handle`; new rights = old rights AND mask. Requires `DUP`.
    HANDLE_DUP = 0x51;
    /// `handle_transfer(dest_proc: Handle, h: Handle, rights_mask: u32) -> Handle` installs a duplicate of `h` in the handle table of
    /// the process `dest_proc` (which needs the `WRITE` right) and returns the handle value valid IN THE DESTINATION. `h` needs
    /// `TRANSFER`; new rights = old rights AND mask (rights never grow). Used for spawn-time grants (before the child's first thread
    /// runs) and by servers. Ticket S25.
    HANDLE_TRANSFER = 0x52;
    /// `handle_revoke(h: Handle, rights_mask: u32) -> 0` removes `rights_mask` (0 = all held) from `h` and every handle derived
    /// from it, including handles in other processes. The handle stays open with the remaining rights; a later operation that needs
    /// a revoked right fails `EPERM` (a right never granted stays `EACCES`). Repeating a revoke is a no-op; a stale handle is
    /// `EBADF`. See contract C17.
    HANDLE_REVOKE = 0x53;

    /// `evq_create(flags: u32) -> Handle` creates an event queue (wait-for-many). Ticket S26.
    EVQ_CREATE = 0x58;
    /// `evq_ctl(evq: Handle, op: u32, h: Handle, events: u32, cookie: u64) -> 0`; `op` ADD=1, MOD=2, DEL=3; `events` is a mask of
    /// READABLE=1, WRITABLE=2, HUP=4, SIGNALED=8 (timer expired, event signalled, IRQ fired) plus EDGE=0x8000_0000 for edge-triggered. Ticket S26.
    EVQ_CTL = 0x59;
    /// `evq_wait(evq: Handle, out: *mut EvqEvent, max: usize, timeout_ns: u64) -> count`; `EvqEvent` is `{ cookie: u64, events: u32, _pad: u32 }`;
    /// `timeout_ns == 0` waits forever, a timeout returns 0. Ticket S26.
    EVQ_WAIT = 0x5A;
    /// `timer_create(clock_id: u32, flags: u32) -> Handle` creates a disarmed timer object usable as an event source. Ticket S26.
    TIMER_CREATE = 0x5B;
    /// `event_create(flags: u32) -> Handle` creates a user event (doorbell) that another process can signal. Ticket S26.
    EVENT_CREATE = 0x5C;
    /// `event_signal(h: Handle, value: u64) -> 0` sets the signalled state of a user event and wakes its waiters. Ticket S26.
    EVENT_SIGNAL = 0x5D;
    /// `timer_set(timer: Handle, initial_ns: u64, interval_ns: u64) -> 0` arms (`initial_ns != 0`) or disarms (0) a timer; `interval_ns != 0` repeats. Ticket S26.
    TIMER_SET = 0x5E;

    /// `scheme_register(name: &str, handle: Handle) -> 0`; register a scheme server handle under a name.
    SCHEME_REGISTER = 0x60;
    /// `open(path: &str, flags: u32, mode: u32) -> Handle`; scheme-routed open (file/scheme namespace).
    ///
    /// `mode` is the requested creation mode for `O_CREAT`; the kernel records it in the request
    /// packet and the serving filesystem applies the caller's mask with
    /// [`crate::types::umask::open_create_mode`] at inode creation.
    OPEN = 0x61;
    /// `read(h: Handle, buf: &mut [u8]) -> usize`.
    READ = 0x62;
    /// `write(h: Handle, buf: &[u8]) -> usize`.
    WRITE = 0x63;
    /// `close(h: Handle) -> 0`.
    CLOSE = 0x64;
    /// `dup(h: Handle, rights_mask: u32) -> Handle` (scheme-file variant of HANDLE_DUP).
    DUP = 0x65;
    /// `fstat(h: Handle, buf: &mut Stat) -> 0`.
    FSTAT = 0x66;
    /// `scheme_info(h: Handle) -> provider_id`; the registered provider instance for a scheme file
    /// or server handle.
    SCHEME_INFO = 0x7F;
    /// `call(h: Handle, request: &[u8]) -> (u32, response buffer)`; typed RPC escape hatch.
    CALL = 0x67;
    /// Server side: `recv() -> (Handle, packet)`; receive the next scheme packet.
    RECV = 0x68;
    /// Server side: `send(handle: Handle, packet: &[u8]) -> 0`; reply to a packet.
    SEND = 0x69;

    /// `mmio_create(root_dev: Handle, phys: u64, len: usize, attrs: u32) -> Handle` returns an `MmioRegion` (map it with [`Syscall::MAP`]);
    /// needs the `ADMIN` root device capability (`Handle::ROOT_DEVICE`); RAM and kernel memory are refused. Ticket S21a.
    MMIO_CREATE = 0x70;
    /// `boot_blob(root_dev: Handle, kind: u32) -> Handle` returns a read-only memory object with a boot-time blob: kind 1 = ACPI tables
    /// bundle, 2 = device tree (DTB), 3 = memory map summary. Ticket S21a.
    BOOT_BLOB = 0x71;
    /// `dma_alloc(root_dev: Handle, len: usize, align: usize, mask_bits: u32, flags: u32) -> Handle` allocates device-visible memory
    /// (physically contiguous, bus address below `1 << mask_bits`); freed on close or process exit. Ticket S21b.
    DMA_ALLOC = 0x72;
    /// `dma_info(h: Handle, out: *mut DmaInfo) -> 0`; `DmaInfo` is `{ bus_addr: u64, len: u64, flags: u32, _pad: u32 }`. Ticket S21b.
    DMA_INFO = 0x73;
    /// `irq_create(root_dev: Handle, kind: u32, number: u32, flags: u32) -> Handle`; kind LEGACY=1 (IOAPIC pin), MSI=2, MSIX=3 (vector allocation). Ticket S21c.
    IRQ_CREATE = 0x74;
    /// `irq_wait(irq: Handle, timeout_ns: u64) -> count` blocks until the interrupt fired since the last wait/ack, returns the pending count. Ticket S21c.
    IRQ_WAIT = 0x75;
    /// `irq_ack(irq: Handle) -> 0` re-enables (unmasks) the interrupt after the driver handled it. Ticket S21c.
    IRQ_ACK = 0x76;
}

/// `DMA_ALLOC` flag: map the buffer uncached. On x86-64 the default is coherent cached
/// write-back and this flag selects the device attributes; aarch64 uses Normal-NC (MAIR attr2)
/// for this mapping. Contract C22.
pub const DMA_FLAG_NON_CACHEABLE: u32 = 1;
/// `DMA_ALLOC` flag: fail with `ENOTSUP` unless the device's DMA domain is protected.
/// Contract C22.
pub const DMA_FLAG_REQUIRE_ISOLATED: u32 = 2;
/// AArch64: retain a single 512 KiB Normal-NC firmware arena until reset.
/// Requires root-device authority. A second allocation fails with EBUSY.
pub const DMA_FLAG_FIRMWARE_RESIDENT: u32 = 4;
/// Every valid `DMA_ALLOC` flag. Contract C22.
pub const DMA_FLAGS_MASK: u32 =
    DMA_FLAG_NON_CACHEABLE | DMA_FLAG_REQUIRE_ISOLATED | DMA_FLAG_FIRMWARE_RESIDENT;

/// `DmaInfo.flags` isolation class: the device DMA domain is not isolated. Exactly one of
/// [`DMA_INFO_ISOLATED`], [`DMA_INFO_WINDOW`] and this value is reported. Contract C22.
pub const DMA_INFO_UNPROTECTED: u32 = 1;
/// `DmaInfo.flags` isolation class: the hardware enforces the device's DMA domain with an
/// IOMMU. Contract C22.
pub const DMA_INFO_ISOLATED: u32 = 2;
/// `DmaInfo.flags` isolation class: the hardware confines the device to an inbound window
/// without a full IOMMU. Contract C22.
pub const DMA_INFO_WINDOW: u32 = 4;
/// Mask of the mutually exclusive `DmaInfo.flags` isolation classes. Contract C22.
pub const DMA_INFO_ISOLATION_MASK: u32 = DMA_INFO_UNPROTECTED | DMA_INFO_ISOLATED | DMA_INFO_WINDOW;
/// `DmaInfo.flags`: the buffer is mapped cached and the driver must call [`DMA_SYNC`] around
/// every transfer. Contract C22.
pub const DMA_INFO_SYNC_REQUIRED: u32 = 8;

/// `dma_sync` operation: clean the CPU's dirty lines so the device sees written data.
/// Contract C22.
pub const DMA_SYNC_TO_DEVICE: u32 = 1;
/// `dma_sync` operation: invalidate stale CPU lines so a device write is visible.
/// Contract C22.
pub const DMA_SYNC_FROM_DEVICE: u32 = 2;
/// `dma_sync` operation: clean and invalidate, for a buffer the device reads and writes.
/// Contract C22.
pub const DMA_SYNC_BIDIRECTIONAL: u32 = 3;

/// `PROC_EXEC_CRED` (raw `0x3F`) flag: suppress the setuid/setgid bits (`nosuid`).
pub const EXEC_NOSUID: u64 = 1;
/// `PROC_EXEC_CRED` flag: the call carries the loaded image and interpreter objects.
///
/// The five-argument order is `(proc, file, flags, image, interp)`: `image` is the `MemObject`
/// the main ELF was mapped from and `interp` is the `PT_INTERP` object, or `Handle::NONE` when
/// the image has no interpreter. The kernel attributes the target's executable VMAs to these
/// objects; a set-ID transition without this flag is refused with `EPERM`.
pub const EXEC_CRED_IMAGE: u64 = 1 << 1;
/// Load a held ELF into a fresh child. Arguments four and five are the writable
/// result pointer and byte length. Mutually exclusive with `EXEC_CRED_IMAGE`.
pub const EXEC_CRED_LOAD: u64 = 1 << 2;
/// Initial PC, main entry, PHDR, PHNUM, interpreter bias, initfs libc offset
/// (zero when absent), and AT_SECURE, in little-endian 64-bit words.
pub type SpawnImage = [u64; 7];

/// `dma_sync(h: Handle, offset: u64, len: u64, op: u32) -> 0` (raw 0x77).
///
/// Makes a cached DMA buffer coherent at an explicit boundary. `offset` and `len` are a byte
/// range inside the buffer; the kernel validates the handle, owner, overflow and bounds against
/// `DmaInfo.len`. `op` is one of [`DMA_SYNC_TO_DEVICE`], [`DMA_SYNC_FROM_DEVICE`] or
/// [`DMA_SYNC_BIDIRECTIONAL`]; an unknown op is `EOPNOTSUPP`. The kernel aligns the maintenance
/// to the CTR_EL0 cache line and the driver must not leave dirty data in a shared line outside
/// the synced range. x86-64 is coherent and performs a compiler barrier only. Contract C22.
///
/// A raw constant, not a [`Syscall`] variant, so existing exhaustive matches downstream stay
/// intact; the kernel dispatches the raw number before [`Syscall::from_usize`]. DMA1 implements
/// the kernel side.
pub const DMA_SYNC: usize = 0x77;

/// `proc_reboot(how: u32) -> !` powers off, halts or reboots the machine.
///
/// A halt uses the platform soft-off path on ACPI/PSCI systems so a virtual machine exits.
/// Root-only (`euid == 0`); `how` is a mask of [`RB_HALT`], [`RB_POWER_OFF`] and
/// [`RB_AUTOBOOT`]. The variant is deliberately not in [`Syscall`], so existing exhaustive libc
/// matches stay intact; the kernel dispatches the raw number before `Syscall::from_usize`.
pub const PROC_REBOOT: usize = 0x46;

/// Reboot to the normal multi-user state.
pub const RB_AUTOBOOT: u32 = 0;
/// Halt without powering off.
pub const RB_HALT: u32 = 0x0000_0008;
/// Power off if the platform supports it.
pub const RB_POWER_OFF: u32 = 0x0000_4000;
/// Mask of reboot flags accepted by [`PROC_REBOOT`].
pub const RB_FLAGS: u32 = RB_HALT | RB_POWER_OFF;

/// `trace_set(id: u64) -> 0`.
///
/// Sets the calling thread's current trace id (`R-OBS-6`); zero clears it. Unprivileged: a thread
/// may only set its own context, and the kernel stamps that id on its scheme requests and lets a
/// server inherit it for the duration of the call. A raw constant, not a [`Syscall`] variant, so
/// existing exhaustive matches downstream stay intact. `0x08`/`0x09` are S72's `GETRANDOM` and
/// `CLOCK_SET`; `TRACE_SET` is `0x0B`.
pub const TRACE_SET: usize = 0x0B;

/// `clock_adjust(adjust: *mut types::clock::Adjust) -> 0`.
///
/// Reads and replaces the realtime phase slew and frequency correction.
/// A zero [`types::clock::Adjust::flags`] is a read-only query; changing the
/// clock requires effective uid 0. Invalid flags or a frequency outside the
/// kernel range return `EINVAL` without modifying the clock or the record.
pub const CLOCK_ADJUST: usize = 0x10;

/// `record_lock(file: Handle, cmd: u32, lock: *mut RecordLock) -> 0`.
///
/// POSIX advisory byte-range lock operations: `cmd` is `F_GETLK` (5), `F_SETLK` (6) or
/// `F_SETLKW` (7); `lock` is a [`types::fcntl::RecordLock`]. The kernel resolves the file identity,
/// enforces the range conflicts and blocks `F_SETLKW` until the range is free. Raw constant, not a
/// [`Syscall`] variant; the lock table lives in the kernel so close and process-exit release are
/// exact.
pub const RECORD_LOCK: usize = 0x0C;

/// `klog_read(cursor: u64, buf: *mut u8, len: usize, info: *mut KlogInfo) -> usize`.
///
/// Copies complete kernel log records starting at the absolute byte `cursor`. Returns the number
/// of bytes copied (0 when caught up) or a negative errno. `info` is [`crate::types::klog::KlogInfo`]
/// and reports `LOST`, `MORE`, `next_cursor`, `first_cursor`, `last_cursor` and the cumulative
/// `dropped` count. A buffer shorter than one record copies nothing for that record and sets
/// `MORE`; `len < 16` is `ENOBUFS`. The caller needs `ADMIN` on the root device capability.
///
/// Raw constant, not a [`Syscall`] variant. The S51b proposal named `0x0C`, but that number is
/// already [`RECORD_LOCK`] and `0x0D` is `PROC_CHROOT`; `0x0E` is the next free basic number.
/// The reviewer signs the final ABI.
pub const KLOG_READ: usize = 0x0E;

/// Native diagnostic transport: `system_log(op, arg1, arg2, arg3, arg4)`.
///
/// Op 0 appends `arg1: *const u8`, `arg2: len` (at most klog `MAX_BODY`) and returns
/// the bytes accepted; no console fallback. Op 1 ends boot presentation, PID 1 only.
/// Op 2 reads the retained ring, effective uid 0 only, with the four `KLOG_READ` arguments.
/// Op 3 waits for a retained log change since `arg1`, effective uid 0 only. Pass zero
/// initially and the returned opaque generation on subsequent waits. Returns immediately
/// when the generation differs. This does not consume any records.
/// `KLOG_READ` retains its existing device-capability authorization.
pub const SYSTEM_LOG: usize = 0x0F;

/// `sysinfo(out: *mut crate::sysinfo::SysInfo) -> 0` fills the PG-21 counters.
///
/// The record carries the configured and online CPU counts, the frame allocator's total and
/// free pages, and the boot epoch in nanoseconds. The kernel fills it from its live counters;
/// no value is cached in user space.
///
/// Raw constant, not a [`Syscall`] variant. PG-21's original sketch named `0x09`, but that
/// number is S72's `CLOCK_SET` (`kernel/src/syscall/basic.rs:28`); `0x0A` is the next free
/// basic number and keeps the existing clock syscall intact.
pub const SYSINFO: usize = 0x0A;

/// `fb_info(out: *mut crate::fb::FbInfo) -> 0` reports the active linear framebuffer geometry.
///
/// Platforms without a linear framebuffer return `EOPNOTSUPP`.
pub const FB_INFO: usize = 0x98;

/// `fb_console_size(out: *mut crate::fb::ConsoleSize) -> 0` reports the active
/// text grid and usable pixels. Kept separate to preserve the 16-byte FB_INFO ABI.
pub const FB_CONSOLE_SIZE: usize = 0x9a;

/// `proc_chroot(path: *const u8, len: usize) -> 0` sets the calling process's root.
///
/// Root-only (`euid == 0`); the path is resolved inside the current root, must name a directory
/// and is stored as a normalized absolute path without a trailing slash. A raw constant, not a
/// [`Syscall`] variant, so the existing exhaustive matches downstream stay intact.
pub const PROC_CHROOT: usize = 0x0D;

/// `msync(proc: Handle, addr: usize, len: usize, flags: usize) -> 0`.
///
/// Writes dirty pages of a shared file-backed mapping back through the pager without unmapping
/// the range. `flags` uses the POSIX `MS_ASYNC`/`MS_SYNC`/`MS_INVALIDATE` bits; `MS_SYNC` waits
/// for the PageOut. A raw constant, not a [`Syscall`] variant, so existing exhaustive matches
/// downstream stay intact.
pub const MSYNC: usize = 0x44;

/// `proc_set_personality(proc: Handle, personality: u32, handler: Handle) -> 0`.
///
/// This is a native-only control syscall in the `0x30` process-control range,
/// but it is deliberately not a [`Syscall`] variant: adding one would break
/// every exhaustive downstream match for a minimal ABI extension. Dispatch
/// checks this raw number before [`Syscall::from_usize`]. `proc` is
/// `SELF_PROC` or a process handle with `ADMIN`; a non-self target must have no
/// threads yet. A non-`Handle::NONE` handler must be a transferable scheme
/// file/server and is duplicated into `proc`.
pub const PROC_SET_PERSONALITY: usize = 0x34;

/// `proc_umask(mask: u32) -> previous` (raw 0x47).
///
/// Atomically swaps the calling process's file-creation mask and returns the previous value. The
/// stored value is the new mask limited to [`crate::types::umask::ALLPERMS`], exactly FreeBSD
/// `sys_umask` (`sys/kern/vfs_syscalls.c`). `PROC_CREATE` and `PROC_FORK` inherit the mask;
/// `PROC_EXEC` preserves it. A raw constant, not a [`Syscall`] variant, so existing exhaustive
/// matches downstream stay intact.
pub const PROC_UMASK: usize = 0x47;

/// `proc_setsid() -> sid` (raw 0x37).
///
/// Creates a new session with the caller as its leader: the process group and session ids both
/// become the caller's pid and the caller's controlling terminal is cleared. A process-group
/// leader cannot create a session (`EPERM`). A raw constant, not a [`Syscall`] variant, so
/// existing exhaustive matches downstream stay intact. The caller then acquires its session
/// terminal with [`PROC_CTTY_SET`].
pub const PROC_SETSID: usize = 0x37;

/// `proc_setlogin(name: *const u8) -> 0` (raw 0x1e4, native `sys___setlogin`).
///
/// Stores the caller session's login name from the NUL-terminated user string. NetBSD
/// `sys/kern/kern_prot.c` `sys___setlogin` and FreeBSD `sys_setlogin` require the super-user
/// privilege (`EPERM` otherwise) and reject a name that does not fit `MAXLOGNAME` with
/// `EINVAL`. A raw constant, not a [`Syscall`] variant.
pub const PROC_SETLOGIN: usize = 0x1e4;

/// `proc_getlogin(out: *mut u8, len: usize) -> count` (raw 0x1e5, native `sys___getlogin`).
///
/// Copies at most `len` bytes of the caller session's login name to `out` and returns the byte
/// count. NetBSD `sys___getlogin` copies the fixed session buffer; Raven returns the stored
/// bytes so the libc wrapper owns the `ERANGE`/`NUL` rule. A raw constant, not a [`Syscall`]
/// variant.
pub const PROC_GETLOGIN: usize = 0x1e5;

/// `MAXLOGNAME` (`LOGIN_NAME_MAX`, including the NUL; NetBSD `sys/sys/syslimits.h`).
pub const MAXLOGNAME: usize = 17;
///
/// Acquires the terminal open file `handle` as the calling session leader's controlling
/// terminal and records the session and foreground process group. `handle` must name a live
/// tty scheme file and the caller's session id must be its pid. Errors: `EBADF` for a non-file
/// handle, `ENOTTY` when the file is not a tty, `EPERM` for a non-leader or an already-owned
/// different terminal, `EBUSY` when the terminal belongs to another session. A raw constant,
/// not a [`Syscall`] variant.
pub const PROC_CTTY_SET: usize = 0x1e0;

/// `proc_ctty_get(handle, out: *mut i32) -> 0` (raw 0x1e1, native `tcgetpgrp`).
///
/// Writes the foreground process group of the terminal `handle` to `out`. A non-root caller
/// must be in the terminal's session (`ENOTTY` otherwise). A raw constant, not a [`Syscall`]
/// variant.
pub const PROC_CTTY_GET: usize = 0x1e1;

/// `proc_ctty_set_fg(handle, pgrp: i32) -> 0` (raw 0x1e2, native `tcsetpgrp`).
///
/// Makes `pgrp` (zero means the caller's group) the foreground process group of the terminal
/// `handle`. The caller must be in the terminal's session, the group must exist in that
/// session, and a non-root caller already in the foreground may not change it (`EPERM`). A raw
/// constant, not a [`Syscall`] variant.
pub const PROC_CTTY_SET_FG: usize = 0x1e2;

/// `proc_ctty_handle() -> handle` (raw 0x1e3).
///
/// Returns a new handle for the calling session's controlling terminal, the object `/dev/tty`
/// names. The session keeps the terminal alive; `ENXIO` when the session has no controlling
/// terminal. A raw constant, not a [`Syscall`] variant.
pub const PROC_CTTY_HANDLE: usize = 0x1e3;

/// Control the authenticated C DTrace engine; independent of the Rust exporter.
/// Operation 0 opens endpoint 0 (control) or 1 (helper) and returns a token
/// private to this process image. Operation 1 takes the token, BSD ioctl command
/// and user argument pointer. Operation 2 closes the token.
pub const DTRACE_ENGINE_CONTROL: usize = 0x210;

/// `proc_creation_context(request: Handle, mode: u32, out: *mut Context, len: usize) -> 0` (raw 0x83).
///
/// Returns the kernel-authenticated creation context of the scheme request the caller is serving.
/// `request` is the server-side handle returned by `RECV`; possession of it is the delegation
/// right, and it is retired with the request. The kernel reads the request's recorded client
/// credentials and mask (the original caller's, when a broker delegated the request with
/// [`PROC_DELEGATE`]) and writes a [`crate::types::creation::Context`] with
/// [`crate::types::umask::open_create_mode`] applied to `mode`. A handle that is not a live
/// creation or control (`Open`/`Call`) request this process serves is `EINVAL`. Illumos
/// `door_ucred` is the behaviour donor: the caller of the operation is the immediate request
/// caller, never a userspace-supplied identity, and a delegated create keeps that caller.
/// A raw constant, not a [`Syscall`] variant, so existing exhaustive matches downstream stay
/// intact.
pub const PROC_CREATION_CONTEXT: usize = 0x83;

/// `proc_delegate(request: Handle) -> 0` (raw 0x8D).
///
/// Records the authenticated creation context of the scheme request the calling server is
/// serving and applies it to the next scheme request this thread submits. A filesystem broker
/// (`vfsd`) uses it immediately before forwarding a client's create, so the backing server sees
/// the original caller's credentials and mask instead of the broker's. Possession of the live
/// server-side request handle is the delegation right: the kernel requires the caller to serve
/// the request and to hold it with `WRITE`. The stamp is one-shot and per-thread; a request that
/// does not create uses the credentials only for its own permission checks. A raw constant, not a
/// [`Syscall`] variant.
pub const PROC_DELEGATE: usize = 0x8D;

/// `user_copy(dst: *mut u8, src: *const u8, len: usize) -> 0` (raw 0x8F).
///
/// Fault-safe copy between two ranges in the calling thread's current address space. The
/// kernel uses the existing `copy_from_user`/`copy_to_user` fixups; an unmapped in-window
/// page is `EFAULT`, never a kernel fault. Overlapping ranges are `EINVAL` (this is not
/// `memmove`), `len > 64 KiB` is `EINVAL`, and `len == 0` succeeds without touching either
/// pointer. The destination is unspecified on `EFAULT`. No process/handle argument exists.
/// Raw constant, not a [`Syscall`] variant. `0x8E` belongs to `PROC_WAIT6` (contract C21).
pub const USER_COPY: usize = 0x8F;

/// `thread_set_tls(thread: Handle, tp: usize) -> 0`.
///
/// Sets the per-thread user TLS base (`IA32_FS_BASE` on x86-64, `TPIDR_EL0`
/// on aarch64). `Handle::NONE` means the calling thread; otherwise the handle
/// needs `Rights::SIGNAL`. A raw constant, not a `Syscall` variant, so existing
/// exhaustive matches in the libc crates stay intact.
pub const THREAD_SET_TLS: usize = 0x23;

/// `thread_kick(thread: Handle, bits: u32) -> 0`.
///
/// ORs sticky kick bits into the per-thread word. `Handle::NONE` targets the
/// calling thread; otherwise the thread handle needs `Rights::SIGNAL`. Bit
/// meanings are the C58/PG-8 PROPOSED set (CHECK, CANCEL, SYNCCALL, TIMER);
/// this constant and the kernel do not raise signals.
pub const THREAD_KICK: usize = 0x81;

/// `proc_sigrecv_ex(out: *mut [u64; 6], flags: u32, deliverable: u64) -> signo` (raw 0x85).
///
/// The six-word output is `[signo, sender_pid, si_code, si_uid, si_value, 0]`. With
/// [`PROC_SIGRECV_DELIVERABLE`] the kernel selects only a queued signal whose bit is in
/// `deliverable`; every masked signal stays queued. Raw constant, not a `Syscall` variant.
pub const PROC_SIGRECV_EX: usize = 0x85;

/// `proc_sigqueue(target: pid, signo: i32, value: u64) -> 0` (raw 0x86).
///
/// Queues one `SI_QUEUE` record carrying `value` for `target`. Raw constant.
pub const PROC_SIGQUEUE: usize = 0x86;

/// `PROC_SIGRECV_EX` flag: select only a signal whose bit is in the deliverable mask.
pub const PROC_SIGRECV_DELIVERABLE: u32 = 2;

/// `sigaction(signo: i32, act: *const SigAction, old: *mut SigAction) -> 0` (raw 0x87).
///
/// Installs, replaces or reads the per-process handler for one signal. `act` is null to read
/// without changing; `old` is null to ignore the previous value. The structure layout is the
/// System V amd64 `struct sigaction` (see `tickets/CONTRACTS.md` C19 and the S160 offset table),
/// not the retired `SIG_SETUP` model. Raw constant, not a `Syscall` variant.
pub const SIGACTION: usize = 0x87;

/// `sigprocmask(how: i32, set: *const u64, old: *mut u64) -> 0` (raw 0x88).
///
/// POSIX `SIG_BLOCK`/`SIG_UNBLOCK`/`SIG_SETMASK` on the calling thread's mask. The mask is
/// per-thread; handlers are per-process. A signal that becomes unblocked and is pending is
/// delivered before the call returns to user mode. Raw constant.
pub const SIGPROCMASK: usize = 0x88;

/// `sigaltstack(ss: *const Stack, old: *mut Stack) -> 0` (raw 0x89).
///
/// Installs or reads the per-thread alternate signal stack (`SS_ONSTACK`/`SS_DISABLE`
/// semantics). Raw constant.
pub const SIGALTSTACK: usize = 0x89;

/// `thread_sigqueue(thread: Handle, signo: i32, value: u64) -> 0` (raw 0x8A).
///
/// Queues one `SI_QUEUE` record on the target thread's own queue (FreeBSD `td_sigqueue`).
/// `Handle::NONE` targets the calling thread; another thread needs `Rights::SIGNAL` and the
/// caller must pass the same permission test as `PROC_SIGNAL`. `signo == 0` is a pure
/// existence/permission check and queues nothing. Raw constant, not a `Syscall` variant.
pub const THREAD_SIGQUEUE: usize = 0x8A;

/// `sigpending(out: *mut u64) -> count` (raw 0x8B).
///
/// Writes the authoritative kernel pending mask for the calling thread (its thread-directed
/// queue ORed with the process queue, signal 1 is bit 0) and returns the number of queued
/// records. The output word uses the same bit layout as `sigprocmask`. Raw constant.
pub const SIGPENDING: usize = 0x8B;

/// `sigwait(set: *const u64, out: *mut [u64; 6], timeout_ns: u64, flags: u32) -> signo`
/// (raw 0x8C).
///
/// Atomically makes every signal in `set` deliverable for the calling thread, then consumes the
/// oldest matching pending record without running its handler. The temporary mask is restored
/// on return. `out` receives the same six words as `PROC_SIGRECV_EX`. `flags` bit 0
/// (`SIGWAIT_POLL`) returns `-EAGAIN` instead of blocking; `timeout_ns != 0` bounds the wait
/// (`-EAGAIN` on expiry). Raw constant.
pub const SIGWAIT: usize = 0x8C;

/// `SIGWAIT` flag: poll once and return `-EAGAIN` when no matching signal is pending.
pub const SIGWAIT_POLL: u32 = 1;

/// `proc_wait6(idtype, id, options, status, wrusage, siginfo) -> pid` (raw 0x8E).
///
/// The six arguments are the FreeBSD `wait6` set in register order. `status` is `*mut i32`,
/// `wrusage` is the zeroed 288-byte `struct __wrusage` and `siginfo` is the 128-byte product
/// `siginfo_t`; a null output pointer skips that output. See contract C21.
pub const PROC_WAIT6: usize = 0x8E;

/// `thread_self() -> tid`.
///
/// Returns the calling thread's stable 30-bit, nonzero tid. A raw constant,
/// not a `Syscall` variant.
pub const THREAD_SELF: usize = 0x24;

/// `robust_list_set(head: usize, len: usize) -> 0`.
///
/// Registers the calling thread's Linux `robust_list_head`; `head == 0` and
/// `len == 0` clears it. Raw constant, not a `Syscall` variant.
pub const ROBUST_LIST_SET: usize = 0x26;

/// `handle_copy(dst_proc, src_handle, rights_mask) -> Handle`.
///
/// Copies a live source handle into `dst_proc`, requiring `ADMIN` on the
/// caller and the destination process. Raw constant; not a `Syscall` variant.
pub const HANDLE_COPY: usize = 0x54;

/// `handle_transfer_file(dest_file, handle, rights_mask) -> Handle`.
///
/// Installs a reduced duplicate of `handle` in the scheme server that owns
/// `dest_file` and returns the destination-valid handle, so a client can send a
/// shared PCM ring to a server without holding the server's process handle. The
/// file must be a scheme file the caller can read, the source must be
/// transferable, and the destination rights are the source rights intersected
/// with `rights_mask`. Raw constant; not a `Syscall` variant.
pub const HANDLE_TRANSFER_FILE: usize = 0x55;

/// Native selector for the typed root/byte-path control records (`VFS_PATH_CTL`).
///
/// The records are versioned (`raven-proto-fs::path_ctl`); the dispatcher is staged by R03 and
/// the producer switch by R05. No process may use this selector until the R05 cut publishes the
/// kernel handler and the reviewer-owned codec.
pub const VFS_PATH_CTL: usize = 0x102;

/// Native selector for a provider to mint the exact client-visible OFD for a node it opened.
///
/// `open_node(server_cookie: u64, flags: u32) -> Handle` is server-only: the caller must own a
/// live scheme registration. It creates a `SchemeFile` for the caller's own
/// `(server, server_cookie)` pair with one server reference and installs it in the caller's
/// table. The provider attaches it through `SEND`; the broker relays it; the final `CLOSE`
/// retires the provider's `OpenState`. It sends no OPEN/DUP packet and cannot be used by an
/// ordinary client.
pub const OPEN_NODE: usize = 0x104;

/// Native selector for opening one provider byte path from a provider root handle.
///
/// `open_bytes(target: Handle, path_ptr: *const u8, path_len: usize, flags: u32, mode: u32)`
/// sends one captured `OPEN` to `target`'s server. It is used by the broker for a path that is
/// not valid UTF-8; the provider's `open_bytes` receives the exact bytes.
pub const OPEN_BYTES: usize = 0x105;

/// `thread_exit_ex(code: i32, clear_addr: usize, unmap_addr: usize, unmap_len: usize) -> !`.
///
/// Stores zero to `clear_addr`, unmaps `[unmap_addr, unmap_addr + unmap_len)`,
/// wakes futex waiters on `clear_addr` and exits. Raw constant.
pub const THREAD_EXIT_EX: usize = 0x25;

/// `THREAD_CREATE` flag: the sixth argument points to a [`ThreadCreateEx`].
pub const THREAD_CREATE_EX: usize = 1;

/// Extended `THREAD_CREATE` payload (PG-2), passed through the sixth argument
/// when [`THREAD_CREATE_EX`] is set.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThreadCreateEx {
    /// User TLS base for the new thread (zero leaves it unset).
    pub tp: usize,
    /// Caller address that receives the new 30-bit tid (zero skips the write).
    pub tid_out: usize,
    /// New thread's clear-on-exit word (zero disables it).
    pub clear_tid_addr: usize,
}

const _: () = {
    assert!(core::mem::size_of::<ThreadCreateEx>() == 24);
    assert!(core::mem::align_of::<ThreadCreateEx>() == 8);
    assert!(core::mem::offset_of!(ThreadCreateEx, tp) == 0);
    assert!(core::mem::offset_of!(ThreadCreateEx, tid_out) == 8);
    assert!(core::mem::offset_of!(ThreadCreateEx, clear_tid_addr) == 16);
};

#[cfg(test)]
#[path = "syscall_ut.rs"]
mod tests;
/// Pi 4 only: reserve the disk source of the shared MMC SPI (158).
pub const IRQ_PI4_EMMC2: u32 = 4;
/// Pi 4 only: claim the SDIO source after the disk has reserved SPI 158.
pub const IRQ_PI4_SDIO: u32 = 5;
