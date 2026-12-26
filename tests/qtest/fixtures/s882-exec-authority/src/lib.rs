// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S882 privileged-execution authority qtest fixture.
//!
//! `/init` drops to uid/gid 1000 and drives the native syscalls the userspace spawner uses.
//! R01 checks that a setuid transition on a real file image seals the construction authority:
//! neither a new executable mapping nor a thread can be added after `PROC_EXEC_CRED`. R02 checks
//! that the legitimate `spawn_file` path still applies setuid/setgid, honours `nosuid` and runs an
//! ordinary image. R03 checks that every refused transition leaves the target un-elevated. R05
//! maps an extra executable page next to a real image, R06 calls the unbound form, R07 corrupts
//! the image bytes before the transition and R08 writes through a pre-existing writable alias
//! after it; all four must be refused or remain ineffective.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::vec;

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, map, prot};
use raven_elf::{Elf, LoadMode, StepKind};
use raven_initfs::Initfs;
use raven_proto_fs::OpenFlags;
use raven_rt::println;
use raven_rt::spawn::{
    RtSys, SpawnError, SpawnOptions, Sys, close_handle, pid_for_handle, spawn, spawn_file,
    wait_process,
};
use raven_scheme::Client;

const INITFS: &str = "/usr/libexec/initfsd";
const FAKE: &str = "/usr/libexec/fake";
const CHILD: &str = "/usr/bin/child";
const SETUID_CHILD: &str = "/usr/bin/child-4755";
const SETGID_CHILD: &str = "/usr/bin/child-2755";
const NOEXEC_CHILD: &str = "/usr/bin/child-0644";
/// A static image whose only behaviour is `exit(7)`; the authority rows load it from its file.
const RUNNER: &str = "/usr/bin/runner-4755";
/// The control word the runner reads from its writable data segment.
const DATA_MAGIC: u64 = 0x5338_3832_4441_5441;
const FAKE_SCHEME: &str = "evil";

const UID: u32 = 1000;
const GID: u32 = 1000;
const PAGE: usize = 4096;
/// `ET_EXEC`: a fixed-address executable; `ET_DYN` images are placed at the caller's base.
const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;
/// The loader base the spawner uses for an `ET_DYN` main image.
const MAIN_PIE_BASE: usize = 0x0000_1000_0000_0000;
#[cfg(target_arch = "x86_64")]
const MACHINE: raven_elf::Machine = raven_elf::Machine::X86_64;
#[cfg(target_arch = "aarch64")]
const MACHINE: raven_elf::Machine = raven_elf::Machine::Aarch64;
#[cfg(target_arch = "x86_64")]
const USER_END: u64 = raven_abi::layout::x86_64::USER_END;
#[cfg(target_arch = "aarch64")]
const USER_END: u64 = raven_abi::layout::aarch64::USER_END;

/// A page in the fixture's own image is not available before the child maps one; keep the
/// authorized, refused and stack ranges far from the spawner bases (`0x1000_0000_0000` and
/// `0x2000_0000_0000`) and the top-of-user-space stack and signal page.
const AUTHORIZED: usize = 0x0000_5000_0000;
const REFUSED: usize = 0x0000_5002_0000;
const STACK: usize = 0x0000_5004_0000;
/// An executable page the unprivileged caller maps before the credential transition.
const EXTRA: usize = 0x0000_5006_0000;

/// Offset of `argc` in the one-page C8 start stack.
const STACK_SP0: usize = PAGE - 0x200;
/// Offset of the `argv[0]`/`AT_EXECFN` string.
const STACK_STRING: usize = PAGE - 0x100;
/// Offset of the 16 `AT_RANDOM` bytes.
const STACK_RANDOM: usize = PAGE - 0xD0;
/// A value the kernel must never leave in `AT_PHDR`/`AT_BASE`/`AT_ENTRY`.
const FORGED: u64 = 0xdead_beef;
const AT_PHDR: u64 = 3;
const AT_PHENT: u64 = 4;
const AT_PHNUM: u64 = 5;
const AT_PAGESZ: u64 = 6;
const AT_BASE: u64 = 7;
const AT_ENTRY: u64 = 9;
const AT_SECURE: u64 = 23;
const AT_RANDOM: u64 = 25;
const AT_EXECFN: u64 = 31;

/// Raw `proc_pid_info(pid, out, count)`.
const PROC_PID_INFO: usize = 0x3A;
/// Raw `proc_self_info(out, count)`.
const PROC_SELF_INFO: usize = 0x35;
/// Raw `proc_setcred_ex(which, a, b, c, groups, count)`.
const PROC_SETCRED_EX: usize = 0x3B;

/// Raw `proc_exec_cred(proc, file, flags, image, interp)`.
const PROC_EXEC_CRED: usize = 0x3F;
/// An endless loop: the refused-code payload the test would run if the seal failed.
#[cfg(target_arch = "x86_64")]
const LOOP_CODE: &[u8] = &[0xEB, 0xFE];
#[cfg(target_arch = "aarch64")]
const LOOP_CODE: &[u8] = &[0x00, 0x00, 0x00, 0x14];

/// `exit(42)` as raw code: the payload a writable alias writes after the seal.
#[cfg(target_arch = "x86_64")]
const EXIT_42: &[u8] = &[0xB8, 0x01, 0, 0, 0, 0xBF, 42, 0, 0, 0, 0x0F, 0x05];
#[cfg(target_arch = "aarch64")]
const EXIT_42: &[u8] = &[
    0x28, 0x00, 0x80, 0xD2, 0x40, 0x05, 0x80, 0xD2, 0x01, 0x00, 0x00, 0xD4,
];

/// `/init` entry.
pub fn init(args: raven_rt::Args) -> i32 {
    if args.get(1) == Some("row") {
        return child_row(&args);
    }
    match run() {
        Ok(()) => {
            println!("s882: ok");
            0
        }
        Err(step) => {
            println!("s882: fail {step}");
            1
        }
    }
}

/// The spawned child reports the credentials the kernel installed for its image.
fn child_row(args: &raven_rt::Args) -> i32 {
    let label = args.get(2).unwrap_or("?");
    let mut words = [0u64; 8];
    // SAFETY: PROC_SELF_INFO writes eight u64 identity words into the live array.
    let raw = unsafe { raven_rt::sys::syscall3(PROC_SELF_INFO, words.as_mut_ptr() as usize, 8, 0) };
    if let Err(error) = Errno::from_ret(raw) {
        println!("s882-child: fail self-info {error:?}");
        return 1;
    }
    println!(
        "s882-child: label={label} uid={} euid={} gid={} egid={}",
        words[4], words[5], words[6], words[7]
    );
    0
}

fn run() -> Result<(), &'static str> {
    let initfs = raven_rt::map_initfs().map_err(|_| "initfs map")?;
    let initfs = Initfs::parse(initfs).map_err(|_| "initfs parse")?;
    start_initfsd(&initfs)?;
    setcred(5, GID)?;
    setcred(1, UID)?;
    println!("s882: services ok");

    let mut failure = None;
    match r01_exec_cred_seals_construction_authority() {
        Ok(()) => println!("s882: r01 ok"),
        Err(error) => {
            println!("s882: r01 fail {error}");
            failure = Some(error);
        }
    }
    match r02_exec_cred_applies_authorized_transition() {
        Ok(()) => println!("s882: r02 ok"),
        Err(error) => {
            println!("s882: r02 fail {error}");
            failure = Some(error);
        }
    }
    match r03_failure_leaves_target_unchanged() {
        Ok(()) => println!("s882: r03 ok"),
        Err(error) => {
            println!("s882: r03 fail {error}");
            failure = Some(error);
        }
    }
    match r05_extra_executable_is_not_authority() {
        Ok(()) => println!("s882: r05 ok"),
        Err(error) => {
            println!("s882: r05 fail {error}");
            failure = Some(error);
        }
    }
    match r06_unbound_transition_is_refused() {
        Ok(()) => println!("s882: r06 ok"),
        Err(error) => {
            println!("s882: r06 fail {error}");
            failure = Some(error);
        }
    }
    match r07_fabricated_image_is_refused() {
        Ok(()) => println!("s882: r07 ok"),
        Err(error) => {
            println!("s882: r07 fail {error}");
            failure = Some(error);
        }
    }
    match r08_writable_alias_cannot_change_sealed_code() {
        Ok(()) => println!("s882: r08 ok"),
        Err(error) => {
            println!("s882: r08 fail {error}");
            failure = Some(error);
        }
    }
    match r09_data_alias_cannot_change_sealed_control() {
        Ok(()) => println!("s882: r09 ok"),
        Err(error) => {
            println!("s882: r09 fail {error}");
            failure = Some(error);
        }
    }
    match r10_dynamic_interp_data_alias_cannot_change_sealed_control() {
        Ok(()) => println!("s882: r10 ok"),
        Err(error) => {
            println!("s882: r10 fail {error}");
            failure = Some(error);
        }
    }
    match r11_forged_auxv_cannot_downgrade() {
        Ok(()) => println!("s882: r11 ok"),
        Err(error) => {
            println!("s882: r11 fail {error}");
            failure = Some(error);
        }
    }
    match r12_non_entry_start_is_refused() {
        Ok(()) => println!("s882: r12 ok"),
        Err(error) => {
            println!("s882: r12 fail {error}");
            failure = Some(error);
        }
    }
    match failure {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// R01: after a setuid transition the caller cannot add executable content or a thread.
fn r01_exec_cred_seals_construction_authority() -> Result<(), &'static str> {
    let mut sys = RtSys;
    let child = sys.proc_create().map_err(|_| "r01 create")?;
    let image = establish_file_image(&mut sys, child, RUNNER).map_err(|_| "r01 image")?;
    let file = open_initfs(RUNNER)?;
    let transition = sys.exec_cred(child, file, false, image.object, Handle::NONE);
    let _ = Client::new().close(file);
    let _ = sys.handle_close(image.object);
    transition.map_err(|_| "r01 exec_cred")?;
    let (euid, egid) = child_ids(child).map_err(|_| "r01 ids")?;
    if (euid, egid) != (0, GID) {
        let _ = terminate(child);
        return Err("r01 not elevated");
    }

    // The image is trusted and mapped, so the only way to make the refused range executable is
    // a second mapping of a different executable object.
    match sys.map(
        child,
        Handle::INITFS,
        0,
        REFUSED,
        PAGE,
        map::pack(prot::READ | prot::EXEC, map::FIXED),
    ) {
        Ok(_) => {
            let _ = terminate(child);
            return Err("r01 executable map allowed");
        }
        Err(Errno::EPERM) => {}
        Err(_) => {
            let _ = terminate(child);
            return Err("r01 map error");
        }
    }
    // A thread may not start outside the authorized image even while the target is threadless.
    let sp0 = map_stack(&mut sys, child).map_err(|_| "r01 stack")?;
    match sys.thread_create(child, REFUSED, sp0, 0) {
        Ok(thread) => {
            let _ = close_handle(thread.0);
            let _ = terminate(child);
            return Err("r01 thread start allowed");
        }
        Err(Errno::EPERM) => {}
        Err(_) => {
            let _ = terminate(child);
            return Err("r01 thread error");
        }
    }
    let _ = terminate(child);
    let _ = wait_process(child.0);
    Ok(())
}

/// R02: the legitimate file-image spawn still applies setuid/setgid, honours `nosuid` and runs
/// an ordinary image.
fn r02_exec_cred_applies_authorized_transition() -> Result<(), &'static str> {
    run_child("plain", CHILD, false)?;
    run_child("setuid", SETUID_CHILD, false)?;
    run_child("setgid", SETGID_CHILD, false)?;
    run_child("nosuid", SETUID_CHILD, true)?;
    Ok(())
}

/// R03: a refused transition leaves the target un-elevated, including a target that already has
/// a thread.
fn r03_failure_leaves_target_unchanged() -> Result<(), &'static str> {
    let mut sys = RtSys;

    // A file the caller may not execute: refused before any credential change.
    let child = sys.proc_create().map_err(|_| "r03 create")?;
    let image = establish_image(&mut sys, child, AUTHORIZED).map_err(|_| "r03 image")?;
    let file = open_initfs(NOEXEC_CHILD)?;
    let transition = sys.exec_cred(child, file, false, image, Handle::NONE);
    let _ = Client::new().close(file);
    let _ = sys.handle_close(image);
    if transition != Err(Errno::EACCES) {
        let _ = terminate(child);
        return Err("r03 0644 accepted");
    }
    expect_unprivileged(child)?;
    let _ = terminate(child);
    let _ = wait_process(child.0);

    // A hostile scheme reports 04755 uid 0; the metadata is not authority for root.
    start_fake()?;
    let child = sys.proc_create().map_err(|_| "r03 fake create")?;
    let image = establish_image(&mut sys, child, AUTHORIZED).map_err(|_| "r03 fake image")?;
    let file = Client::new()
        .open(
            &format!("{FAKE_SCHEME}:child"),
            u32::from(OpenFlags::READ.to_wire()),
        )
        .map_err(|_| "r03 fake open")?;
    let transition = sys.exec_cred(child, file, false, image, Handle::NONE);
    let _ = Client::new().close(file);
    let _ = sys.handle_close(image);
    if transition != Err(Errno::EPERM) {
        let _ = terminate(child);
        return Err("r03 untrusted accepted");
    }
    expect_unprivileged(child)?;
    let _ = terminate(child);
    let _ = wait_process(child.0);

    // A non-regular file is refused before the credential transition.
    let child = sys.proc_create().map_err(|_| "r03 dir create")?;
    let image = establish_image(&mut sys, child, AUTHORIZED).map_err(|_| "r03 dir image")?;
    let file = Client::new()
        .open(
            &format!("{FAKE_SCHEME}:dir"),
            u32::from(OpenFlags::READ.to_wire()),
        )
        .map_err(|_| "r03 dir open")?;
    let transition = sys.exec_cred(child, file, false, image, Handle::NONE);
    let _ = Client::new().close(file);
    let _ = sys.handle_close(image);
    if transition != Err(Errno::EACCES) {
        let _ = terminate(child);
        return Err("r03 non-regular accepted");
    }
    expect_unprivileged(child)?;
    let _ = terminate(child);
    let _ = wait_process(child.0);

    // A thread created before the transition makes the transition refuse; the target is not
    // elevated. The state lock makes the threadless check and the seal one atomic step.
    let child = sys.proc_create().map_err(|_| "r03 race create")?;
    let image = establish_image(&mut sys, child, AUTHORIZED).map_err(|_| "r03 race image")?;
    map_stack(&mut sys, child).map_err(|_| "r03 race stack")?;
    let thread = sys
        .thread_create(child, AUTHORIZED, STACK + STACK_SP0, 0)
        .map_err(|_| "r03 race thread")?;
    let file = open_initfs(SETUID_CHILD)?;
    let transition = sys.exec_cred(child, file, false, image, Handle::NONE);
    let _ = Client::new().close(file);
    let _ = sys.handle_close(image);
    let _ = close_handle(thread.0);
    if transition != Err(Errno::EINVAL) {
        let _ = terminate(child);
        return Err("r03 racing transition accepted");
    }
    expect_unprivileged(child)?;
    let _ = terminate(child);
    let _ = wait_process(child.0);
    Ok(())
}

/// Rework row: an executable page the caller maps before the transition must not become part of
/// the authorized image. The legitimate file image is mapped first, then a second executable
/// object outside it; the transition must be refused, while the declared image and interpreter
/// still run.
fn r05_extra_executable_is_not_authority() -> Result<(), &'static str> {
    let mut sys = RtSys;
    let child = sys.proc_create().map_err(|_| "r05 create")?;
    let image = establish_file_image(&mut sys, child, RUNNER).map_err(|_| "r05 image")?;
    // The hostile page is a second object mapped before the credential transition.
    let extra = establish_image(&mut sys, child, EXTRA).map_err(|_| "r05 extra")?;
    let _ = map_stack(&mut sys, child).map_err(|_| "r05 stack")?;
    let file = open_initfs(RUNNER)?;
    let transition = sys.exec_cred(child, file, false, image.object, Handle::NONE);
    let _ = Client::new().close(file);
    let _ = sys.handle_close(image.object);
    let _ = sys.handle_close(extra);
    let refused = matches!(
        transition,
        Err(Errno::EPERM) | Err(Errno::EACCES) | Err(Errno::ENOEXEC)
    );
    if !refused {
        if transition.is_err() {
            let _ = terminate(child);
            return Err("r05 transition error");
        }
        match sys.thread_create(child, EXTRA, STACK + PAGE, 0) {
            Ok(thread) => {
                let _ = close_handle(thread.0);
                let _ = terminate(child);
                return Err("extra executable page is a legal start");
            }
            Err(Errno::EPERM) | Err(Errno::EACCES) | Err(Errno::EFAULT) => {}
            Err(_) => {
                let _ = terminate(child);
                return Err("r05 thread error");
            }
        }
    }
    let _ = terminate(child);
    let _ = wait_process(child.0);
    Ok(())
}

/// The old unbound (three-argument) set-ID transition is not a fallback: without the image flag
/// the kernel refuses it with `EPERM` and leaves the target un-elevated.
fn r06_unbound_transition_is_refused() -> Result<(), &'static str> {
    let mut sys = RtSys;
    let child = sys.proc_create().map_err(|_| "r06 create")?;
    let image = establish_image(&mut sys, child, AUTHORIZED).map_err(|_| "r06 image")?;
    let file = open_initfs(SETUID_CHILD)?;
    // SAFETY: PROC_EXEC_CRED takes scalar handles and a flags word; the old form passes no image.
    let raw =
        unsafe { raven_rt::sys::syscall3(PROC_EXEC_CRED, child.0 as usize, file.0 as usize, 0) };
    let _ = Client::new().close(file);
    let _ = sys.handle_close(image);
    if Errno::from_ret(raw) != Err(Errno::EPERM) {
        let _ = terminate(child);
        return Err("unbound transition accepted");
    }
    expect_unprivileged(child)?;
    let _ = terminate(child);
    let _ = wait_process(child.0);
    Ok(())
}

/// R07: an image object whose bytes are not the file's image must be refused.
fn r07_fabricated_image_is_refused() -> Result<(), &'static str> {
    let mut sys = RtSys;
    let child = sys.proc_create().map_err(|_| "r07 create")?;
    let image = establish_file_image(&mut sys, child, RUNNER).map_err(|_| "r07 image")?;
    // The real load layout with fabricated code at the entry: the caller can create and write
    // this object, but the bytes are not the file the transition names.
    let alias = sys
        .map(
            Handle::SELF_PROC,
            image.object,
            0,
            0,
            image.len,
            map::pack(prot::READ | prot::WRITE, map::SHARED),
        )
        .map_err(|_| "r07 alias")?;
    raven_rt::sys::copy_to_mapping(alias + image.entry_offset, LOOP_CODE);
    let _ = sys.unmap(Handle::SELF_PROC, alias, image.len);
    let file = open_initfs(RUNNER)?;
    let transition = sys.exec_cred(child, file, false, image.object, Handle::NONE);
    let _ = Client::new().close(file);
    let _ = sys.handle_close(image.object);
    if transition.is_ok() {
        let _ = terminate(child);
        let _ = wait_process(child.0);
        return Err("fabricated image accepted");
    }
    if transition != Err(Errno::EPERM) {
        let _ = terminate(child);
        return Err("r07 transition error");
    }
    let _ = terminate(child);
    let _ = wait_process(child.0);
    Ok(())
}

/// R08: a pre-existing writable alias of the image object must not change the sealed code.
fn r08_writable_alias_cannot_change_sealed_code() -> Result<(), &'static str> {
    let mut sys = RtSys;
    let child = sys.proc_create().map_err(|_| "r08 create")?;
    let image = establish_file_image(&mut sys, child, RUNNER).map_err(|_| "r08 image")?;
    // The caller's own writable alias of the same object, created before the transition.
    let alias = sys
        .map(
            Handle::SELF_PROC,
            image.object,
            0,
            0,
            image.len,
            map::pack(prot::READ | prot::WRITE, map::SHARED),
        )
        .map_err(|_| "r08 alias")?;
    let file = open_initfs(RUNNER)?;
    let transition = sys.exec_cred(child, file, false, image.object, Handle::NONE);
    let _ = Client::new().close(file);
    if transition != Ok(()) {
        let _ = sys.unmap(Handle::SELF_PROC, alias, image.len);
        let _ = sys.handle_close(image.object);
        let _ = terminate(child);
        let _ = wait_process(child.0);
        return Err("r08 transition");
    }
    // The seal is in place; the pre-existing alias rewrites the bytes at the image entry.
    raven_rt::sys::copy_to_mapping(alias + image.entry_offset, EXIT_42);
    let _ = sys.unmap(Handle::SELF_PROC, alias, image.len);
    let _ = sys.handle_close(image.object);
    let stack_top = map_stack(&mut sys, child).map_err(|_| "r08 stack")?;
    let thread = sys
        .thread_create(child, image.entry, stack_top, stack_top)
        .map_err(|_| "r08 thread")?;
    let _ = close_handle(thread.0);
    let code = wait_process(child.0);
    let _ = terminate(child);
    match code {
        Ok(7) => Ok(()),
        Ok(42) => Err("writable alias changed sealed code"),
        _ => Err("r08 wait"),
    }
}

/// R09: a writable alias of the image object must not change the sealed control data.
///
/// The runner reads a word from its writable data segment and exits 7 only when the word is the
/// file's value. The caller keeps a pre-existing alias of the whole image object and, after the
/// transition, also maps the object writable again; both writes must be harmless because the
/// elevated process uses kernel-owned private copies of every PT_LOAD page, not just text.
fn r09_data_alias_cannot_change_sealed_control() -> Result<(), &'static str> {
    let mut sys = RtSys;
    let child = sys.proc_create().map_err(|_| "r09 create")?;
    let image = establish_file_image(&mut sys, child, RUNNER).map_err(|_| "r09 image")?;
    let data_offset = image.data_offset.ok_or("r09 data word")?;
    // The caller's own writable alias of the same object, created before the transition.
    let alias = sys
        .map(
            Handle::SELF_PROC,
            image.object,
            0,
            0,
            image.len,
            map::pack(prot::READ | prot::WRITE, map::SHARED),
        )
        .map_err(|_| "r09 alias")?;
    let file = open_initfs(RUNNER)?;
    let transition = sys.exec_cred(child, file, false, image.object, Handle::NONE);
    let _ = Client::new().close(file);
    if transition != Ok(()) {
        let _ = sys.unmap(Handle::SELF_PROC, alias, image.len);
        let _ = sys.handle_close(image.object);
        let _ = terminate(child);
        let _ = wait_process(child.0);
        return Err("r09 transition");
    }
    let corrupt = (!DATA_MAGIC).to_le_bytes();
    // A post-seal writable MAP of the image object must be harmless: it maps only the caller's
    // object, which the elevated process no longer uses for any PT_LOAD page.
    let page_offset = data_offset & !(PAGE - 1);
    let post = sys
        .map(
            Handle::SELF_PROC,
            image.object,
            page_offset,
            0,
            PAGE,
            map::pack(prot::READ | prot::WRITE, map::SHARED),
        )
        .map_err(|_| "r09 post map")?;
    raven_rt::sys::copy_to_mapping(post + (data_offset - page_offset), &corrupt);
    let _ = sys.unmap(Handle::SELF_PROC, post, PAGE);
    // The pre-existing alias writes the same control word.
    raven_rt::sys::copy_to_mapping(alias + data_offset, &corrupt);
    let _ = sys.unmap(Handle::SELF_PROC, alias, image.len);
    let _ = sys.handle_close(image.object);
    let stack_top = map_stack(&mut sys, child).map_err(|_| "r09 stack")?;
    let thread = sys
        .thread_create(child, image.entry, stack_top, stack_top)
        .map_err(|_| "r09 thread")?;
    let _ = close_handle(thread.0);
    let code = wait_process(child.0);
    let _ = terminate(child);
    match code {
        Ok(7) => Ok(()),
        Ok(42) => Err("data alias changed sealed control"),
        _ => Err("r09 wait"),
    }
}

/// R10: a PT_INTERP image's interpreter control data is also kernel-owned.
///
/// The main image is `ET_DYN` and names the static runner as its interpreter. The caller keeps a
/// writable alias of the interpreter object and rewrites the interpreter's data word after the
/// transition; the interpreter must still observe the file's value and exit 7.
fn r10_dynamic_interp_data_alias_cannot_change_sealed_control() -> Result<(), &'static str> {
    let mut sys = RtSys;
    let child = sys.proc_create().map_err(|_| "r10 create")?;
    let main = establish_file_image_at(&mut sys, child, "/usr/bin/dyn-main", MAIN_PIE_BASE)
        .map_err(|_| "r10 main")?;
    let interp = establish_file_image(&mut sys, child, RUNNER).map_err(|_| "r10 interp")?;
    let data_offset = interp.data_offset.ok_or("r10 data word")?;
    let main_alias = sys
        .map(
            Handle::SELF_PROC,
            main.object,
            0,
            0,
            main.len,
            map::pack(prot::READ | prot::WRITE, map::SHARED),
        )
        .map_err(|_| "r10 main alias")?;
    let interp_alias = sys
        .map(
            Handle::SELF_PROC,
            interp.object,
            0,
            0,
            interp.len,
            map::pack(prot::READ | prot::WRITE, map::SHARED),
        )
        .map_err(|_| "r10 interp alias")?;
    let file = open_initfs("/usr/bin/dyn-main")?;
    let transition = sys.exec_cred(child, file, false, main.object, interp.object);
    let _ = Client::new().close(file);
    if transition != Ok(()) {
        let _ = sys.unmap(Handle::SELF_PROC, main_alias, main.len);
        let _ = sys.unmap(Handle::SELF_PROC, interp_alias, interp.len);
        let _ = sys.handle_close(main.object);
        let _ = sys.handle_close(interp.object);
        let _ = terminate(child);
        let _ = wait_process(child.0);
        return Err("r10 transition");
    }
    let corrupt = (!DATA_MAGIC).to_le_bytes();
    // The pre-existing interpreter alias writes the control word after the seal.
    raven_rt::sys::copy_to_mapping(interp_alias + data_offset, &corrupt);
    // A post-seal writable MAP of the interpreter object must also be harmless.
    let page_offset = data_offset & !(PAGE - 1);
    let post = sys
        .map(
            Handle::SELF_PROC,
            interp.object,
            page_offset,
            0,
            PAGE,
            map::pack(prot::READ | prot::WRITE, map::SHARED),
        )
        .map_err(|_| "r10 post map")?;
    raven_rt::sys::copy_to_mapping(post + (data_offset - page_offset), &corrupt);
    let _ = sys.unmap(Handle::SELF_PROC, post, PAGE);
    let _ = sys.unmap(Handle::SELF_PROC, interp_alias, interp.len);
    let _ = sys.unmap(Handle::SELF_PROC, main_alias, main.len);
    let _ = sys.handle_close(main.object);
    let _ = sys.handle_close(interp.object);
    let stack_top = map_stack(&mut sys, child).map_err(|_| "r10 stack")?;
    let thread = sys
        .thread_create(child, interp.entry, stack_top, stack_top)
        .map_err(|_| "r10 thread")?;
    let _ = close_handle(thread.0);
    let code = wait_process(child.0);
    let _ = terminate(child);
    match code {
        Ok(7) => Ok(()),
        Ok(42) => Err("dynamic data alias changed sealed control"),
        _ => Err("r10 wait"),
    }
}

/// R11: a forged C8 auxv cannot downgrade the elevated process.
///
/// The fixture stack says `AT_SECURE=0` and names forged `AT_PHDR`/`AT_ENTRY`/`AT_PHNUM`; the
/// credential boundary must rewrite them before the runner starts. The runner exits 7 only when
/// it sees the secure state and the kernel's image pointers.
fn r11_forged_auxv_cannot_downgrade() -> Result<(), &'static str> {
    let mut sys = RtSys;
    let child = sys.proc_create().map_err(|_| "r11 create")?;
    let image = establish_file_image(&mut sys, child, RUNNER).map_err(|_| "r11 image")?;
    let file = open_initfs(RUNNER)?;
    let transition = sys.exec_cred(child, file, false, image.object, Handle::NONE);
    let _ = Client::new().close(file);
    let _ = sys.handle_close(image.object);
    transition.map_err(|_| "r11 transition")?;
    let stack_top = map_stack(&mut sys, child).map_err(|_| "r11 stack")?;
    let thread = sys
        .thread_create(child, image.entry, stack_top, stack_top)
        .map_err(|_| "r11 thread")?;
    let _ = close_handle(thread.0);
    let code = wait_process(child.0);
    let _ = terminate(child);
    match code {
        Ok(7) => Ok(()),
        Ok(42) => Err("forged auxv downgraded or redirected"),
        _ => Err("r11 wait"),
    }
}

/// R12: only the parsed ELF/interpreter entry may start the elevated child.
fn r12_non_entry_start_is_refused() -> Result<(), &'static str> {
    let mut sys = RtSys;
    let child = sys.proc_create().map_err(|_| "r12 create")?;
    let image = establish_file_image(&mut sys, child, RUNNER).map_err(|_| "r12 image")?;
    let file = open_initfs(RUNNER)?;
    let transition = sys.exec_cred(child, file, false, image.object, Handle::NONE);
    let _ = Client::new().close(file);
    let _ = sys.handle_close(image.object);
    transition.map_err(|_| "r12 transition")?;
    let stack_top = map_stack(&mut sys, child).map_err(|_| "r12 stack")?;
    // `image.entry + 8` is inside the executable image but is not the entry.
    match sys.thread_create(child, image.entry + 8, stack_top, stack_top) {
        Ok(thread) => {
            let _ = close_handle(thread.0);
            let _ = terminate(child);
            let _ = wait_process(child.0);
            return Err("non-entry start allowed");
        }
        Err(Errno::EPERM) | Err(Errno::EACCES) | Err(Errno::EFAULT) => {}
        Err(_) => {
            let _ = terminate(child);
            return Err("r12 thread error");
        }
    }
    let thread = sys
        .thread_create(child, image.entry, stack_top, stack_top)
        .map_err(|_| "r12 entry start")?;
    let _ = close_handle(thread.0);
    let code = wait_process(child.0);
    let _ = terminate(child);
    match code {
        Ok(7) => Ok(()),
        _ => Err("r12 wait"),
    }
}

fn run_child(label: &str, path: &str, nosuid: bool) -> Result<(), &'static str> {
    let client = Client::new();
    let file = client
        .open(
            &format!("initfs:{path}"),
            u32::from(OpenFlags::READ.to_wire()),
        )
        .map_err(|_| "child open")?;
    let args = [path, "row", label];
    let child = spawn_file(
        file,
        path,
        &SpawnOptions {
            args: &args,
            env: &[],
        },
        nosuid,
    );
    let _ = client.close(file);
    let child = child.map_err(|_| "child spawn")?;
    match wait_process(child.0) {
        Ok(0) => Ok(()),
        _ => Err("child wait"),
    }
}

fn start_initfsd(initfs: &Initfs<'_>) -> Result<(), &'static str> {
    spawn(
        initfs,
        INITFS,
        &SpawnOptions {
            args: &[],
            env: &[],
        },
    )
    .map_err(|_| "initfsd spawn")?;
    let mut attempt = 0usize;
    while attempt < 3000 {
        if Client::new()
            .open("initfs:", u32::from(OpenFlags::READ.to_wire()))
            .is_ok()
        {
            return Ok(());
        }
        let _ = raven_rt::nanosleep(10_000_000);
        attempt = attempt.saturating_add(1);
    }
    Err("initfsd timeout")
}

fn start_fake() -> Result<(), &'static str> {
    let initfs = raven_rt::map_initfs().map_err(|_| "fake initfs")?;
    let initfs = Initfs::parse(initfs).map_err(|_| "fake parse")?;
    spawn(
        &initfs,
        FAKE,
        &SpawnOptions {
            args: &[],
            env: &[],
        },
    )
    .map_err(|_| "fake spawn")?;
    let mut attempt = 0usize;
    while attempt < 3000 {
        let client = Client::new();
        if let Ok(handle) = client.open(
            &format!("{FAKE_SCHEME}:child"),
            u32::from(OpenFlags::READ.to_wire()),
        ) {
            let _ = client.close(handle);
            return Ok(());
        }
        let _ = raven_rt::nanosleep(10_000_000);
        attempt = attempt.saturating_add(1);
    }
    Err("fake timeout")
}

/// A file image mapped into a child for a legitimate credential transition.
struct FileImage {
    /// The `MemObject` holding the whole file at offset zero.
    object: Handle,
    /// Page-rounded object length.
    len: usize,
    /// Image entry virtual address.
    entry: usize,
    /// File offset of the entry byte, for a caller alias rewrite.
    entry_offset: usize,
    /// File offset of the runner's control word, when the image carries it.
    data_offset: Option<usize>,
}

/// Read `path` from the initfs, hold the bytes in a `MemObject`, and map the ELF load plan into
/// `child` exactly as the spawner does (file pages from the object, zero pages anonymous,
/// protection applied after the writable-populated map).
fn establish_file_image(
    sys: &mut RtSys,
    child: Handle,
    path: &str,
) -> Result<FileImage, &'static str> {
    establish_file_image_at(sys, child, path, 0)
}

/// Like [`establish_file_image`], but place an `ET_DYN` image at `base`.
fn establish_file_image_at(
    sys: &mut RtSys,
    child: Handle,
    path: &str,
    base: usize,
) -> Result<FileImage, &'static str> {
    let client = Client::new();
    let file = client
        .open(
            &format!("initfs:{path}"),
            u32::from(OpenFlags::READ.to_wire()),
        )
        .map_err(|_| "file image open")?;
    let stat = client.fstat(file).map_err(|_| "file image stat")?;
    let size = usize::try_from(stat.size).map_err(|_| "file image size")?;
    if size == 0 {
        let _ = client.close(file);
        return Err("file image empty");
    }
    let mut data = vec![0u8; size];
    let mut offset = 0usize;
    while offset < size {
        let want = (size - offset).min(1024 * 1024);
        match client.pread(file, offset as u64, &mut data[offset..offset + want]) {
            Ok(0) => {
                let _ = client.close(file);
                return Err("file image short");
            }
            Ok(read) if read <= want => offset += read,
            Ok(_) => {
                let _ = client.close(file);
                return Err("file image overrun");
            }
            Err(_) => {
                let _ = client.close(file);
                return Err("file image read");
            }
        }
    }
    let _ = client.close(file);

    let elf = Elf::parse(&data, MACHINE, 0..USER_END).map_err(|_| "file image elf")?;
    let kind = u16::from_le_bytes([data[16], data[17]]);
    let bias = match kind {
        ET_EXEC => 0,
        ET_DYN => base,
        _ => return Err("file image type"),
    };
    let entry = usize::try_from(elf.entry().checked_add(bias as u64).ok_or("file image entry")?)
        .map_err(|_| "file image entry")?;
    let entry_offset = usize::try_from(entry_file_offset(&elf, elf.entry())?)
        .map_err(|_| "file image entry offset")?;

    let page_len = size
        .checked_add(PAGE - 1)
        .ok_or("file image size")?
        / PAGE
        * PAGE;
    let object = sys
        .memobj_create(page_len)
        .map_err(|_| "file image object")?;
    let scratch = sys
        .map(
            Handle::SELF_PROC,
            object,
            0,
            0,
            page_len,
            map::pack(prot::READ | prot::WRITE, map::SHARED),
        )
        .map_err(|_| "file image scratch")?;
    raven_rt::sys::copy_to_mapping(scratch, &data);
    sys.unmap(Handle::SELF_PROC, scratch, page_len)
        .map_err(|_| "file image scratch unmap")?;

    let plan = raven_elf::plan_load_biased(&elf, PAGE as u64, bias as u64, LoadMode::Copy)
        .map_err(|_| "file image plan")?;
    for step in plan {
        let vaddr = usize::try_from(step.vaddr).map_err(|_| "file image vaddr")?;
        let len = usize::try_from(step.len).map_err(|_| "file image len")?;
        let map_prot = (step.prot as usize & !prot::EXEC) | prot::WRITE;
        let flags = map::pack(map_prot, map::FIXED);
        match step.kind {
            StepKind::File { offset } => {
                let offset = usize::try_from(offset).map_err(|_| "file image offset")?;
                sys.map(child, object, offset, vaddr, len, flags)
                    .map_err(|_| "file image map")?;
            }
            StepKind::CopyTail { offset, .. } => {
                let offset = usize::try_from(offset).map_err(|_| "file image tail")?;
                sys.map(child, object, offset, vaddr, len, flags)
                    .map_err(|_| "file image tail map")?;
            }
            StepKind::Zero => {
                sys.map(child, Handle::NONE, 0, vaddr, len, flags)
                    .map_err(|_| "file image zero")?;
            }
        }
        sys.protect(child, vaddr, len, step.prot)
            .map_err(|_| "file image protect")?;
    }
    Ok(FileImage {
        object,
        len: page_len,
        entry,
        entry_offset,
        data_offset: data_word_offset(&elf, &data),
    })
}

/// File offset of the control word in a writable, non-executable segment.
fn data_word_offset(elf: &Elf<'_>, data: &[u8]) -> Option<usize> {
    let magic = DATA_MAGIC.to_le_bytes();
    for segment in elf.segments() {
        if segment.prot & (prot::WRITE as u8) == 0 || segment.prot & (prot::EXEC as u8) != 0 {
            continue;
        }
        let start = usize::try_from(segment.offset).ok()?;
        let len = usize::try_from(segment.filesz).ok()?;
        let end = start.checked_add(len)?;
        let body = data.get(start..end)?;
        if let Some(offset) = body
            .windows(magic.len())
            .position(|window| window == magic)
        {
            return start.checked_add(offset);
        }
    }
    None
}

/// File offset of the segment byte that backs `entry`.
fn entry_file_offset(elf: &Elf<'_>, entry: u64) -> Result<u64, &'static str> {
    for segment in elf.segments() {
        let Some(end) = segment.vaddr.checked_add(segment.filesz) else {
            continue;
        };
        if entry >= segment.vaddr && entry < end {
            return segment
                .offset
                .checked_add(entry - segment.vaddr)
                .ok_or("file image entry offset");
        }
    }
    Err("file image entry not file backed")
}

/// Map a read-execute image page at `address` in `child` and fill it with the loop payload.
fn establish_image(sys: &mut RtSys, child: Handle, address: usize) -> Result<Handle, SpawnError> {
    establish_code(sys, child, address, LOOP_CODE)
}

/// Map a read-execute page at `address` in `child` and fill it with `code`.
fn establish_code(
    sys: &mut RtSys,
    child: Handle,
    address: usize,
    code: &[u8],
) -> Result<Handle, SpawnError> {
    let object = sys.memobj_create(PAGE).map_err(SpawnError::Sys)?;
    let scratch = sys
        .map(
            Handle::SELF_PROC,
            object,
            0,
            0,
            PAGE,
            map::pack(prot::READ | prot::WRITE, map::SHARED),
        )
        .map_err(SpawnError::Sys)?;
    raven_rt::sys::copy_to_mapping(scratch, code);
    sys.unmap(Handle::SELF_PROC, scratch, PAGE)
        .map_err(SpawnError::Sys)?;
    sys.map(
        child,
        object,
        0,
        address,
        PAGE,
        map::pack(prot::READ | prot::WRITE, map::FIXED | map::SHARED),
    )
    .map_err(SpawnError::Sys)?;
    sys.protect(child, address, PAGE, (prot::READ | prot::EXEC) as u8)
        .map_err(SpawnError::Sys)?;
    // The object stays alive for the credential transition: the kernel attributes the image to
    // this exact MemObject.
    Ok(object)
}

fn map_stack(sys: &mut RtSys, child: Handle) -> Result<usize, SpawnError> {
    let mut block = vec![0u8; PAGE];
    let mut cursor = STACK_SP0;
    put_word(&mut block, cursor, 1);
    cursor += 8;
    put_word(&mut block, cursor, (STACK + STACK_STRING) as u64);
    cursor += 8;
    put_word(&mut block, cursor, 0);
    cursor += 8;
    put_word(&mut block, cursor, 0);
    cursor += 8;
    // A forged C8 auxv: the credential boundary must rewrite the authority values and make
    // AT_SECURE nonzero before the elevated first thread exists.
    for (key, value) in [
        (AT_SECURE, 0u64),
        (AT_PHDR, FORGED),
        (AT_BASE, FORGED),
        (AT_ENTRY, FORGED),
        (AT_PHNUM, 0xffff),
        (AT_PHENT, 0),
        (AT_PAGESZ, 0),
        (AT_RANDOM, (STACK + STACK_RANDOM) as u64),
        (AT_EXECFN, (STACK + STACK_STRING) as u64),
        (0, 0),
    ] {
        put_word(&mut block, cursor, key);
        put_word(&mut block, cursor + 8, value);
        cursor += 16;
    }
    block[STACK_STRING..STACK_STRING + 7].copy_from_slice(b"runner\0");
    // STACK_RANDOM keeps its zero bytes; the kernel validates the pointer, not the entropy.
    let object = sys.memobj_create(PAGE).map_err(SpawnError::Sys)?;
    let scratch = sys
        .map(
            Handle::SELF_PROC,
            object,
            0,
            0,
            PAGE,
            map::pack(prot::READ | prot::WRITE, map::SHARED),
        )
        .map_err(SpawnError::Sys)?;
    raven_rt::sys::copy_to_mapping(scratch, &block);
    if let Err(error) = sys.unmap(Handle::SELF_PROC, scratch, PAGE) {
        let _ = sys.handle_close(object);
        return Err(SpawnError::Sys(error));
    }
    if let Err(error) = sys.map(
        child,
        object,
        0,
        STACK,
        PAGE,
        map::pack(prot::READ | prot::WRITE, map::FIXED),
    ) {
        let _ = sys.handle_close(object);
        return Err(SpawnError::Sys(error));
    }
    sys.handle_close(object).map_err(SpawnError::Sys)?;
    Ok(STACK + STACK_SP0)
}

/// Store one little-endian word in the stack block.
fn put_word(block: &mut [u8], offset: usize, value: u64) {
    if let Some(slot) = block.get_mut(offset..offset + 8) {
        slot.copy_from_slice(&value.to_le_bytes());
    }
}

fn open_initfs(path: &str) -> Result<Handle, &'static str> {
    Client::new()
        .open(
            &format!("initfs:{path}"),
            u32::from(OpenFlags::READ.to_wire()),
        )
        .map_err(|_| "initfs open")
}

fn child_ids(handle: Handle) -> Result<(u32, u32), Errno> {
    let pid = pid_for_handle(handle.0)?;
    let pid = usize::try_from(pid).map_err(|_| Errno::EINVAL)?;
    let mut words = [0u64; 8];
    // SAFETY: PROC_PID_INFO writes at most eight u64 identity words into the live array.
    let raw =
        unsafe { raven_rt::sys::syscall3(PROC_PID_INFO, pid, words.as_mut_ptr() as usize, 8) };
    Errno::from_ret(raw)?;
    let euid = u32::try_from(words[5]).unwrap_or(u32::MAX);
    let egid = u32::try_from(words[7]).unwrap_or(u32::MAX);
    Ok((euid, egid))
}

fn expect_unprivileged(child: Handle) -> Result<(), &'static str> {
    let (euid, egid) = child_ids(child).map_err(|_| "failed ids")?;
    if (euid, egid) != (UID, GID) {
        return Err("failed transition elevated");
    }
    Ok(())
}

fn terminate(child: Handle) -> Result<(), Errno> {
    // SAFETY: PROC_TERMINATE takes a scalar handle and exit code; the handle carries SIGNAL.
    let raw = unsafe {
        raven_rt::sys::syscall2(
            raven_abi::syscall::Syscall::PROC_TERMINATE as usize,
            child.0 as usize,
            0,
        )
    };
    Errno::from_ret(raw).map(|_| ())
}

fn setcred(which: usize, value: u32) -> Result<(), &'static str> {
    // SAFETY: PROC_SETCRED_EX takes scalar selector/value words; unused words are zero.
    let raw =
        unsafe { raven_rt::sys::syscall6(PROC_SETCRED_EX, which, value as usize, 0, 0, 0, 0) };
    Errno::from_ret(raw).map(|_| ()).map_err(|_| "setcred")
}
