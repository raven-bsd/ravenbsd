// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S1012 shared writable file mapping rights.
//!
//! Starts initfsd, ramfsd and vfsd, then drives the public libc `open`/`mmap`/`mprotect`
//! entries over the real kernel. A shared writable view of a read-only open must fail with
//! `EACCES` at admission; a private writable view is copy-on-write and stays allowed; a shared
//! view of a writable open may write and later gain `WRITE` through `mprotect`.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // libc C entry points and fixture buffers; every call follows the C contract.

use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, map, memobj, prot};
use raven_initfs::Initfs;
use raven_libc_abi::fcntl::{O_CREAT, O_RDONLY, O_RDWR, O_TRUNC};
use raven_libc_abi::mman;
use raven_libc_abi::resource::RLIMIT_AS;
use raven_libc_sys::sys;
use raven_proto_fs::OpenFlags;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::spawn::{SpawnOptions, spawn};
use raven_rt::sys::syscall3;
use raven_rt::thread;

entry!(main);

const PATH: &[u8] = b"/tmp/mmap-rights.dat\0";
const FORK_ALIAS_PATH: &[u8] = b"/tmp/mmap-fork-alias.dat\0";
const ALIAS_CONTROL_BASE: usize = 0x6700_0000;
const ALIAS_MAP_BASE: usize = 0x6800_0000;
const ALIAS_SIGBUS_EXIT: i32 = 77;
static ALIAS_WORKER_DONE: AtomicU32 = AtomicU32::new(0);
const PAGE: usize = 4096;
const MAP_FAILED: *mut c_void = usize::MAX as *mut c_void;
const MARK: u8 = 0x5a;

unsafe extern "C" {
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn truncate(path: *const c_char, size: i64) -> c_int;
    fn write(fd: c_int, buffer: *const c_void, count: usize) -> isize;
    fn read(fd: c_int, buffer: *mut c_void, count: usize) -> isize;
    fn mmap(
        addr: *mut c_void,
        len: usize,
        protection: c_int,
        flags: c_int,
        fd: c_int,
        offset: i64,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> c_int;
    fn mprotect(addr: *mut c_void, len: usize, protection: c_int) -> c_int;
    fn __errno_location() -> *mut c_int;
}

fn errno() -> i32 {
    // SAFETY: libc publishes the current thread's errno through this pointer.
    unsafe { *__errno_location() }
}

fn open_path(path: &[u8], flags: i32) -> Result<c_int, &'static str> {
    // SAFETY: every path is NUL-terminated and the flags are the public libc values.
    let fd = unsafe { open(path.as_ptr().cast(), flags, 0o644 as c_int) };
    if fd < 0 {
        Err("open")
    } else {
        Ok(fd)
    }
}

fn open_file(flags: i32) -> Result<c_int, &'static str> {
    open_path(PATH, flags)
}

fn close_file(fd: c_int) {
    // SAFETY: the descriptor was returned by this fixture's open.
    let _ = unsafe { close(fd) };
}

fn map(len: usize, protection: i32, flags: i32, fd: c_int) -> Result<*mut c_void, &'static str> {
    // SAFETY: the kernel validates the descriptor, range and protection bits.
    let address = unsafe { mmap(core::ptr::null_mut(), len, protection, flags, fd, 0) };
    if address == MAP_FAILED {
        Err("mmap")
    } else {
        Ok(address)
    }
}

fn unmap(address: *mut c_void, len: usize) -> Result<(), &'static str> {
    // SAFETY: the range was mapped by this fixture.
    if unsafe { munmap(address, len) } == 0 {
        Ok(())
    } else {
        Err("munmap")
    }
}

fn run() -> Result<(), &'static str> {
    start_services()?;
    println!("mmap-rights: services ok");

    let writer = open_file((O_RDWR | O_CREAT | O_TRUNC) as i32)?;
    let page = [0u8; PAGE];
    // SAFETY: the buffer is the fixture's page-sized zero array.
    if unsafe { write(writer, page.as_ptr().cast(), PAGE) } != PAGE as isize {
        return Err("write backing file");
    }
    close_file(writer);

    let read_only = open_file(O_RDONLY as i32)?;
    if map(
        PAGE,
        mman::PROT_READ | mman::PROT_WRITE,
        mman::MAP_SHARED,
        read_only,
    )
    .is_ok()
    {
        return Err("shared writable mapping of a read-only open succeeded");
    }
    if errno() != i32::from(Errno::EACCES.0) {
        return Err("shared writable read-only errno");
    }
    println!("mmap-rights: shared-write-readonly-denied ok");

    let private = map(
        PAGE,
        mman::PROT_READ | mman::PROT_WRITE,
        mman::MAP_PRIVATE,
        read_only,
    )?;
    // SAFETY: the private mapping is writable by the request above.
    unsafe { core::ptr::write_volatile(private.cast::<u8>(), MARK) };
    // SAFETY: the same private page is readable.
    if unsafe { core::ptr::read_volatile(private.cast::<u8>()) } != MARK {
        return Err("private copy-on-write write");
    }
    unmap(private, PAGE)?;
    println!("mmap-rights: private-write-readonly-allowed ok");

    fixed_file_rows()?;

    let shared_read = map(PAGE, mman::PROT_READ, mman::MAP_SHARED, read_only)?;
    // SAFETY: the range was mapped shared read-only by this fixture.
    if unsafe { mprotect(shared_read, PAGE, mman::PROT_READ | mman::PROT_WRITE) } == 0 {
        return Err("shared read-only open gained WRITE through mprotect");
    }
    if errno() != i32::from(Errno::EACCES.0) {
        return Err("shared read-only mprotect errno");
    }
    unmap(shared_read, PAGE)?;
    close_file(read_only);
    println!("mmap-rights: shared-readonly-protect-denied ok");

    let writable = open_file(O_RDWR as i32)?;
    let shared_write = map(
        PAGE,
        mman::PROT_READ | mman::PROT_WRITE,
        mman::MAP_SHARED,
        writable,
    )?;
    // SAFETY: the shared mapping is writable by the request above.
    unsafe { core::ptr::write_volatile(shared_write.cast::<u8>(), MARK) };
    // Unmap forces the dirty page through the pager to the writable backing target.
    unmap(shared_write, PAGE)?;
    let reader = open_file(O_RDONLY as i32)?;
    let mut byte = [0u8; 1];
    // SAFETY: the buffer is one byte and the descriptor is open read-only.
    if unsafe { read(reader, byte.as_mut_ptr().cast(), 1) } != 1 || byte[0] != MARK {
        return Err("shared write did not reach the file");
    }
    close_file(reader);
    println!("mmap-rights: shared-write-writable-open-allowed ok");

    let shared_read = map(PAGE, mman::PROT_READ, mman::MAP_SHARED, writable)?;
    // SAFETY: the range was mapped shared read-only by this fixture over a writable open.
    if unsafe { mprotect(shared_read, PAGE, mman::PROT_READ | mman::PROT_WRITE) } != 0 {
        return Err("writable open could not gain WRITE through mprotect");
    }
    unmap(shared_read, PAGE)?;
    close_file(writable);
    println!("mmap-rights: shared-readonly-protect-allowed ok");
    Ok(())
}

const FIXED_OLD_PATH: &[u8] = b"/tmp/mmap-fixed-old.dat\0";
const FIXED_NEW_PATH: &[u8] = b"/tmp/mmap-fixed-new.dat\0";
/// VF-16 fixture base; the kernel `s18-vf16-fail` hook watches `FIXED_BASE + PAGE`.
const FIXED_BASE: usize = 0x6300_0000;
const FIXED_PAGES: usize = 4;
const FIXED_LEN: usize = FIXED_PAGES * PAGE;
const REPLACE_OFFSET: usize = PAGE;
const REPLACE_LEN: usize = 2 * PAGE;
const INVALID_BASE: usize = 0x6400_0000;
const GROW_BASE: usize = 0x6500_0000;
const GROW_LEN: usize = 512 * 1024 * 1024;
const AS_LIMIT: u64 = 256 * 1024 * 1024;
const RLIM_INFINITY: u64 = u64::MAX;
const PROC_SETRLIMIT: usize = 0x4F;

static READER_BASE: AtomicUsize = AtomicUsize::new(0);
static READER_STOP: AtomicBool = AtomicBool::new(false);
static READER_SAMPLES: AtomicU64 = AtomicU64::new(0);
static READER_BAD: AtomicU8 = AtomicU8::new(0);

fn checked(raw: isize) -> Result<usize, Errno> {
    Errno::from_ret(raw)
}

fn setrlimit(resource: i32, soft: u64, hard: u64) -> Result<(), Errno> {
    // SAFETY: both limit values are scalar words; the kernel validates the pair.
    checked(unsafe {
        syscall3(
            PROC_SETRLIMIT,
            resource as usize,
            soft as usize,
            hard as usize,
        )
    })
    .map(|_| ())
}

fn read_byte(address: usize) -> u8 {
    // SAFETY: every caller passes a present byte in a mapping this fixture owns.
    unsafe { core::ptr::read_volatile(address as *const u8) }
}

fn write_byte(address: usize, value: u8) {
    // SAFETY: every caller passes a writable private byte in a mapping this fixture owns.
    unsafe { core::ptr::write_volatile(address as *mut u8, value) }
}

fn create_pattern_file(path: &[u8], values: [u8; FIXED_PAGES]) -> Result<(), &'static str> {
    let fd = open_path(path, (O_RDWR | O_CREAT | O_TRUNC) as i32)?;
    for value in values {
        let buffer = [value; PAGE];
        // SAFETY: the buffer is one page and the descriptor was opened for writing.
        if unsafe { write(fd, buffer.as_ptr().cast(), PAGE) } != PAGE as isize {
            close_file(fd);
            return Err("write pattern file");
        }
    }
    close_file(fd);
    Ok(())
}

fn map_fixed_at(
    address: usize,
    len: usize,
    protection: i32,
    fd: c_int,
    offset: i64,
) -> Result<usize, &'static str> {
    // SAFETY: the kernel validates the descriptor, range, offset and flags.
    let result = unsafe {
        mmap(
            address as *mut c_void,
            len,
            protection,
            mman::MAP_PRIVATE | mman::MAP_FIXED,
            fd,
            offset,
        )
    };
    if result == MAP_FAILED {
        Err("mmap fixed")
    } else if result as usize != address {
        Err("mmap fixed address")
    } else {
        Ok(address)
    }
}

fn check_old_view() -> Result<(), &'static str> {
    if read_byte(FIXED_BASE) != 0x10 || read_byte(FIXED_BASE + 3 * PAGE) != 0x13 {
        return Err("old neighbours lost");
    }
    if read_byte(FIXED_BASE + PAGE) != 0xAB || read_byte(FIXED_BASE + 2 * PAGE) != 0xCD {
        return Err("old private COW bytes lost");
    }
    Ok(())
}

/// Observe the replaced middle pages while the kernel commits the successful replacement.
///
/// The reader must see only the old private sentinels, the old file bytes or the new file bytes.
/// A missing VMA would fault the process; any other value means an intermediate free range.
fn reader_thread(_: usize) {
    let base = READER_BASE.load(Ordering::Acquire);
    while !READER_STOP.load(Ordering::Acquire) {
        let first = read_byte(base + PAGE);
        let second = read_byte(base + 2 * PAGE);
        if !matches!(first, 0x11 | 0xAB | 0x21) || !matches!(second, 0x12 | 0xCD | 0x22) {
            READER_BAD.store(1, Ordering::Release);
        }
        READER_SAMPLES.fetch_add(1, Ordering::AcqRel);
    }
}

fn fixed_file_rows() -> Result<(), &'static str> {
    create_pattern_file(FIXED_OLD_PATH, [0x10, 0x11, 0x12, 0x13])?;
    create_pattern_file(FIXED_NEW_PATH, [0x20, 0x21, 0x22, 0x23])?;
    let old = open_path(FIXED_OLD_PATH, O_RDONLY as i32)?;
    let new = open_path(FIXED_NEW_PATH, O_RDONLY as i32)?;
    setrlimit(RLIMIT_AS, AS_LIMIT, AS_LIMIT).map_err(|_| "set RLIMIT_AS")?;

    map_fixed_at(
        FIXED_BASE,
        FIXED_LEN,
        mman::PROT_READ | mman::PROT_WRITE,
        old,
        0,
    )?;
    write_byte(FIXED_BASE + PAGE, 0xAB);
    write_byte(FIXED_BASE + 2 * PAGE, 0xCD);
    check_old_view()?;

    // Boundary 1: fail before the old mapping is touched.
    let result = unsafe {
        mmap(
            (FIXED_BASE + REPLACE_OFFSET) as *mut c_void,
            REPLACE_LEN,
            mman::PROT_READ | mman::PROT_WRITE,
            mman::MAP_PRIVATE | mman::MAP_FIXED,
            new,
            REPLACE_OFFSET as i64,
        )
    };
    if result != MAP_FAILED {
        return Err("prepare replacement succeeded");
    }
    if errno() != i32::from(Errno::ENOMEM.0) {
        return Err("prepare errno");
    }
    check_old_view()?;
    println!("mmap-rights: fixed-file-prepare-preserved ok");

    // Boundary 2: fail after the destructive preparation; restore the old view and COW bytes.
    let result = unsafe {
        mmap(
            (FIXED_BASE + REPLACE_OFFSET) as *mut c_void,
            REPLACE_LEN,
            mman::PROT_READ | mman::PROT_WRITE,
            mman::MAP_PRIVATE | mman::MAP_FIXED,
            new,
            REPLACE_OFFSET as i64,
        )
    };
    if result != MAP_FAILED {
        return Err("install replacement succeeded");
    }
    if errno() != i32::from(Errno::ENOMEM.0) {
        return Err("install errno");
    }
    check_old_view()?;
    println!("mmap-rights: fixed-file-install-preserved ok");

    // The successful replacement runs under a finite RLIMIT_AS and a concurrent reader.
    READER_BASE.store(FIXED_BASE, Ordering::Release);
    READER_STOP.store(false, Ordering::Release);
    READER_SAMPLES.store(0, Ordering::Release);
    READER_BAD.store(0, Ordering::Release);
    let reader = thread::spawn(reader_thread, 0, 64 * 1024).map_err(|_| "reader spawn")?;
    let _ = raven_rt::nanosleep(1_000_000);
    let replaced = map_fixed_at(
        FIXED_BASE + REPLACE_OFFSET,
        REPLACE_LEN,
        mman::PROT_READ | mman::PROT_WRITE,
        new,
        REPLACE_OFFSET as i64,
    );
    READER_STOP.store(true, Ordering::Release);
    let joined = reader.join();
    replaced?;
    joined.map_err(|_| "reader join")?;
    if READER_BAD.load(Ordering::Acquire) != 0
        || READER_SAMPLES.load(Ordering::Acquire) == 0
    {
        return Err("reader observed an intermediate range");
    }
    if read_byte(FIXED_BASE) != 0x10 || read_byte(FIXED_BASE + 3 * PAGE) != 0x13 {
        return Err("replacement changed a neighbour");
    }
    if read_byte(FIXED_BASE + PAGE) != 0x21 || read_byte(FIXED_BASE + 2 * PAGE) != 0x22 {
        return Err("replacement offset wrong");
    }
    println!("mmap-rights: fixed-file-replace ok");
    println!("mmap-rights: fixed-file-reader ok");
    unmap(FIXED_BASE as *mut c_void, FIXED_LEN)?;

    // Invalid backing: an anonymous range is refused before the old bytes change.
    let anonymous = unsafe {
        mmap(
            INVALID_BASE as *mut c_void,
            PAGE,
            mman::PROT_READ | mman::PROT_WRITE,
            mman::MAP_PRIVATE | mman::MAP_ANONYMOUS | mman::MAP_FIXED,
            -1,
            0,
        )
    };
    if anonymous != INVALID_BASE as *mut c_void {
        return Err("invalid anonymous map");
    }
    write_byte(INVALID_BASE, 0x5A);
    let result = unsafe {
        mmap(
            INVALID_BASE as *mut c_void,
            PAGE,
            mman::PROT_READ | mman::PROT_WRITE,
            mman::MAP_PRIVATE | mman::MAP_FIXED,
            old,
            0,
        )
    };
    if result != MAP_FAILED || errno() != i32::from(Errno::EINVAL.0) {
        return Err("invalid replacement not denied");
    }
    if read_byte(INVALID_BASE) != 0x5A {
        return Err("invalid replacement changed old bytes");
    }
    unmap(INVALID_BASE as *mut c_void, PAGE)?;
    println!("mmap-rights: fixed-file-invalid-denied ok");

    // A free-range FILE_REPLACE is growth under RLIMIT_AS, unlike an equal-size replacement.
    let object = sys::memobj_create(GROW_LEN, memobj::PAGER).map_err(|_| "limit memobj")?;
    let grown = sys::map(
        Handle::SELF_PROC,
        object,
        0,
        GROW_BASE,
        GROW_LEN,
        (prot::READ | prot::WRITE) as u32,
        (map::FIXED | map::FILE_REPLACE) as u32,
    );
    let _ = sys::handle_close(object);
    if grown.is_ok() {
        return Err("net-limit replacement succeeded");
    }
    if grown != Err(Errno::ENOMEM) {
        return Err("net-limit errno");
    }
    println!("mmap-rights: fixed-file-limit-denied ok");

    setrlimit(RLIMIT_AS, RLIM_INFINITY, RLIM_INFINITY).map_err(|_| "restore RLIMIT_AS")?;
    close_file(old);
    close_file(new);
    Ok(())
}

fn start_services() -> Result<(), &'static str> {
    let image = raven_rt::map_initfs().map_err(|_| "initfs map")?;
    let initfs = Initfs::parse(image).map_err(|_| "initfs parse")?;
    for path in ["/usr/libexec/initfsd", "/usr/libexec/ramfsd", "/usr/libexec/vfsd"] {
        spawn(
            &initfs,
            path,
            &SpawnOptions {
                args: &[],
                env: &[],
            },
        )
        .map_err(|_| "spawn service")?;
        let scheme = match path {
            "/usr/libexec/initfsd" => "initfs:",
            "/usr/libexec/ramfsd" => "ramfs:",
            _ => "file:",
        };
        wait_scheme(scheme)?;
    }
    Ok(())
}

fn wait_scheme(scheme: &str) -> Result<(), &'static str> {
    for _ in 0..3000 {
        if let Ok(handle) = sys::open(scheme.as_bytes(), u32::from(OpenFlags::READ.to_wire()), 0) {
            let _ = sys::handle_close(handle);
            return Ok(());
        }
        let _ = raven_rt::nanosleep(10_000_000);
    }
    Err("scheme timeout")
}

fn alias_unmap_worker(_: usize) {
    let control = ALIAS_CONTROL_BASE as *mut u32;
    for _ in 0..100_000_000u64 {
        // SAFETY: both words belong to the fixture's fixed control page.
        if unsafe { core::ptr::read_volatile(control.cast_const()) } == 1 {
            let result = raven_rt::sys::unmap(Handle::SELF_PROC, ALIAS_MAP_BASE, 2 * PAGE);
            // SAFETY: the acknowledgement word is live for the complete fork barrier.
            unsafe {
                core::ptr::write_volatile(control.add(1), if result.is_ok() { 1 } else { 99 });
            }
            ALIAS_WORKER_DONE.store(if result.is_ok() { 1 } else { 2 }, Ordering::Release);
            return;
        }
        raven_rt::yield_now();
    }
    // SAFETY: the acknowledgement word is live for the complete fork barrier.
    unsafe { core::ptr::write_volatile(control.add(1), 99) };
    ALIAS_WORKER_DONE.store(3, Ordering::Release);
}

extern "C" fn alias_child_probe(_: usize) -> ! {
    // SAFETY: the child inherited this fixed file range from the parent before the unmap.
    let value = unsafe { core::ptr::read_volatile((ALIAS_MAP_BASE + PAGE) as *const u8) };
    println!("alias-fork: child read stale byte={value}");
    raven_rt::sys::exit(0);
}

extern "C" fn alias_sigbus_handler(signo: i32, info: *const u8, _context: *const u8) {
    let code = raven_rt::sys::siginfo_code(info as usize);
    raven_rt::console_println!("alias-fork: child sigbus signo={signo} code={code}");
    raven_rt::sys::exit(if signo == 10 && code == 2 {
        ALIAS_SIGBUS_EXIT
    } else {
        78
    });
}

fn fork_alias_rows() -> Result<(), &'static str> {
    let control = unsafe {
        mmap(
            ALIAS_CONTROL_BASE as *mut c_void,
            PAGE,
            mman::PROT_READ | mman::PROT_WRITE,
            mman::MAP_PRIVATE | mman::MAP_ANONYMOUS | mman::MAP_FIXED,
            -1,
            0,
        )
    };
    if control != ALIAS_CONTROL_BASE as *mut c_void {
        return Err("fork alias control map");
    }
    // SAFETY: both words belong to the fixture's control mapping.
    unsafe {
        core::ptr::write_volatile(ALIAS_CONTROL_BASE as *mut u32, 0);
        core::ptr::write_volatile((ALIAS_CONTROL_BASE + 4) as *mut u32, 0);
    }
    let file = open_path(FORK_ALIAS_PATH, (O_RDWR | O_CREAT | O_TRUNC) as i32)?;
    for value in [0x41u8, 0x42u8] {
        let page = [value; PAGE];
        // SAFETY: the page buffer is live and the descriptor was opened writable.
        if unsafe { write(file, page.as_ptr().cast(), PAGE) } != PAGE as isize {
            close_file(file);
            return Err("fork alias write");
        }
    }
    let mapped = unsafe {
        mmap(
            ALIAS_MAP_BASE as *mut c_void,
            2 * PAGE,
            mman::PROT_READ | mman::PROT_WRITE,
            mman::MAP_SHARED | mman::MAP_FIXED,
            file,
            0,
        )
    };
    if mapped != ALIAS_MAP_BASE as *mut c_void {
        close_file(file);
        return Err("fork alias file map");
    }
    if read_byte(ALIAS_MAP_BASE + PAGE) != 0x42 {
        close_file(file);
        return Err("fork alias initial page");
    }
    let action = raven_abi::signal::SigAction {
        handler: alias_sigbus_handler as *const () as usize,
        mask: [0; 2],
        flags: 0,
        restorer: 0,
    };
    raven_rt::sys::sigaction(raven_abi::signal::SIGBUS, &action)
        .map_err(|_| "fork alias sigaction")?;
    ALIAS_WORKER_DONE.store(0, Ordering::Release);
    let worker = thread::spawn(alias_unmap_worker, 0, 64 * 1024).map_err(|_| "alias worker")?;
    let child = raven_rt::sys::proc_fork(Handle::SELF_PROC).map_err(|_| "alias child fork")?;
    worker.join().map_err(|_| "alias worker join")?;
    if ALIAS_WORKER_DONE.load(Ordering::Acquire) != 1 {
        return Err("fork alias parent unmap");
    }
    // SAFETY: the path is NUL terminated; the provider shrink retires the inherited page.
    if unsafe { truncate(FORK_ALIAS_PATH.as_ptr().cast(), PAGE as i64) } != 0 {
        return Err("fork alias truncate");
    }
    // SAFETY: the stack is live for the complete child wait below.
    let mut stack = [0u8; 64 * 1024];
    let top = (stack.as_mut_ptr() as usize + stack.len()) & !0xf;
    let started = raven_rt::sys::thread_create(
        child,
        alias_child_probe as *const () as usize,
        top,
        0,
    );
    if started.is_err() {
        return Err("fork alias child thread");
    }
    let code = raven_rt::sys::proc_wait(child).map_err(|_| "fork alias child wait")?;
    let _ = raven_rt::sys::handle_close(child);
    close_file(file);
    // SAFETY: the fixture owns the control page only.
    let _ = unmap(control, PAGE);
    if code != ALIAS_SIGBUS_EXIT {
        return Err("fork alias child retained a stale mapping");
    }
    println!("alias-fork: inherited mapping revoked ok");
    Ok(())
}

fn main(args: raven_rt::Args) -> i32 {
    if args.get(0) == Some("/fork-alias") {
        return match start_services().and_then(|_| {
            println!("alias-fork: services ok");
            fork_alias_rows()
        }) {
            Ok(()) => {
                println!("alias-fork: ok");
                0
            }
            Err(message) => {
                println!("alias-fork: fail {message}");
                1
            }
        };
    }
    match run() {
        Ok(()) => {
            println!("mmap-rights: ok");
            0
        }
        Err(message) => {
            println!("mmap-rights: fail {message}");
            1
        }
    }
}
