// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use core::mem::MaybeUninit;

use alloc::sync::Arc;
use raven_abi::{errno::Errno, types::prot};
use raven_module::ModuleFini;

use super::boot::{current_credentials, current_syscall_errno};
use super::registers::{FrameBank, current_register, with_frame, with_user_frame};
use super::{BootModule, PAGE};
use crate::memory::{
    aspace::AddressSpace,
    paging,
    uspace::{UserAddressSpace, activate_user_root},
};
use crate::process::ProcessIds;
use crate::{sched, sync::IrqSpinLock, time};

struct Pending {
    module: BootModule,
    fini: ModuleFini,
    fixture: bool,
}

static DEFERRED: IrqSpinLock<Option<Pending>> = IrqSpinLock::new(None);

pub(super) fn defer(module: BootModule, fini: ModuleFini, fixture: bool) {
    *DEFERRED.lock() = Some(Pending {
        module,
        fini,
        fixture,
    });
}

/// Run signed fixture timers on the real worker before inspecting their results.
pub(crate) fn run() {
    if DEFERRED.lock().is_none() {
        return;
    }
    sched::spawn_kernel_on(0, "module-selftest", monitor).expect("module selftest monitor");
    sched::start()
}

fn monitor() {
    let Pending {
        module,
        fini,
        fixture,
    } = DEFERRED.lock().take().expect("signed module selftest");
    if fixture {
        check_fixture();
    }
    assert_eq!(super::events::boot_unload_try(), 0, "module unload");
    module.finish_selftest(fini, fixture);
    crate::boot::exit_qemu(0x10);
}

fn check_fixture() {
    wait_for_work();
    let before = super::vtime::current_runtime_ns();
    let start = time::now_ns();
    sched::sleep_until(start.saturating_add(20_000_000));
    let wall = time::now_ns().saturating_sub(start);
    let charged = super::vtime::current_runtime_ns().saturating_sub(before);
    assert!(
        wall >= 20_000_000 && charged < wall / 2,
        "sleep charged to vtime"
    );
    check_ancestry();
    wait_for_work();
    assert_eq!(
        super::events::boot_unload_try(),
        i32::from(Errno::EBUSY.0),
        "fixture's unload veto"
    );
}

fn wait_for_work() {
    let deadline = time::now_ns().saturating_add(100_000_000);
    while !super::callout::idle() || !super::taskq::idle() {
        let now = time::now_ns();
        assert!(
            now < deadline,
            "signed module fixture deferred work did not drain"
        );
        sched::sleep_until(now.saturating_add(1_000_000));
    }
}

fn check_ancestry() {
    use crate::process::{
        new_empty_process, new_forked_process, reap_unstarted, trace_is_progeny_of, unregister_pid,
    };

    let parent = new_empty_process().expect("create ancestry root");
    let child = new_forked_process(&parent).expect("fork ancestry child");
    let grandchild = new_forked_process(&child).expect("fork ancestry grandchild");
    check_signal_mailbox(&grandchild);
    assert_eq!(trace_is_progeny_of(grandchild.id, parent.id), Ok(true));
    assert_eq!(trace_is_progeny_of(parent.id, grandchild.id), Ok(false));
    reap_unstarted(&child).expect("release ancestry child");
    assert_eq!(trace_is_progeny_of(grandchild.id, parent.id), Ok(true));
    assert_eq!(trace_is_progeny_of(grandchild.id, child.id), Ok(false));
    reap_unstarted(&grandchild).expect("release ancestry grandchild");
    // The test root is PID 1; the normal exit path would stop the guest before module fini.
    super::process_hooks::retire(&parent);
    unregister_pid(parent.id);
}

fn check_signal_mailbox(process: &Arc<crate::process::Process>) {
    use crate::process::{signal_bit, status};
    use crate::sched::thread::{PRIORITY_DEFAULT, Thread};
    use core::sync::atomic::Ordering;

    let (root, incarnation) = {
        let guard = process.address_space.lock();
        let space = guard.as_ref().expect("fixture address space");
        (space.root(), space.root_incarnation())
    };
    let thread = Thread::new_user(
        "module-signal-selftest".into(),
        Arc::clone(process),
        0,
        0,
        0,
        root.0,
        incarnation,
        PRIORITY_DEFAULT,
    )
    .expect("fixture user thread");
    for signo in [
        status::SIGSTOP,
        status::SIGUSR1,
        status::SIGUSR1,
        status::SIGCONT,
    ] {
        super::signals::queue(&thread, signo).expect("queue trace signal");
    }
    assert_eq!(
        thread.module_signals.load(Ordering::Acquire),
        signal_bit(status::SIGUSR1) | signal_bit(status::SIGCONT)
    );
    assert_eq!(process.pending_snapshot(Some(&thread)), (0, 0));
}

/// Run the signed fixture's fini check against a real user page-table root.
pub(super) fn finish(fini: ModuleFini) -> i32 {
    // Keep in sync with tests/fixtures/module/fixture.c.
    const BASE: u64 = 0x400000;
    let mut space = UserAddressSpace::new(AddressSpace::new().expect("module selftest user root"));
    space
        .map_anonymous(BASE + 3 * PAGE, PAGE, (prot::READ | prot::WRITE) as u8)
        .expect("module selftest COW page");
    let mut cow = UserAddressSpace::new(AddressSpace::new().expect("module selftest COW root"));
    let mut cow_flushes = Vec::new();
    cow.fork_clone_from(&mut space, &mut cow_flushes)
        .expect("module selftest shared COW page");
    for (start, len) in cow_flushes {
        assert!(
            crate::sched::smp::shootdown::flush_range(start, len),
            "module selftest COW shootdown"
        );
    }
    space
        .map_anonymous(BASE, PAGE, (prot::READ | prot::WRITE) as u8)
        .expect("module selftest writable page");
    space
        .map_anonymous(BASE + 2 * PAGE, PAGE, prot::READ as u8)
        .expect("module selftest read-only page");
    space
        .map_mmio(BASE + 5 * PAGE, PAGE, 0x1000, true)
        .expect("module selftest device page");

    #[cfg(target_arch = "aarch64")]
    let (boot_root, boot_incarnation) = (
        paging::empty_user_root(),
        paging::empty_user_root_incarnation(),
    );
    #[cfg(target_arch = "x86_64")]
    let (boot_root, boot_incarnation) = (paging::kernel_root(), paging::kernel_root_incarnation());
    let boot_root = boot_root.expect("module selftest boot root");
    let boot_incarnation = boot_incarnation.expect("module selftest boot incarnation");

    let process = crate::sched::current_process().expect("module selftest process");
    // Keep in sync with tests/fixtures/module/fixture.c.
    let exec = super::exec_metadata::ExecMetadata::try_new(
        b"/usr/bin/fixture",
        &[b"alias", b"a", b"", b"z"],
    )
    .expect("module selftest exec metadata");
    let saved_exec = core::mem::replace(&mut *process.exec_metadata.lock(), exec);
    let saved_ids = {
        let mut ids = process.ids.lock();
        let mut snapshot = MaybeUninit::uninit();
        // SAFETY: `snapshot` is writable for one credentials record. The same CPU
        // already holds `ids`, so the callback must fail without trying to wait.
        let busy = unsafe { current_credentials(snapshot.as_mut_ptr()) };
        assert_eq!(
            busy,
            i32::from(Errno::EAGAIN.0),
            "module selftest busy credentials"
        );
        let saved = *ids;
        // Keep in sync with tests/fixtures/module/fixture.c.
        *ids = ProcessIds {
            euid: 1001,
            suid: 1002,
            gid: 1003,
            egid: 1004,
            sgid: 1005,
            ..saved
        };
        saved
    };

    super::record_syscall_result(&Err(Errno::EINVAL));
    let root = space.root();
    let root_incarnation = space.root_incarnation();
    let saved_space = process.address_space.lock().replace(space);
    // SAFETY: the monitor is pinned to the BSP and holds a critical guard.
    // The fixture only runs on this CPU. Both roots and the RX module remain
    // live throughout; restore the native kernel root before dropping `space`.
    let result = unsafe {
        activate_user_root(root.0, root_incarnation, 0);
        {
            let _held = process.address_space.lock();
            let mut byte = 0xff;
            let mut fault = 0;
            let error = crate::usercopy::probe_copy(BASE, &mut byte, 1, false, false, &mut fault);
            assert_eq!(error, i32::from(Errno::EAGAIN.0), "busy probe VM");
            assert_eq!((byte, fault), (0xff, BASE));
        }
        let result = finish_with_registers(fini);
        activate_user_root(boot_root.0, boot_incarnation, 0);
        result
    };
    let space = core::mem::replace(&mut *process.address_space.lock(), saved_space);
    drop(space);
    let mut original = [0xff; 8];
    cow.read_user(BASE + 3 * PAGE, &mut original)
        .expect("fixture COW sibling still readable");
    assert_eq!(
        original, [0; 8],
        "trace traffic must not modify the sibling"
    );
    drop(cow);
    super::record_syscall_result(&Ok(0));
    assert_eq!(
        current_syscall_errno(),
        0,
        "successful native call clears the recorded error"
    );
    *process.ids.lock() = saved_ids;
    *process.exec_metadata.lock() = saved_exec;
    result
}

unsafe fn finish_with_registers(fini: ModuleFini) -> i32 {
    let mut user = register_fixture(0x100);
    // Keep these frames in sync with check_dif_user_stack() in the signed fixture.
    #[cfg(target_arch = "aarch64")]
    {
        user.x[29] = 0x400100;
        user.x[30] = 0x404080;
        user.sp = 0x4000f0;
        user.elr = 0x404040;
    }
    #[cfg(target_arch = "x86_64")]
    {
        user.rbp = 0x400100;
        user.rsp = 0x4000f0;
        user.rip = 0x404040;
    }
    let stack = [0x4321u64, 0x1234];
    let mut probe = register_fixture(0x200);
    #[cfg(target_arch = "aarch64")]
    {
        probe.sp = stack.as_ptr().wrapping_add(1) as u64;
    }
    #[cfg(target_arch = "x86_64")]
    {
        probe.rsp = stack.as_ptr() as u64;
        probe.rdi = 0x211;
    }
    let result = with_user_frame(&mut user, |return_frame| {
        *return_frame = probe;
        with_frame(FrameBank::User, &probe, || {
            assert_register(true, Ok(0x200));
        });
        assert_register(true, Ok(0x100));
        let result = with_frame(FrameBank::Probe, &probe, || {
            // SAFETY: the signed fixture and its active user root remain live.
            unsafe { fini() }
        });
        assert_register(false, Err(Errno::ENOENT));
        assert_register(true, Ok(0x100));
        result
    });
    core::hint::black_box(&stack);
    assert_register(true, Err(Errno::ENOENT));
    result
}

fn assert_register(user: bool, expected: Result<u64, Errno>) {
    let mut value = u64::MAX;
    // SAFETY: `value` is writable and aligned for the ABI scalar.
    let status = unsafe { current_register(user, 0, &mut value) };
    match expected {
        Ok(expected) => {
            assert_eq!(status, 0, "module register status");
            assert_eq!(value, expected, "module register value");
        }
        Err(error) => {
            assert_eq!(status, i32::from(error.0), "module register fault");
            assert_eq!(value, u64::MAX, "module fault preserves the output");
        }
    }
}

// Keep these test frame values in sync with tests/fixtures/module/fixture.c.
#[cfg(target_arch = "aarch64")]
fn register_fixture(base: u64) -> crate::arch::aarch64::vectors::TrapFrame {
    let mut x = [0; 31];
    x[0] = base;
    x[29] = base | 0x29;
    x[30] = base | 0x30;
    crate::arch::aarch64::vectors::TrapFrame {
        x,
        sp: base | 0x31,
        elr: base | 0x32,
        spsr: 0,
        esr: 0,
        far: 0,
    }
}

#[cfg(target_arch = "x86_64")]
fn register_fixture(base: u64) -> crate::arch::x86_64::trapframe::TrapFrame {
    crate::arch::x86_64::trapframe::TrapFrame {
        r15: base,
        rax: base | 0x14,
        rip: base | 0x21,
        rsp: base | 0x24,
        ..Default::default()
    }
}
