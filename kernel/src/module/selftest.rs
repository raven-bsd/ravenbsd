// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use core::mem::MaybeUninit;

use raven_abi::{errno::Errno, types::prot};
use raven_module::ModuleFini;

use super::PAGE;
use super::boot::current_credentials;
use crate::memory::{
    aspace::AddressSpace,
    paging,
    uspace::{UserAddressSpace, activate_user_root},
};
use crate::process::ProcessIds;

/// Run the signed fixture's fini check against a real user page-table root.
pub(super) fn finish(fini: ModuleFini) -> i32 {
    // The fixture arms and replaces a timer, whose first callback rearms it
    // once. Exercise the worker's dispatch path before boot unmasks the timer.
    for _ in 0..2 {
        crate::time::delay_ns(2_000_000);
        super::callout::run_ready();
    }

    // Keep in sync with tests/fixtures/module/fixture.c.
    const BASE: u64 = 0x400000;
    let mut space = UserAddressSpace::new(AddressSpace::new().expect("module selftest user root"));
    space
        .map_anonymous(BASE, PAGE, (prot::READ | prot::WRITE) as u8)
        .expect("module selftest writable page");
    space
        .map_anonymous(BASE + 2 * PAGE, PAGE, prot::READ as u8)
        .expect("module selftest read-only page");

    #[cfg(target_arch = "aarch64")]
    let boot_root = paging::empty_user_root();
    #[cfg(target_arch = "x86_64")]
    let boot_root = paging::kernel_root();
    let boot_root = boot_root.expect("module selftest boot root");

    let process = crate::sched::current_process().expect("module selftest process");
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

    // SAFETY: only the boot CPU is running. Both roots and the RX module
    // remain live throughout; restore the boot root before dropping `space`.
    let result = unsafe {
        activate_user_root(space.root().0, 0);
        let result = fini();
        activate_user_root(boot_root.0, 0);
        result
    };
    *process.ids.lock() = saved_ids;
    result
}
