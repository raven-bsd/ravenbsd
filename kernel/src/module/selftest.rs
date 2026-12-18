// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use raven_abi::types::prot;
use raven_module::ModuleFini;

use super::PAGE;
use crate::memory::{
    aspace::AddressSpace,
    paging,
    uspace::{UserAddressSpace, activate_user_root},
};

/// Run the signed fixture's fini check against a real user page-table root.
pub(super) fn finish(fini: ModuleFini) -> i32 {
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

    // SAFETY: only the boot CPU is running. Both roots and the RX module
    // remain live throughout; restore the boot root before dropping `space`.
    unsafe {
        activate_user_root(space.root().0, 0);
        let result = fini();
        activate_user_root(boot_root.0, 0);
        result
    }
}
